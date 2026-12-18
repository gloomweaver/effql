//! Turning what Postgres reported ([`Described`]) into typed parameters and
//! result fields. Nothing here talks to the database, so the same code runs
//! on a live description and on one read from the offline cache.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow};

use crate::brands;
use crate::config::ResolvedConfig;
use crate::describe::{ColumnFacts, ColumnOrigin, Described, PgKind, PgType};
use crate::types::{
    AnalyzedField, AnalyzedParameter, AnalyzedQuery, Brand, ConstraintError, ParsedQuery,
    QueryMode, TsType,
};

pub fn analyze_queries(
    config: &ResolvedConfig,
    queries: &[ParsedQuery],
    described: &[Described],
) -> Result<Vec<AnalyzedQuery>> {
    let analyzed = queries
        .iter()
        .zip(described)
        .map(|(query, described)| analyze_query(config, query, described))
        .collect::<Result<Vec<_>>>()?;

    // One brand name must mean one base schema across all queries.
    let mut seen: BTreeMap<&str, (&str, &AnalyzedQuery)> = BTreeMap::new();
    for query in &analyzed {
        for brand in &query.brands {
            match seen.get(brand.name.as_str()) {
                Some((schema, first)) if *schema != brand.base_schema => {
                    return Err(anyhow!(
                        "Brand {} has two base types: {} in {} and {} in {}. Name one of them in [brand_names]",
                        brand.name,
                        schema,
                        first.name,
                        brand.base_schema,
                        query.name
                    ));
                }
                Some(_) => {}
                None => {
                    seen.insert(&brand.name, (&brand.base_schema, query));
                }
            }
        }
    }
    // One error class name must mean one constraint.
    let mut classes: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    for query in &analyzed {
        for error in &query.constraint_errors {
            let key = (error.table.as_str(), error.constraint.as_str());
            match classes.get(error.class_name.as_str()) {
                Some(seen) if *seen != key => {
                    return Err(anyhow!(
                        "Constraints {}.{} and {}.{} both map to the error class {}. Rename one of them",
                        seen.0,
                        seen.1,
                        key.0,
                        key.1,
                        error.class_name
                    ));
                }
                Some(_) => {}
                None => {
                    classes.insert(&error.class_name, key);
                }
            }
        }
    }
    Ok(analyzed)
}

/// Collects the brands a query uses.
struct Brander<'a> {
    config: &'a ResolvedConfig,
    used: Vec<Brand>,
}

impl Brander<'_> {
    /// The brand for a value of type `ty` from a column with `facts`, if any.
    fn brand(&mut self, ty: &PgType, facts: &ColumnFacts, base: &TsType) -> Option<String> {
        let base_type = strip_domain(ty);
        let name = match (&facts.key, &facts.domain, &ty.kind) {
            (Some(key), _, _) if self.config.brand_keys && key.type_name == base_type.name => {
                brands::key_brand(key, &self.config.brand_names)
            }
            (_, Some(domain), _) if self.config.brand_domains => {
                brands::domain_brand(domain, &self.config.brand_names)
            }
            (_, _, PgKind::Domain { .. }) if self.config.brand_domains => {
                brands::domain_brand(&ty.name, &self.config.brand_names)
            }
            _ => return None,
        };
        if !self.used.iter().any(|b| b.name == name) {
            self.used.push(Brand {
                name: name.clone(),
                base_schema: base.schema.clone(),
            });
        }
        Some(name)
    }
}

