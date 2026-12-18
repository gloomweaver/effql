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
    /// The type as SQL, schema-qualified and quoted (`"pg_catalog"."_int4"`).
    pub fn sql_name(&self) -> String {
        let quote = |v: &str| format!("\"{}\"", v.replace('"', "\"\""));
        format!("{}.{}", quote(&self.schema), quote(&self.name))
    }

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
    /// Parameters used directly against a table column, with what that
    /// column says about brands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_columns: Vec<ParamColumn>,
    /// Constraints the statement can violate (for INSERT, UPDATE and DELETE).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<ConstraintRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConstraintRef {
    /// The table Postgres names in the error (for a foreign key, the referencing table).
    pub table: String,
    pub kind: ConstraintKind,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintKind {
    PrimaryKey,
    Unique,
    ForeignKey,
    Check,
    Exclusion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParamColumn {
    /// 1-based parameter number.
    pub number: usize,
    /// `col = ANY($n)`: the parameter is an array of the column's values.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub any: bool,
    /// The column, for `[columns]` overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ColumnOrigin>,
    #[serde(flatten)]
    pub facts: ColumnFacts,
}

/// Facts about a table column that brands are made from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnFacts {
    /// The single-column primary key this column is, or reaches through
    /// single-column foreign keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<KeyRef>,
    /// The column's declared type when it is a domain (Describe reports the base type).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

impl ColumnFacts {
    fn is_empty(&self) -> bool {
        self.key.is_none() && self.domain.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyRef {
    pub schema: String,
    pub table: String,
    pub column: String,
    /// The key column's type name (the base type for a domain).
    #[serde(rename = "type")]
    pub type_name: String,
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
    #[serde(default, flatten)]
    pub facts: ColumnFacts,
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

    let params: Vec<PgType> = statement
        .params()
        .iter()
        .map(PgType::from_postgres)
        .collect();
    let info = sqlinfo::analyze(&query.normalized_sql);
    let relations = match &info {
        Some(info) => resolve_relations(client, &info.range)?,
        None => Vec::new(),
    };
    let param_columns = match &info {
        Some(info) => describe_param_columns(client, info, &relations)?,
        None => Vec::new(),
    };
    let constraints = match info.as_ref().and_then(|info| info.write.as_ref()) {
        Some(write) => load_constraints(client, write)?,
        None => Vec::new(),
    };

    let columns = statement.columns();
    if columns.is_empty() {
        return Ok(Described {
            params,
            columns: Vec::new(),
            param_columns,
            constraints,
        });
    }

    let origins: Vec<(u32, i16)> = columns
        .iter()
        .filter_map(|column| Some((column.table_oid()?, column.column_id()?)))
        .filter(|(table, column)| *table > 0 && *column > 0)
        .collect();
    let attributes = load_attributes(client, &origins)?;
    let facts = load_facts(client, &origins)?;
    let joins = JoinNullability::new(info, &relations, columns.len());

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
                facts: key
                    .and_then(|key| facts.get(&key).cloned())
                    .unwrap_or_default(),
            }
        })
        .collect();

    Ok(Described {
        params,
        columns,
        param_columns,
        constraints,
    })
}

