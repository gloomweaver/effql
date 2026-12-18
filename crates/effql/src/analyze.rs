//! Type analysis against a live Postgres database.
//!
//! Each query is prepared (Parse + Describe on the extended protocol) and never
//! executed: Postgres reports the parameter types and result columns itself, so
//! queries have no side effects during generation and `:exec` statements are
//! validated too.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, anyhow};
use postgres::error::DbError;
use postgres::types::{Kind, Type};
use postgres::{Client, NoTls};

use crate::config::ResolvedConfig;
use crate::types::{
    AnalyzedField, AnalyzedParameter, AnalyzedQuery, ParsedQuery, QueryMode, TsType,
};

pub fn analyze_queries(
    config: &ResolvedConfig,
    queries: &[ParsedQuery],
) -> Result<Vec<AnalyzedQuery>> {
    let mut client = Client::connect(&config.db_url, NoTls).with_context(|| {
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

    let fields = columns
        .iter()
        .map(|column| {
            let mapped = map_type(column.type_(), &config.types);
            let nullable = match (column.table_oid(), column.column_id()) {
                (Some(table), Some(col)) if table > 0 && col > 0 => {
                    !not_null.get(&(table, col)).copied().unwrap_or(false)
                }
                _ => true,
            };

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
