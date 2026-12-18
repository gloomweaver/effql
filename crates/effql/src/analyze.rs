//! Type analysis against a live Postgres database.
//!
//! Each query is prepared (Parse + Describe on the extended protocol) and never
//! executed: Postgres reports the parameter types and result columns itself, so
//! queries have no side effects during generation and `:exec` statements are
//! validated too.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, anyhow};
use postgres::Client;
use postgres::error::DbError;
use postgres::types::{Kind, Type};

use crate::config::ResolvedConfig;
use crate::sqlinfo::{self, Target};
use crate::types::{
    AnalyzedField, AnalyzedParameter, AnalyzedQuery, ParsedQuery, QueryMode, TsType,
};

pub fn analyze_queries(
    config: &ResolvedConfig,
    queries: &[ParsedQuery],
) -> Result<Vec<AnalyzedQuery>> {
    let mut client = crate::db::connect(&config.db_url).with_context(|| {
        format!(
            "Could not connect to the database in {}",
            config.config_file.display()
        )
    })?;

    analyze_queries_with(&mut client, config, queries)
}

/// Analyzes queries over an existing connection (for example a scratch database).
pub fn analyze_queries_with(
    client: &mut Client,
    config: &ResolvedConfig,
    queries: &[ParsedQuery],
) -> Result<Vec<AnalyzedQuery>> {
    queries
        .iter()
        .map(|query| analyze_query(client, config, query))
        .collect()
}