pub fn analyze_query(
    config: &ResolvedConfig,
    query: &ParsedQuery,
    described: &Described,
) -> Result<AnalyzedQuery> {
    let mut brander = Brander {
        config,
        used: Vec::new(),
    };
    let params = query
        .params
        .iter()
        .map(|param| {
            let ty = described.params.get(param.index - 1).ok_or_else(|| {
                anyhow!(
                    "{}: {}: Postgres reported no type for @{}",
                    query.location(),
                    query.name,
                    param.name
                )
            })?;
            let mut mapped = map_param_type(ty, &config.types);
            let column = described
                .param_columns
                .iter()
                .find(|c| c.number == param.index);
            let facts = column.map(|c| c.facts.clone()).unwrap_or_default();
            let overridden = column
                .and_then(|c| c.origin.as_ref())
                .and_then(|origin| column_override(config, origin));
            if let Some(mut over) = overridden {
                // The driver cannot bind objects: json parameters go as text.
                if matches!(strip_domain(ty).name.as_str(), "json" | "jsonb") {
                    over.schema = format!("Schema.fromJsonString({})", over.schema);
                }
                mapped = if column.is_some_and(|c| c.any) {
                    array_of(over)
                } else {
                    over
                };
            } else {
                match (&ty.kind, column.is_some_and(|c| c.any)) {
                    (PgKind::Array { element }, true) => {
                        let base = map_param_type(element, &config.types);
                        if let Some(brand) = brander.brand(element, &facts, &base) {
                            mapped = array_of(ts(&brand, &brand));
                        }
                    }
                    (_, false) => {
                        if let Some(brand) = brander.brand(ty, &facts, &mapped) {
                            mapped = ts(&brand, &brand);
                        }
                    }
                    _ => {}
                }
            }
            Ok(AnalyzedParameter {
                name: param.name.clone(),
                index: param.index,
                pg_type: ty.name.clone(),
                ts_type: if param.nullable {
                    format!("{} | null", mapped.ts_type)
                } else {
                    mapped.ts_type
                },
                schema: if param.nullable {
                    format!("Schema.NullOr({})", mapped.schema)
                } else {
                    mapped.schema
                },
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let fields = if query.mode == QueryMode::ExecRows {
        if !described.columns.is_empty() || !is_write(&query.normalized_sql) {
            return Err(anyhow!(
                "{}: {} is :execrows, which needs an INSERT, UPDATE or DELETE without RETURNING",
                query.location(),
                query.name
            ));
        }
        vec![AnalyzedField {
            name: "rows".to_owned(),
            nullable: false,
            pg_type: "int4".to_owned(),
            ts_type: "number".to_owned(),
            schema: "Schema.Number".to_owned(),
        }]
    } else if !query.mode.returns_rows() {
        Vec::new()
    } else {
        if described.columns.is_empty() {
            return Err(anyhow!(
                "{}: {} is :{} but returns no columns; use :exec or add a RETURNING clause",
                query.location(),
                query.name,
                query.mode.name()
            ));
        }
        described
            .columns
            .iter()
            .map(|column| {
                let mut mapped = map_result_type(&column.ty, &config.types);
                if let Some(over) = column
                    .origin
                    .as_ref()
                    .and_then(|origin| column_override(config, origin))
                {
                    mapped = over;
                } else if let Some(brand) = brander.brand(&column.ty, &column.facts, &mapped) {
                    mapped = ts(&brand, &brand);
                }
                let nullable = query
                    .nullability
                    .iter()
                    .find(|o| o.column == column.name)
                    .map_or(column.nullable, |forced| forced.nullable);
                AnalyzedField {
                    name: column.name.clone(),
                    nullable,
                    pg_type: column.ty.name.clone(),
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
            .collect::<Vec<_>>()
    };

    let runtime_sql = if query.mode == QueryMode::Exec {
        query.normalized_sql.clone()
    } else if query.mode == QueryMode::ExecRows {
        format!(
            "WITH effql_rows AS (\n{}\nRETURNING 1\n)\nSELECT count(*)::int4 AS \"rows\" FROM effql_rows",
            query.normalized_sql
        )
    } else {
        runtime_sql(query, described)?
    };

    Ok(AnalyzedQuery {
        name: query.name.clone(),
        mode: query.mode,
        source_file: query.source_file.clone(),
        sql: query.sql.clone(),
        runtime_sql,
        params,
        fields,
        brands: brander.used,
        constraint_errors: if config.constraint_errors {
            described
                .constraints
                .iter()
                .map(|c| ConstraintError {
                    class_name: format!("{}Violation", brands::pascal(&c.name)),
                    table: c.table.clone(),
                    constraint: c.name.clone(),
                    kind: c.kind,
                })
                .collect()
        } else {
            Vec::new()
        },
    })
}

/// The `[columns]` override for a table column, schema-qualified key first.
fn column_override(config: &ResolvedConfig, origin: &ColumnOrigin) -> Option<TsType> {
    config
        .columns
        .get(&format!(
            "{}.{}.{}",
            origin.schema, origin.table, origin.column
        ))
        .or_else(|| {
            config
                .columns
                .get(&format!("{}.{}", origin.table, origin.column))
        })
        .cloned()
}

/// INSERT, UPDATE or DELETE.
fn is_write(sql: &str) -> bool {
    use pg_query::protobuf::node::Node as N;
    pg_query::parse(sql, 0).is_ok_and(|parsed| {
        parsed.protobuf.stmts.first().is_some_and(|stmt| {
            matches!(
                stmt.stmt.as_ref().and_then(|s| s.node.as_ref()),
                Some(N::InsertStmt(_) | N::UpdateStmt(_) | N::DeleteStmt(_))
            )
        })
    })
}

/// How a result column's value reaches JavaScript.
///
/// `@effect/sql-pg` 4 reads every result column in the binary format and has
/// codecs only for built-in types. Anything else would arrive as raw binary
/// read as UTF-8, so effql has Postgres convert those columns to text (or,
/// for composites, to JSON) in the SQL it emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decode {
    /// The driver has a binary codec (or the binary form is the text form).
    Native,
    /// `::text`.
    Text,
    /// `::text[]` (arrays of enums and of extension types).
    TextArray,
    /// `to_jsonb(...)` (composites and arrays of composites).
    Json,
}

/// Built-in types `@effect/sql-pg` 4 decodes from the binary format.
const NATIVE_TYPES: &[&str] = &[
    "bool",
    "bytea",
    "name",
    "int8",
    "int2",
    "int4",
    "text",
    "oid",
    "json",
    "cidr",
    "float4",
    "float8",
    "inet",
    "bpchar",
    "varchar",
    "date",
    "time",
    "timestamp",
    "timestamptz",
    "interval",
    "timetz",
    "numeric",
    "regclass",
    "record",
    "uuid",
    "jsonb",
    "int4range",
    "numrange",
    "tsrange",
    "tstzrange",
    "daterange",
    "int8range",
    "int4multirange",
    "nummultirange",
    "tsmultirange",
    "tstzmultirange",
    "datemultirange",
    "int8multirange",
];

fn is_native(ty: &PgType) -> bool {
    ty.schema == "pg_catalog" && NATIVE_TYPES.contains(&ty.name.as_str())
}

pub fn decode_strategy(ty: &PgType) -> Decode {
    match &ty.kind {
        PgKind::Domain { base } => decode_strategy(base),
        // The binary form of an enum is its label.
        PgKind::Enum { .. } => Decode::Native,
        PgKind::Composite { .. } => Decode::Json,
        PgKind::Array { element } => match strip_domain(element) {
            el if is_native(el) => Decode::Native,
            PgType {
                kind: PgKind::Composite { .. },
                ..
            } => Decode::Json,
            _ => Decode::TextArray,
        },
        _ if is_native(ty) => Decode::Native,
        _ => Decode::Text,
    }
}

fn strip_domain(ty: &PgType) -> &PgType {
    match &ty.kind {
        PgKind::Domain { base } => strip_domain(base),
        _ => ty,
    }
}

/// The SQL to run: the query itself, or the query wrapped so that columns the
/// driver cannot decode come back as text or JSON.
fn runtime_sql(query: &ParsedQuery, described: &Described) -> Result<String> {
    let strategies: Vec<Decode> = described
        .columns
        .iter()
        .map(|column| decode_strategy(&column.ty))
        .collect();
    if strategies.iter().all(|s| *s == Decode::Native) {
        return Ok(query.normalized_sql.clone());
    }

    let mut seen = std::collections::HashSet::new();
    for column in &described.columns {
        if !seen.insert(column.name.as_str()) {
            return Err(anyhow!(
                "{}: {}: column \"{}\" appears twice; give each column a distinct alias (effql wraps this query to decode its {} column)",
                query.location(),
                query.name,
                column.name,
                described
                    .columns
                    .iter()
                    .zip(&strategies)
                    .find(|(_, s)| **s != Decode::Native)
                    .map_or("", |(c, _)| c.ty.name.as_str())
            ));
        }
    }

    let columns: Vec<String> = described
        .columns
        .iter()
        .zip(&strategies)
        .map(|(column, strategy)| {
            let name = quote_ident(&column.name);
            match strategy {
                Decode::Native => name,
                Decode::Text => format!("{name}::text AS {name}"),
                Decode::TextArray => format!("{name}::text[] AS {name}"),
                Decode::Json => format!("to_jsonb({name}) AS {name}"),
            }
        })
        .collect();
    Ok(format!(
        "WITH effql_result AS (\n{}\n)\nSELECT {} FROM effql_result",
        query.normalized_sql,
        columns.join(", ")
    ))
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn ts(ts_type: &str, schema: &str) -> TsType {
    TsType {
        ts_type: ts_type.to_owned(),
        schema: schema.to_owned(),
    }
}

fn override_for(ty: &PgType, overrides: &BTreeMap<String, TsType>) -> Option<TsType> {
    overrides.get(&ty.name.to_lowercase()).cloned()
}

/// Schema for a result column, matching what the driver returns after
/// [`runtime_sql`]'s conversions.
pub fn map_result_type(ty: &PgType, overrides: &BTreeMap<String, TsType>) -> TsType {
    if let Some(found) = override_for(ty, overrides) {
        return found;
    }
    match decode_strategy(ty) {
        Decode::Native => map_native(ty, overrides, Side::Result),
        Decode::Text => map_text(ty),
        Decode::TextArray => match &strip_domain(ty).kind {
            PgKind::Array { element } => array_of(map_text(element)),
            _ => map_text(ty),
        },
        Decode::Json => map_json(ty, overrides),
    }
}

/// Schema for a parameter, matching what the driver can bind: plain strings
/// bind untyped, so Postgres parses them with the parameter's input function.
pub fn map_param_type(ty: &PgType, overrides: &BTreeMap<String, TsType>) -> TsType {
    if let Some(found) = override_for(ty, overrides) {
        return found;
    }
    match &ty.kind {
        PgKind::Domain { base } => map_param_type(base, overrides),
        PgKind::Enum { .. } => map_native(ty, overrides, Side::Param),
        PgKind::Array { element } => array_of(map_param_type(element, overrides)),
        PgKind::Composite { .. } | PgKind::Range { .. } | PgKind::Multirange { .. } => {
            ts("string", "Schema.String")
        }
        _ if is_native(ty) => map_native(ty, overrides, Side::Param),
        _ => map_text(ty),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Param,
    Result,
}

fn array_of(element: TsType) -> TsType {
    TsType {
        ts_type: format!("ReadonlyArray<{}>", element.ts_type),
        schema: format!("Schema.Array({})", element.schema),
    }
}

fn map_native(ty: &PgType, overrides: &BTreeMap<String, TsType>, side: Side) -> TsType {
    match &ty.kind {
        PgKind::Array { element } => {
            let element = override_for(element, overrides)
                .unwrap_or_else(|| map_native(element, overrides, side));
            array_of(element)
        }
        PgKind::Enum { labels } if !labels.is_empty() => {
            let quoted: Vec<String> = labels.iter().map(|v| json_string(v)).collect();
            TsType {
                ts_type: quoted.join(" | "),
                schema: format!("Schema.Literals([{}])", quoted.join(", ")),
            }
        }
        PgKind::Domain { base } => map_native(base, overrides, side),
        PgKind::Range { subtype } => {
            let sub = map_native(subtype, overrides, side);
            range_of(&sub)
        }
        PgKind::Multirange { range } => array_of(map_native(range, overrides, side)),
        _ => match (ty.name.as_str(), side) {
            // Objects cannot be bound (the driver infers types only for
            // scalars), so JSON parameters are sent as JSON text.
            ("json" | "jsonb", Side::Param) => ts("unknown", "Schema.fromJsonString(Schema.Json)"),
            _ => map_type_name(&ty.name),
        },
    }
}

fn range_of(sub: &TsType) -> TsType {
    TsType {
        ts_type: format!(
            "{{ readonly lower: {0} | null; readonly upper: {0} | null; readonly lowerInclusive: boolean; readonly upperInclusive: boolean; readonly empty: boolean }}",
            sub.ts_type
        ),
        schema: format!(
            "Schema.Struct({{ lower: Schema.NullOr({0}), upper: Schema.NullOr({0}), lowerInclusive: Schema.Boolean, upperInclusive: Schema.Boolean, empty: Schema.Boolean }})",
            sub.schema
        ),
    }
}

/// Types read through `::text`. A few extensions have a text form worth parsing.
fn map_text(ty: &PgType) -> TsType {
    match &strip_domain(ty).kind {
        PgKind::Enum { .. } => map_native(strip_domain(ty), &BTreeMap::new(), Side::Result),
        _ => match strip_domain(ty).name.as_str() {
            // pgvector prints `[1,2,3]`, which is JSON.
            "vector" | "halfvec" => ts(
                "ReadonlyArray<number>",
                "Schema.fromJsonString(Schema.Array(Schema.Number))",
            ),
            _ => ts("string", "Schema.String"),
        },
    }
}

/// Types read through `to_jsonb(...)`: composites become structs of their
/// fields' JSON forms.
fn map_json(ty: &PgType, overrides: &BTreeMap<String, TsType>) -> TsType {
    match &ty.kind {
        PgKind::Domain { base } => map_json(base, overrides),
        PgKind::Array { element } => array_of(map_json(element, overrides)),
        PgKind::Composite { fields } => {
            let types: Vec<String> = fields
                .iter()
                .map(|f| {
                    let mapped = map_json(&f.ty, overrides);
                    format!("readonly {}: {} | null", json_key(&f.name), mapped.ts_type)
                })
                .collect();
            let schemas: Vec<String> = fields
                .iter()
                .map(|f| {
                    let mapped = map_json(&f.ty, overrides);
                    format!("{}: Schema.NullOr({})", json_key(&f.name), mapped.schema)
                })
                .collect();
            TsType {
                ts_type: format!("{{ {} }}", types.join("; ")),
                schema: format!("Schema.Struct({{ {} }})", schemas.join(", ")),
            }
        }
        PgKind::Enum { .. } => map_native(ty, overrides, Side::Result),
        _ => match ty.name.as_str() {
            "bool" => ts("boolean", "Schema.Boolean"),
            "int2" | "int4" | "int8" | "float4" | "float8" | "oid" | "numeric" => {
                ts("number", "Schema.Number")
            }
            "uuid" => ts("string", "Schema.String.check(Schema.isGUID())"),
            "json" | "jsonb" => ts("unknown", "Schema.Json"),
            _ => ts("string", "Schema.String"),
        },
    }
}

fn json_key(name: &str) -> String {
    let mut chars = name.chars();
    let identifier = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if identifier {
        name.to_owned()
    } else {
        json_string(name)
    }
}

/// Mapping for built-in scalar types, matching how the `@effect/sql-pg` 4 driver decodes them.
pub fn map_type_name(name: &str) -> TsType {
    let (ts_type, schema) = match name.to_lowercase().as_str() {
        "uuid" => ("string", "Schema.String.check(Schema.isGUID())"),
        "text" | "varchar" | "bpchar" | "char" | "name" | "citext" | "date" | "timetz" | "inet"
        | "cidr" => ("string", "Schema.String"),
        "bool" => ("boolean", "Schema.Boolean"),
        "int2" | "int4" | "float4" | "float8" | "oid" => ("number", "Schema.Number"),
        "int8" | "time" => ("bigint", "Schema.BigInt"),
        "numeric" => ("string", "Schema.String"),
        "timestamp" | "timestamptz" => ("Date", "Schema.Date"),
        "bytea" => ("Uint8Array", "Schema.Uint8Array"),
        "json" | "jsonb" => ("unknown", "Schema.Json"),
        "interval" => (
            "{ readonly months: number; readonly days: number; readonly microseconds: bigint }",
            "Schema.Struct({ months: Schema.Number, days: Schema.Number, microseconds: Schema.BigInt })",
        ),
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

    fn array(element: PgType) -> PgType {
        PgType {
            name: format!("_{}", element.name),
            schema: "pg_catalog".into(),
            kind: PgKind::Array {
                element: Box::new(element),
            },
        }
    }

    #[test]
    fn maps_arrays_and_overrides() {
        let overrides = BTreeMap::new();
        assert_eq!(
            map_result_type(&array(PgType::simple("text")), &overrides).schema,
            "Schema.Array(Schema.String)"
        );
        assert_eq!(
            map_result_type(&PgType::simple("int8"), &overrides).ts_type,
            "bigint"
        );

        let mut overrides = BTreeMap::new();
        overrides.insert(
            "uuid".to_owned(),
            TsType {
                ts_type: "UserId".to_owned(),
                schema: "UserId".to_owned(),
            },
        );
        assert_eq!(
            map_result_type(&array(PgType::simple("uuid")), &overrides).schema,
            "Schema.Array(UserId)"
        );
    }

    fn ext(name: &str) -> PgType {
        PgType {
            name: name.into(),
            schema: "public".into(),
            kind: PgKind::Simple,
        }
    }

    fn mood() -> PgType {
        PgType {
            name: "mood".into(),
            schema: "public".into(),
            kind: PgKind::Enum {
                labels: vec!["happy".into(), "sad".into()],
            },
        }
    }

    #[test]
    fn picks_decode_strategies() {
        assert_eq!(decode_strategy(&PgType::simple("int8")), Decode::Native);
        assert_eq!(
            decode_strategy(&array(PgType::simple("uuid"))),
            Decode::Native
        );
        assert_eq!(decode_strategy(&mood()), Decode::Native);
        assert_eq!(decode_strategy(&array(mood())), Decode::TextArray);
        assert_eq!(decode_strategy(&ext("vector")), Decode::Text);
        assert_eq!(decode_strategy(&PgType::simple("money")), Decode::Text);
        assert_eq!(decode_strategy(&array(ext("ltree"))), Decode::TextArray);
        let point = PgType {
            name: "point3".into(),
            schema: "public".into(),
            kind: PgKind::Composite {
                fields: vec![crate::describe::PgField {
                    name: "x".into(),
                    ty: PgType::simple("float8"),
                }],
            },
        };
        assert_eq!(decode_strategy(&point), Decode::Json);
        assert_eq!(decode_strategy(&array(point.clone())), Decode::Json);
        assert_eq!(
            map_result_type(&point, &BTreeMap::new()).schema,
            "Schema.Struct({ x: Schema.NullOr(Schema.Number) })"
        );
        assert_eq!(
            map_param_type(&point, &BTreeMap::new()).schema,
            "Schema.String"
        );
    }

    #[test]
    fn maps_extension_types() {
        let none = BTreeMap::new();
        assert_eq!(
            map_result_type(&ext("vector"), &none).schema,
            "Schema.fromJsonString(Schema.Array(Schema.Number))"
        );
        assert_eq!(
            map_param_type(&ext("vector"), &none).schema,
            "Schema.fromJsonString(Schema.Array(Schema.Number))"
        );
        assert_eq!(
            map_result_type(&ext("ltree"), &none).schema,
            "Schema.String"
        );
        assert_eq!(
            map_result_type(&ext("geometry"), &none).schema,
            "Schema.String"
        );
        assert_eq!(
            map_result_type(&array(mood()), &none).schema,
            "Schema.Array(Schema.Literals([\"happy\", \"sad\"]))"
        );
        assert_eq!(
            map_result_type(&PgType::simple("jsonb"), &none).schema,
            "Schema.Json"
        );
        assert_eq!(
            map_param_type(&PgType::simple("jsonb"), &none).schema,
            "Schema.fromJsonString(Schema.Json)"
        );
        assert_eq!(
            map_result_type(&PgType::simple("bytea"), &none).schema,
            "Schema.Uint8Array"
        );
    }

    #[test]
    fn wraps_queries_with_columns_the_driver_cannot_decode() {
        use crate::describe::DescribedColumn;
        let query = crate::query::parse_sql_file(
            std::path::Path::new("/q.sql"),
            "-- name: Q :many\nSELECT id, embedding, tags FROM items;\n",
        )
        .unwrap()
        .remove(0);
        let column = |name: &str, ty: PgType| DescribedColumn {
            name: name.into(),
            ty,
            nullable: false,
            origin: None,
            facts: Default::default(),
        };
        let described = Described {
            params: vec![],
            columns: vec![
                column("id", PgType::simple("int4")),
                column("embedding", ext("vector")),
                column("tags", array(mood())),
            ],
            param_columns: vec![],
            constraints: vec![],
        };
        assert_eq!(
            runtime_sql(&query, &described).unwrap(),
            "WITH effql_result AS (\nSELECT id, embedding, tags FROM items\n)\nSELECT \"id\", \"embedding\"::text AS \"embedding\", \"tags\"::text[] AS \"tags\" FROM effql_result"
        );

        let plain = Described {
            params: vec![],
            columns: vec![column("id", PgType::simple("int4"))],
            param_columns: vec![],
            constraints: vec![],
        };
        assert_eq!(runtime_sql(&query, &plain).unwrap(), query.normalized_sql);

        let duplicate = Described {
            params: vec![],
            columns: vec![
                column("id", ext("ltree")),
                column("id", PgType::simple("int4")),
            ],
            param_columns: vec![],
            constraints: vec![],
        };
        let error = runtime_sql(&query, &duplicate).unwrap_err().to_string();
        assert!(error.contains("column \"id\" appears twice"), "{error}");
    }

    #[test]
    fn maps_enums() {
        let mood = PgType {
            name: "mood".into(),
            schema: "public".into(),
            kind: PgKind::Enum {
                labels: vec!["happy".into(), "sad".into()],
            },
        };
        let mapped = map_result_type(&mood, &BTreeMap::new());
        assert_eq!(mapped.ts_type, "\"happy\" | \"sad\"");
        assert_eq!(mapped.schema, "Schema.Literals([\"happy\", \"sad\"])");
    }
}
