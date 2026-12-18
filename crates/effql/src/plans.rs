//! `--check-plans`: EXPLAIN every query with sequential scans disabled and
//! report the scans Postgres still has to do, because no index can serve them.
//!
//! Dev and CI databases are small, so the planner would pick a sequential
//! scan for almost everything. With `enable_seqscan = off` it picks an index
//! whenever one fits; a `Seq Scan` left in the plan means there is none.
//! Plans are generic (parameters stay `$n`), so they do not depend on values.

use std::path::PathBuf;

use anyhow::{Context, Result};
use postgres::{Client, SimpleQueryMessage};
use serde_json::Value;

use crate::describe::Described;
use crate::types::ParsedQuery;

/// Comment that turns the check off for one query.
pub const ALLOW_DIRECTIVE: &str = "effql:allow-seq-scan";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanWarning {
    pub query: String,
    pub source_file: PathBuf,
    pub line: usize,
    pub message: String,
}

pub fn lint_queries(
    client: &mut Client,
    queries: &[ParsedQuery],
    described: &[Described],
) -> Result<Vec<PlanWarning>> {
    let version: i32 = client
        .query_one("SELECT current_setting('server_version_num')::int4", &[])?
        .get(0);

    let mut warnings = Vec::new();
    for (query, described) in queries.iter().zip(described) {
        if allowed(&query.sql) || !plannable(&query.normalized_sql) {
            continue;
        }
        let plan = explain(client, query, described, version).with_context(|| {
            format!(
                "{}:{}: could not EXPLAIN {}",
                query.source_file.display(),
                query.line,
                query.name
            )
        })?;
        let mut findings = Vec::new();
        if let Some(root) = plan.get(0).and_then(|p| p.get("Plan")) {
            collect(root, None, &mut findings);
        }
        findings.dedup();
        warnings.extend(findings.into_iter().map(|message| PlanWarning {
            query: query.name.clone(),
            source_file: query.source_file.clone(),
            line: query.line,
            message,
        }));
    }
    Ok(warnings)
}

fn allowed(sql: &str) -> bool {
    sql.lines().any(|line| {
        line.split_once("--").is_some_and(|(_, comment)| {
            comment.split_whitespace().collect::<String>() == ALLOW_DIRECTIVE
        })
    })
}

/// Statements EXPLAIN accepts.
fn plannable(sql: &str) -> bool {
    use pg_query::protobuf::node::Node as N;
    let Ok(parsed) = pg_query::parse(sql, 0) else {
        return false;
    };
    parsed.protobuf.stmts.first().is_some_and(|stmt| {
        matches!(
            stmt.stmt.as_ref().and_then(|s| s.node.as_ref()),
            Some(
                N::SelectStmt(_)
                    | N::InsertStmt(_)
                    | N::UpdateStmt(_)
                    | N::DeleteStmt(_)
                    | N::MergeStmt(_)
            )
        )
    })
}

/// The JSON plan of `query`, generic over its parameters.
fn explain(
    client: &mut Client,
    query: &ParsedQuery,
    described: &Described,
    version: i32,
) -> Result<Value> {
    let mut tx = client.transaction()?;
    tx.batch_execute("SET LOCAL enable_seqscan = off")?;
    let text = if version >= 160000 || described.params.is_empty() {
        let options = if described.params.is_empty() {
            "FORMAT JSON"
        } else {
            "FORMAT JSON, GENERIC_PLAN"
        };
        simple_text(
            &mut tx,
            &format!("EXPLAIN ({options}) {}", query.normalized_sql),
        )?
    } else {
        // Before Postgres 16: a prepared statement forced to a generic plan.
        let types: Vec<String> = described.params.iter().map(|t| t.sql_name()).collect();
        tx.batch_execute(&format!(
            "SET LOCAL plan_cache_mode = force_generic_plan; PREPARE effql_plan ({}) AS {}",
            types.join(", "),
            query.normalized_sql
        ))?;
        let nulls = vec!["NULL"; types.len()].join(", ");
        let text = simple_text(
            &mut tx,
            &format!("EXPLAIN (FORMAT JSON) EXECUTE effql_plan ({nulls})"),
        )?;
        tx.batch_execute("DEALLOCATE effql_plan")?;
        text
    };
    tx.rollback()?;
    serde_json::from_str(&text).context("EXPLAIN returned a plan effql cannot read")
}

fn simple_text(tx: &mut postgres::Transaction<'_>, sql: &str) -> Result<String> {
    for message in tx.simple_query(sql)? {
        if let SimpleQueryMessage::Row(row) = message {
            return Ok(row.get(0).unwrap_or_default().to_owned());
        }
    }
    anyhow::bail!("EXPLAIN returned no plan")
}

/// Walks the plan tree; `join` is the nearest join node above.
fn collect(node: &Value, join: Option<&str>, findings: &mut Vec<String>) {
    let node_type = node.get("Node Type").and_then(Value::as_str).unwrap_or("");
    if node_type == "Seq Scan" {
        let relation = node
            .get("Relation Name")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let relation = match node.get("Schema").and_then(Value::as_str) {
            Some(schema) if schema != "public" => format!("{schema}.{relation}"),
            _ => relation.to_owned(),
        };
        if let Some(filter) = node.get("Filter").and_then(Value::as_str) {
            findings.push(format!(
                "Seq Scan on {relation} with filter {filter}: no index serves it"
            ));
        } else if let Some(join) = join {
            findings.push(format!(
                "Seq Scan on {relation} under a {join}: no index on the join key"
            ));
        }
    }
    let join = match node_type {
        "Nested Loop" | "Hash Join" | "Merge Join" => Some(node_type),
        // A Hash node only builds the table for the join above it.
        "Hash" | "Materialize" | "Sort" | "Memoize" => join,
        _ => None,
    };
    if let Some(Value::Array(children)) = node.get("Plans") {
        for child in children {
            collect(child, join, findings);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_allow_directive() {
        assert!(allowed("SELECT * FROM t -- effql:allow-seq-scan"));
        assert!(allowed("-- effql: allow-seq-scan\nSELECT 1"));
        assert!(!allowed("SELECT '-- effql' FROM t"));
    }

    #[test]
    fn finds_filtered_and_joined_seq_scans() {
        let plan: Value = serde_json::json!({
            "Node Type": "Hash Join",
            "Plans": [
                {"Node Type": "Seq Scan", "Relation Name": "posts", "Schema": "public"},
                {"Node Type": "Hash", "Plans": [
                    {"Node Type": "Seq Scan", "Relation Name": "users", "Schema": "app",
                     "Filter": "(email = $1)"}
                ]}
            ]
        });
        let mut findings = Vec::new();
        collect(&plan, None, &mut findings);
        assert_eq!(
            findings,
            [
                "Seq Scan on posts under a Hash Join: no index on the join key",
                "Seq Scan on app.users with filter (email = $1): no index serves it"
            ]
        );

        let listing = serde_json::json!({"Node Type": "Seq Scan", "Relation Name": "posts"});
        let mut findings = Vec::new();
        collect(&listing, None, &mut findings);
        assert!(findings.is_empty());
    }

    #[test]
    fn plans_only_dml() {
        assert!(plannable("SELECT 1"));
        assert!(plannable("DELETE FROM t WHERE id = $1"));
        assert!(!plannable("CREATE TABLE t (id int)"));
    }
}