/// Constraints an INSERT or UPDATE of `write` can violate on its own table
/// (NOT NULL is left out: parameters are never null),
/// and, for UPDATE and DELETE, the foreign keys of other tables that
/// reference it without a cascading action.
fn load_constraints(client: &mut Client, write: &sqlinfo::Write) -> Result<Vec<ConstraintRef>> {
    let own = write.kind != sqlinfo::WriteKind::Delete;
    let referencing = write.kind != sqlinfo::WriteKind::Insert;
    let delete = write.kind == sqlinfo::WriteKind::Delete;
    let rows = client
        .query(
            "WITH target AS (SELECT to_regclass($1)::oid AS rel)
             SELECT c.relname::text, k.contype::text, k.conname::text
             FROM pg_constraint k
             JOIN pg_class c ON c.oid = k.conrelid
             WHERE $2 AND k.conrelid = (SELECT rel FROM target)
               AND k.contype IN ('p', 'u', 'f', 'c', 'x')
             UNION ALL
             SELECT c.relname::text, 'f', k.conname::text
             FROM pg_constraint k
             JOIN pg_class c ON c.oid = k.conrelid
             WHERE $3 AND k.contype = 'f' AND k.confrelid = (SELECT rel FROM target)
               AND (CASE WHEN $4 THEN k.confdeltype ELSE k.confupdtype END) IN ('a', 'r')
             ORDER BY 1, 2, 3",
            &[&write.relation.qualified(), &own, &referencing, &delete],
        )
        .context("Could not load the constraints of the table a query writes to")?;

    let mut constraints: Vec<ConstraintRef> = rows
        .iter()
        .filter_map(|row| {
            let kind = match row.get::<_, String>(1).as_str() {
                "p" => ConstraintKind::PrimaryKey,
                "u" => ConstraintKind::Unique,
                "f" => ConstraintKind::ForeignKey,
                "c" => ConstraintKind::Check,
                "x" => ConstraintKind::Exclusion,
                _ => return None,
            };
            Some(ConstraintRef {
                table: row.get(0),
                kind,
                name: row.get(2),
            })
        })
        .collect();
    constraints.dedup();
    Ok(constraints)
}

/// Resolves `col = $n`-style uses to table columns and loads their facts.
fn describe_param_columns(
    client: &mut Client,
    info: &sqlinfo::StatementInfo,
    relations: &[Option<(u32, usize)>],
) -> Result<Vec<ParamColumn>> {
    if info.params.is_empty() {
        return Ok(Vec::new());
    }
    // Candidate (relation, column name) pairs per use: the named entry, or
    // every table in range for an unqualified column.
    let mut candidates: Vec<(usize, u32, String)> = Vec::new();
    for (index, used) in info.params.iter().enumerate() {
        let entries: Vec<usize> = match used.entry {
            Some(entry) => vec![entry],
            None => (0..info.range.len()).collect(),
        };
        for entry in entries {
            if let Some(Some((oid, _))) = relations.get(entry) {
                candidates.push((index, *oid, used.column.clone()));
            }
        }
    }
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let rels: Vec<u32> = candidates.iter().map(|c| c.1).collect();
    let names: Vec<&str> = candidates.iter().map(|c| c.2.as_str()).collect();
    let rows = client
        .query(
            "SELECT r.i::int4, a.attrelid, a.attnum, n.nspname::text, c.relname::text
             FROM unnest($1::oid[], $2::text[]) WITH ORDINALITY AS r(rel, name, i)
             JOIN pg_attribute a ON a.attrelid = r.rel AND a.attname = r.name
               AND a.attnum > 0 AND NOT a.attisdropped
             JOIN pg_class c ON c.oid = a.attrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace",
            &[&rels, &names],
        )
        .context("Could not resolve the columns parameters are compared with")?;

    // Keep uses that resolve to exactly one column.
    let mut resolved: HashMap<usize, Vec<(u32, i16)>> = HashMap::new();
    let mut names: HashMap<(u32, i16), ColumnOrigin> = HashMap::new();
    for row in rows {
        let candidate = row.get::<_, i32>(0) as usize - 1;
        let key = (row.get(1), row.get(2));
        resolved
            .entry(candidates[candidate].0)
            .or_default()
            .push(key);
        names.insert(
            key,
            ColumnOrigin {
                schema: row.get(3),
                table: row.get(4),
                column: candidates[candidate].2.clone(),
            },
        );
    }
    let mut uses: Vec<(usize, (u32, i16))> = resolved
        .into_iter()
        .filter_map(|(index, found)| (found.len() == 1).then(|| (index, found[0])))
        .collect();
    uses.sort();
    let origins: Vec<(u32, i16)> = uses.iter().map(|(_, origin)| *origin).collect();
    let facts = load_facts(client, &origins)?;

    let mut params: Vec<ParamColumn> = Vec::new();
    for (index, origin) in uses {
        let used = &info.params[index];
        let param = ParamColumn {
            number: used.number,
            any: used.any,
            origin: names.get(&origin).cloned(),
            facts: facts.get(&origin).cloned().unwrap_or_default(),
        };
        // A parameter used against two different columns gets no brand
        // and no column override.
        match params.iter().position(|p| p.number == used.number) {
            Some(existing) if params[existing] != param => {
                params[existing].facts = ColumnFacts::default();
                params[existing].origin = None;
            }
            Some(_) => {}
            None => params.push(param),
        }
    }
    params.retain(|p| !p.facts.is_empty() || p.origin.is_some());
    params.sort_by_key(|p| p.number);
    Ok(params)
}

