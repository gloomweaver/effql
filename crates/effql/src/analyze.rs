//! Turning what Postgres reported ([`Described`]) into typed parameters and
//! result fields. Nothing here talks to the database, so the same code runs
//! on a live description and on one read from the offline cache.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow};

use crate::config::ResolvedConfig;
use crate::describe::{Described, PgKind, PgType};
use crate::types::{
    AnalyzedField, AnalyzedParameter, AnalyzedQuery, ParsedQuery, QueryMode, TsType,
};

pub fn analyze_queries(
    config: &ResolvedConfig,
    queries: &[ParsedQuery],
    described: &[Described],
) -> Result<Vec<AnalyzedQuery>> {
    queries
        .iter()
        .zip(described)
        .map(|(query, described)| analyze_query(config, query, described))
        .collect()
}

pub fn analyze_query(
    config: &ResolvedConfig,
    query: &ParsedQuery,
    described: &Described,
) -> Result<AnalyzedQuery> {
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
            let mapped = map_type(ty, &config.types);
            Ok(AnalyzedParameter {
                name: param.name.clone(),
                index: param.index,
                pg_type: ty.name.clone(),
                ts_type: mapped.ts_type,
                schema: mapped.schema,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let fields = if query.mode == QueryMode::Exec {
        Vec::new()
    } else {
        if described.columns.is_empty() {
            return Err(anyhow!(
                "{}: {} is :{} but returns no columns; use :exec or add a RETURNING clause",
                query.location(),
                query.name,
                mode_name(query.mode)
            ));
        }
        described
            .columns
            .iter()
            .map(|column| {
                let mapped = map_type(&column.ty, &config.types);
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
            .collect()
    };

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

pub fn map_type(ty: &PgType, overrides: &BTreeMap<String, TsType>) -> TsType {
    if let Some(found) = overrides.get(&ty.name.to_lowercase()) {
        return found.clone();
    }

    match &ty.kind {
        PgKind::Array { element } => {
            let mapped = map_type(element, overrides);
            TsType {
                ts_type: format!("ReadonlyArray<{}>", mapped.ts_type),
                schema: format!("Schema.Array({})", mapped.schema),
            }
        }
        PgKind::Enum { labels } if !labels.is_empty() => {
            let quoted: Vec<String> = labels.iter().map(|v| json_string(v)).collect();
            TsType {
                ts_type: quoted.join(" | "),
                schema: format!("Schema.Literals([{}])", quoted.join(", ")),
            }
        }
        PgKind::Domain { base } => map_type(base, overrides),
        _ => map_type_name(&ty.name),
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
            map_type(&array(PgType::simple("text")), &overrides).schema,
            "Schema.Array(Schema.String)"
        );
        assert_eq!(
            map_type(&PgType::simple("int8"), &overrides).ts_type,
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
            map_type(&array(PgType::simple("uuid")), &overrides).schema,
            "Schema.Array(UserId)"
        );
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
        let mapped = map_type(&mood, &BTreeMap::new());
        assert_eq!(mapped.ts_type, "\"happy\" | \"sad\"");
        assert_eq!(mapped.schema, "Schema.Literals([\"happy\", \"sad\"])");
    }
}