fn analyze_query(
    client: &mut Client,
    config: &ResolvedConfig,
    query: &ParsedQuery,
) -> Result<AnalyzedQuery> {
    let statement = client
        .prepare(&query.normalized_sql)
        .map_err(|error| describe_error(query, &error))?;

    let param_types = statement.params();
    let params = query
        .params
        .iter()
        .map(|param| {
            let ty = param_types.get(param.index - 1).ok_or_else(|| {
                anyhow!(
                    "{}: {}: Postgres reported no type for @{}",
                    query.location(),
                    query.name,
                    param.name
                )
            })?;
            let mapped = map_type(ty, &config.types);
            Ok(AnalyzedParameter {
                name: param.name.clone(),
                index: param.index,
                pg_type: ty.name().to_owned(),
                ts_type: mapped.ts_type,
                schema: mapped.schema,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    if query.mode == QueryMode::Exec {
        return Ok(AnalyzedQuery {
            name: query.name.clone(),
            mode: query.mode,
            source_file: query.source_file.clone(),
            sql: query.sql.clone(),
            normalized_sql: query.normalized_sql.clone(),
            params,
            fields: Vec::new(),
        });
    }

    let columns = statement.columns();
    if columns.is_empty() {
        return Err(anyhow!(
            "{}: {} is :{} but returns no columns; use :exec or add a RETURNING clause",
            query.location(),
            query.name,
            mode_name(query.mode)
        ));
    }

    let origins: Vec<(u32, i16)> = columns
        .iter()
        .filter_map(|column| Some((column.table_oid()?, column.column_id()?)))
        .filter(|(table, column)| *table > 0 && *column > 0)
        .collect();
    let not_null = load_not_null(client, &origins)?;
    let joins = JoinNullability::load(client, &query.normalized_sql, columns.len())?;

    let fields = columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let mapped = map_type(column.type_(), &config.types);
            let origin = match (column.table_oid(), column.column_id()) {
                (Some(table), Some(col)) if table > 0 && col > 0 => Some((table, col)),
                _ => None,
            };
            let mut nullable = match origin {
                Some(key) => !not_null.get(&key).copied().unwrap_or(false),
                None => true,
            };
            match joins.column(index, origin.map(|(table, _)| table)) {
                ColumnSource::NullableSide => nullable = true,
                ColumnSource::NonNullExpr => nullable = false,
                ColumnSource::Unknown => {}
            }
            if let Some(forced) = query.nullability.iter().find(|o| o.column == column.name()) {
                nullable = forced.nullable;
            }

            AnalyzedField {
                name: column.name().to_owned(),
                nullable,
                pg_type: column.type_().name().to_owned(),
                ts_type: if nullable {
                    format!("{} | null", mapped.ts_type)
                } else {
                    mapped.ts_type
                },
                schema: if nullable {
                    format!("Schema.NullOr({})", mapped.schema)
                } else {
                    mapped.schema
                },
            }
        })
        .collect();

    Ok(AnalyzedQuery {
        name: query.name.clone(),
        mode: query.mode,
        source_file: query.source_file.clone(),
        sql: query.sql.clone(),
        normalized_sql: query.normalized_sql.clone(),
        params,
        fields,
    })
}

fn mode_name(mode: QueryMode) -> &'static str {
    match mode {
        QueryMode::One => "one",
        QueryMode::MaybeOne => "maybeOne",
        QueryMode::Many => "many",
        QueryMode::Exec => "exec",
    }
}

fn describe_error(query: &ParsedQuery, error: &postgres::Error) -> anyhow::Error {
    match error.as_db_error() {
        Some(db) => anyhow!(
            "{}: {}: {}",
            query.location(),
            query.name,
            format_db_error(db)
        ),
        None => anyhow!("{}: {}: {error}", query.location(), query.name),
    }
}

fn format_db_error(db: &DbError) -> String {
    let mut message = db.message().to_owned();
    if let Some(detail) = db.detail() {
        message.push_str(&format!("\n  detail: {detail}"));
    }
    if let Some(hint) = db.hint() {
        message.push_str(&format!("\n  hint: {hint}"));
    }
    message
}

/// What the parse tree adds to Describe: which result columns come from the
/// nullable side of an outer join, and which expressions can never be NULL.
struct JoinNullability {
    /// Per result column, when the target list could be lined up with it.
    positional: Option<Vec<Source>>,
    /// Relation OIDs that appear on the nullable side of some outer join.
    nullable_relations: Vec<u32>,
}

#[derive(Debug, Clone, Copy)]
enum Source {
    Entry(usize),
    /// A column from a range entry on the nullable side of an outer join.
    NullableEntry,
    UnknownEntry,
    Expr {
        non_null: bool,
    },
}

enum ColumnSource {
    NullableSide,
    NonNullExpr,
    Unknown,
}

impl JoinNullability {
    fn load(client: &mut Client, sql: &str, column_count: usize) -> Result<Self> {
        let Some(info) = sqlinfo::analyze(sql) else {
            return Ok(Self {
                positional: None,
                nullable_relations: Vec::new(),
            });
        };

        let relations = resolve_relations(client, &info.range)?;
        let nullable_relations = info
            .range
            .iter()
            .zip(&relations)
            .filter(|(entry, _)| entry.nullable)
            .filter_map(|(_, relation)| relation.map(|(oid, _)| oid))
            .collect();

        let positional = info.targets.and_then(|targets| {
            let mut sources = Vec::new();
            for target in targets {
                match target {
                    Target::Star(entries) => {
                        for entry in entries {
                            let (_, count) = relations[entry]?;
                            sources.extend(std::iter::repeat_n(Source::Entry(entry), count));
                        }
                    }
                    Target::Column {
                        entry: Some(entry), ..
                    } => sources.push(Source::Entry(entry)),
                    Target::Column { entry: None, .. } => sources.push(Source::UnknownEntry),
                    Target::Expr { non_null } => sources.push(Source::Expr { non_null }),
                }
            }
            (sources.len() == column_count).then_some(sources)
        });

        let nullable_entries: Vec<bool> = info.range.iter().map(|entry| entry.nullable).collect();
        Ok(Self {
            positional: positional.map(|sources| {
                sources
                    .into_iter()
                    .map(|source| match source {
                        Source::Entry(entry) if nullable_entries[entry] => Source::NullableEntry,
                        other => other,
                    })
                    .collect()
            }),
            nullable_relations,
        })
    }

    fn column(&self, index: usize, table: Option<u32>) -> ColumnSource {
        let by_relation = || match table {
            Some(table) if self.nullable_relations.contains(&table) => ColumnSource::NullableSide,
            _ => ColumnSource::Unknown,
        };
        match self.positional.as_ref().and_then(|p| p.get(index)) {
            Some(Source::NullableEntry) => ColumnSource::NullableSide,
            Some(Source::Entry(_)) => ColumnSource::Unknown,
            Some(Source::Expr { non_null: true }) => ColumnSource::NonNullExpr,
            Some(Source::Expr { non_null: false }) => ColumnSource::Unknown,
            Some(Source::UnknownEntry) | None => by_relation(),
        }
    }
}

/// OID and user column count of each range entry that is a table or view.
fn resolve_relations(
    client: &mut Client,
    range: &[sqlinfo::RangeEntry],
) -> Result<Vec<Option<(u32, usize)>>> {
    let names: Vec<String> = range
        .iter()
        .map(|entry| {
            entry
                .relation
                .as_ref()
                .map(sqlinfo::Relation::qualified)
                .unwrap_or_default()
        })
        .collect();
    if names.iter().all(String::is_empty) {
        return Ok(vec![None; range.len()]);
    }

    let rows = client
        .query(
            "SELECT r.i::int4, c.oid,
                    (SELECT count(*)::int4 FROM pg_attribute a
                     WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped)
             FROM unnest($1::text[]) WITH ORDINALITY AS r(name, i)
             JOIN pg_class c ON r.name <> '' AND c.oid = to_regclass(r.name)",
            &[&names],
        )
        .context("Could not resolve the tables in a query")?;

    let mut resolved = vec![None; range.len()];
    for row in rows {
        let index = row.get::<_, i32>(0) as usize - 1;
        resolved[index] = Some((row.get::<_, u32>(1), row.get::<_, i32>(2) as usize));
    }
    Ok(resolved)
}

/// `attnotnull` for each (table OID, column number) a result column came from.
fn load_not_null(client: &mut Client, origins: &[(u32, i16)]) -> Result<HashMap<(u32, i16), bool>> {
    if origins.is_empty() {
        return Ok(HashMap::new());
    }

    let tables: Vec<u32> = origins.iter().map(|(table, _)| *table).collect();
    let columns: Vec<i16> = origins.iter().map(|(_, column)| *column).collect();

    let rows = client
        .query(
            "SELECT a.attrelid, a.attnum, a.attnotnull
             FROM pg_attribute a
             JOIN unnest($1::oid[], $2::int2[]) AS o(rel, num)
               ON a.attrelid = o.rel AND a.attnum = o.num",
            &[&tables, &columns],
        )
        .context("Could not load column nullability from pg_attribute")?;

    Ok(rows
        .iter()
        .map(|row| {
            (
                (row.get::<_, u32>(0), row.get::<_, i16>(1)),
                row.get::<_, bool>(2),
            )
        })
        .collect())
}

pub fn map_type(ty: &Type, overrides: &BTreeMap<String, TsType>) -> TsType {
    if let Some(found) = overrides.get(&ty.name().to_lowercase()) {
        return found.clone();
    }

    match ty.kind() {
        Kind::Array(element) => {
            let mapped = map_type(element, overrides);
            TsType {
                ts_type: format!("ReadonlyArray<{}>", mapped.ts_type),
                schema: format!("Schema.Array({})", mapped.schema),
            }
        }
        Kind::Enum(variants) if !variants.is_empty() => {
            let quoted: Vec<String> = variants.iter().map(|v| json_string(v)).collect();
            TsType {
                ts_type: quoted.join(" | "),
                schema: format!("Schema.Literals([{}])", quoted.join(", ")),
            }
        }
        Kind::Domain(base) => map_type(base, overrides),
        _ => map_type_name(ty.name()),
    }
}

/// Mapping for built-in scalar types, matching how the `@effect/sql-pg` 4 driver decodes them.
pub fn map_type_name(name: &str) -> TsType {
    let (ts_type, schema) = match name.to_lowercase().as_str() {
        "uuid" => ("string", "Schema.String.check(Schema.isGUID())"),
        "text" | "varchar" | "bpchar" | "char" | "name" | "citext" | "date" | "timetz" => {
            ("string", "Schema.String")
        }
        "bool" => ("boolean", "Schema.Boolean"),
        "int2" | "int4" | "float4" | "float8" | "oid" => ("number", "Schema.Number"),
        "int8" | "time" => ("bigint", "Schema.BigInt"),
        "numeric" => ("string", "Schema.String"),
        "timestamp" | "timestamptz" => ("Date", "Schema.Date"),
        _ => ("unknown", "Schema.Unknown"),
    };
    TsType {
        ts_type: ts_type.to_owned(),
        schema: schema.to_owned(),
    }
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("strings always serialize")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_arrays_and_overrides() {
        let overrides = BTreeMap::new();
        assert_eq!(
            map_type(&Type::TEXT_ARRAY, &overrides).schema,
            "Schema.Array(Schema.String)"
        );
        assert_eq!(map_type(&Type::INT8, &overrides).ts_type, "bigint");

        let mut overrides = BTreeMap::new();
        overrides.insert(
            "uuid".to_owned(),
            TsType {
                ts_type: "UserId".to_owned(),
                schema: "UserId".to_owned(),
            },
        );
        assert_eq!(
            map_type(&Type::UUID_ARRAY, &overrides).schema,
            "Schema.Array(UserId)"
        );
    }

    #[test]
    fn maps_enums() {
        let mood = Type::new(
            "mood".to_owned(),
            1,
            Kind::Enum(vec!["happy".to_owned(), "sad".to_owned()]),
            "public".to_owned(),
        );
        let mapped = map_type(&mood, &BTreeMap::new());
        assert_eq!(mapped.ts_type, "\"happy\" | \"sad\"");
        assert_eq!(mapped.schema, "Schema.Literals([\"happy\", \"sad\"])");
    }
}