/// Key and domain facts for each (table OID, column number).
fn load_facts(
    client: &mut Client,
    origins: &[(u32, i16)],
) -> Result<HashMap<(u32, i16), ColumnFacts>> {
    if origins.is_empty() {
        return Ok(HashMap::new());
    }
    let tables: Vec<u32> = origins.iter().map(|(table, _)| *table).collect();
    let columns: Vec<i16> = origins.iter().map(|(_, column)| *column).collect();
    let rows = client
        .query(
            "WITH RECURSIVE start AS (
               SELECT s.rel, s.num, s.i FROM unnest($1::oid[], $2::int2[]) WITH ORDINALITY AS s(rel, num, i)
             ), chain AS (
               SELECT i, rel, num, 0 AS depth FROM start
               UNION ALL
               SELECT c.i, k.confrelid, k.confkey[1], c.depth + 1
               FROM chain c
               JOIN pg_constraint k ON k.contype = 'f' AND k.conrelid = c.rel
                 AND k.conkey = ARRAY[c.num]::int2[]
               WHERE c.depth < 8
             ), roots AS (
               SELECT DISTINCT ON (c.i) c.i, n.nspname::text AS schema, cl.relname::text AS tbl,
                      a.attname::text AS col,
                      (CASE WHEN t.typtype = 'd' THEN b.typname ELSE t.typname END)::text AS typ
               FROM chain c
               JOIN pg_constraint p ON p.contype = 'p' AND p.conrelid = c.rel
                 AND p.conkey = ARRAY[c.num]::int2[]
               JOIN pg_class cl ON cl.oid = c.rel
               JOIN pg_namespace n ON n.oid = cl.relnamespace
               JOIN pg_attribute a ON a.attrelid = c.rel AND a.attnum = c.num
               JOIN pg_type t ON t.oid = a.atttypid
               LEFT JOIN pg_type b ON b.oid = t.typbasetype
               ORDER BY c.i, c.depth
             )
             SELECT s.rel, s.num, r.schema, r.tbl, r.col, r.typ,
                    CASE WHEN t.typtype = 'd' THEN t.typname::text END
             FROM start s
             JOIN pg_attribute a ON a.attrelid = s.rel AND a.attnum = s.num
             JOIN pg_type t ON t.oid = a.atttypid
             LEFT JOIN roots r ON r.i = s.i",
            &[&tables, &columns],
        )
        .context("Could not load key and domain information")?;

    Ok(rows
        .iter()
        .map(|row| {
            let key = match (
                row.get::<_, Option<String>>(2),
                row.get::<_, Option<String>>(3),
                row.get::<_, Option<String>>(4),
                row.get::<_, Option<String>>(5),
            ) {
                (Some(schema), Some(table), Some(column), Some(type_name)) => Some(KeyRef {
                    schema,
                    table,
                    column,
                    type_name,
                }),
                _ => None,
            };
            (
                (row.get::<_, u32>(0), row.get::<_, i16>(1)),
                ColumnFacts {
                    key,
                    domain: row.get(6),
                },
            )
        })
        .collect())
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
    fn new(
        info: Option<sqlinfo::StatementInfo>,
        relations: &[Option<(u32, usize)>],
        column_count: usize,
    ) -> Self {
        let Some(info) = info else {
            return Self {
                positional: None,
                nullable_relations: Vec::new(),
            };
        };

        let nullable_relations = info
            .range
            .iter()
            .zip(relations)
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

        Self {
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
        }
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
