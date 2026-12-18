//! Describing queries against Postgres.
//!
//! Each query is prepared (Parse + Describe on the extended protocol) and never
//! executed: Postgres reports the parameter types and result columns itself, so
//! queries have no side effects during generation and `:exec` statements are
//! validated too.
//!
//! The result, [`Described`], holds everything code generation needs from the
//! database and nothing from the config, so it can be cached in `.effql/` and
//! code can be generated offline.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow};
use postgres::Client;
use postgres::error::DbError;
use postgres::types::{Kind, Type};
use serde::{Deserialize, Serialize};

use crate::sqlinfo::{self, Target};
use crate::types::ParsedQuery;

/// A Postgres type, with everything needed to map it to a schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgType {
    pub name: String,
    pub schema: String,
    #[serde(flatten)]
    pub kind: PgKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PgKind {
    Simple,
    Pseudo,
    Enum { labels: Vec<String> },
    Array { element: Box<PgType> },
    Domain { base: Box<PgType> },
    Range { subtype: Box<PgType> },
    Multirange { range: Box<PgType> },
    Composite { fields: Vec<PgField> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgField {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: PgType,
}

impl PgType {
    pub fn simple(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            schema: "pg_catalog".to_owned(),
            kind: PgKind::Simple,
        }
    }

    pub fn from_postgres(ty: &Type) -> Self {
        let kind = match ty.kind() {
            Kind::Simple => PgKind::Simple,
            Kind::Pseudo => PgKind::Pseudo,
            Kind::Enum(labels) => PgKind::Enum {
                labels: labels.clone(),
            },
            Kind::Array(element) => PgKind::Array {
                element: Box::new(Self::from_postgres(element)),
            },
            Kind::Domain(base) => PgKind::Domain {
                base: Box::new(Self::from_postgres(base)),
            },
            Kind::Range(subtype) => PgKind::Range {
                subtype: Box::new(Self::from_postgres(subtype)),
            },
            Kind::Multirange(range) => PgKind::Multirange {
                range: Box::new(Self::from_postgres(range)),
            },
            Kind::Composite(fields) => PgKind::Composite {
                fields: fields
                    .iter()
                    .map(|field| PgField {
                        name: field.name().to_owned(),
                        ty: Self::from_postgres(field.type_()),
                    })
                    .collect(),
            },
            _ => PgKind::Simple,
        };
        Self {
            name: ty.name().to_owned(),
            schema: ty.schema().to_owned(),
            kind,
        }
    }
}

/// What Postgres reports about one query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Described {
    /// Type of each `$n` placeholder, in order.
    pub params: Vec<PgType>,
    pub columns: Vec<DescribedColumn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescribedColumn {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: PgType,
    /// Nullability from the catalog and the parse tree, before `AS "x!"` overrides.
    pub nullable: bool,
    /// The table column the value comes from, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ColumnOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColumnOrigin {
    pub schema: String,
    pub table: String,
    pub column: String,
}

pub fn describe_queries(client: &mut Client, queries: &[ParsedQuery]) -> Result<Vec<Described>> {
    queries
        .iter()
        .map(|query| describe_query(client, query))
        .collect()
}

pub fn describe_query(client: &mut Client, query: &ParsedQuery) -> Result<Described> {
    let statement = client
        .prepare(&query.normalized_sql)
        .map_err(|error| describe_error(query, &error))?;

    let params = statement
        .params()
        .iter()
        .map(PgType::from_postgres)
        .collect();
    let columns = statement.columns();
    if columns.is_empty() {
        return Ok(Described {
            params,
            columns: Vec::new(),
        });
    }

    let origins: Vec<(u32, i16)> = columns
        .iter()
        .filter_map(|column| Some((column.table_oid()?, column.column_id()?)))
        .filter(|(table, column)| *table > 0 && *column > 0)
        .collect();
    let attributes = load_attributes(client, &origins)?;
    let joins = JoinNullability::load(client, &query.normalized_sql, columns.len())?;

    let columns = columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let key = match (column.table_oid(), column.column_id()) {
                (Some(table), Some(col)) if table > 0 && col > 0 => Some((table, col)),
                _ => None,
            };
            let attribute = key.and_then(|key| attributes.get(&key));
            let mut nullable = attribute.is_none_or(|a| !a.not_null);
            match joins.column(index, key.map(|(table, _)| table)) {
                ColumnSource::NullableSide => nullable = true,
                ColumnSource::NonNullExpr => nullable = false,
                ColumnSource::Unknown => {}
            }
            DescribedColumn {
                name: column.name().to_owned(),
                ty: PgType::from_postgres(column.type_()),
                nullable,
                origin: attribute.map(|a| a.origin.clone()),
            }
        })
        .collect();

    Ok(Described { params, columns })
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

pub fn format_db_error(db: &DbError) -> String {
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

        Ok(Self {
            positional: positional.map(|sources| {
                sources
                    .into_iter()
                    .map(|source| match source {
                        Source::Entry(entry) if info.range[entry].nullable => Source::NullableEntry,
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

struct Attribute {
    not_null: bool,
    origin: ColumnOrigin,
}

/// `attnotnull` and names for each (table OID, column number) a result column came from.
fn load_attributes(
    client: &mut Client,
    origins: &[(u32, i16)],
) -> Result<HashMap<(u32, i16), Attribute>> {
    if origins.is_empty() {
        return Ok(HashMap::new());
    }

    let tables: Vec<u32> = origins.iter().map(|(table, _)| *table).collect();
    let columns: Vec<i16> = origins.iter().map(|(_, column)| *column).collect();

    let rows = client
        .query(
            "SELECT a.attrelid, a.attnum, a.attnotnull, n.nspname::text, c.relname::text, a.attname::text
             FROM pg_attribute a
             JOIN pg_class c ON c.oid = a.attrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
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
                Attribute {
                    not_null: row.get(2),
                    origin: ColumnOrigin {
                        schema: row.get(3),
                        table: row.get(4),
                        column: row.get(5),
                    },
                },
            )
        })
        .collect())
}
