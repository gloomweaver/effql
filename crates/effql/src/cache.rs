//! The offline query cache: one JSON file per query under `.effql/`.
//!
//! `effql prepare` describes every query and writes `query-<sha256>.json`,
//! keyed by a hash of the SQL that runs. One file per query, rather than one
//! big file, keeps merge conflicts rare. `effql generate --offline` reads the
//! cache instead of connecting to Postgres, and `effql check` fails when the
//! cache no longer matches the queries or the schema.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::describe::Described;
use crate::types::ParsedQuery;

/// Bumped when the file format changes; older files count as stale.
pub const CACHE_VERSION: u32 = 3;

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    effql_cache: u32,
    /// For people reading the file; the key is the hash of `sql`.
    query: String,
    sql: String,
    describe: Described,
}

pub fn key(sql: &str) -> String {
    let digest = Sha256::digest(sql.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn file_for(dir: &Path, query: &ParsedQuery) -> PathBuf {
    dir.join(format!("query-{}.json", key(&query.normalized_sql)))
}

fn render(query: &ParsedQuery, described: &Described) -> String {
    let entry = Entry {
        effql_cache: CACHE_VERSION,
        query: query.name.clone(),
        sql: query.normalized_sql.clone(),
        describe: described.clone(),
    };
    let mut json = serde_json::to_string_pretty(&entry).expect("cache entries serialize");
    json.push('\n');
    json
}

enum Lookup {
    Found(Described),
    Missing,
    Unreadable(String),
}

fn lookup(dir: &Path, query: &ParsedQuery) -> Lookup {
    let file = file_for(dir, query);
    let Ok(contents) = std::fs::read_to_string(&file) else {
        return Lookup::Missing;
    };
    match serde_json::from_str::<Entry>(&contents) {
        Ok(entry) if entry.effql_cache == CACHE_VERSION && entry.sql == query.normalized_sql => {
            Lookup::Found(entry.describe)
        }
        Ok(entry) if entry.effql_cache != CACHE_VERSION => Lookup::Unreadable(format!(
            "{} was written by another effql version",
            file.display()
        )),
        Ok(_) => Lookup::Unreadable(format!("{} does not match its query", file.display())),
        Err(error) => Lookup::Unreadable(format!("{} is not valid: {error}", file.display())),
    }
}

/// Reads every query's description from the cache, failing on the first gap.
pub fn read_all(dir: &Path, queries: &[ParsedQuery]) -> Result<Vec<Described>> {
    queries
        .iter()
        .map(|query| match lookup(dir, query) {
            Lookup::Found(described) => Ok(described),
            Lookup::Missing => bail!(
                "{}: {} is not in the query cache {}; run effql prepare with a database and commit {}",
                query.location(),
                query.name,
                dir.display(),
                dir.display()
            ),
            Lookup::Unreadable(why) => {
                bail!("{}: {}: {why}; run effql prepare", query.location(), query.name)
            }
        })
        .collect()
}

pub struct WriteResult {
    pub written: usize,
    pub removed: usize,
}

/// Writes one file per query and removes cache files no query uses any more.
pub fn write_all(
    dir: &Path,
    queries: &[ParsedQuery],
    described: &[Described],
) -> Result<WriteResult> {
    std::fs::create_dir_all(dir).with_context(|| format!("Could not create {}", dir.display()))?;
    let mut keep = BTreeSet::new();
    let mut written = 0;
    for (query, described) in queries.iter().zip(described) {
        let file = file_for(dir, query);
        let contents = render(query, described);
        if std::fs::read_to_string(&file).ok().as_deref() != Some(contents.as_str()) {
            std::fs::write(&file, contents)
                .with_context(|| format!("Could not write {}", file.display()))?;
            written += 1;
        }
        keep.insert(file);
    }

    let mut removed = 0;
    for file in cache_files(dir)? {
        if !keep.contains(&file) {
            std::fs::remove_file(&file)
                .with_context(|| format!("Could not remove {}", file.display()))?;
            removed += 1;
        }
    }
    Ok(WriteResult { written, removed })
}

/// Differences between the cache and fresh descriptions, one line each.
pub fn verify(dir: &Path, queries: &[ParsedQuery], described: &[Described]) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    let mut used = BTreeSet::new();
    for (query, fresh) in queries.iter().zip(described) {
        used.insert(file_for(dir, query));
        match lookup(dir, query) {
            Lookup::Found(cached) if &cached == fresh => {}
            Lookup::Found(_) => problems.push(format!(
                "{} ({}) changed since the cache was written",
                query.name,
                query.location()
            )),
            Lookup::Missing => problems.push(format!(
                "{} ({}) is missing from the cache",
                query.name,
                query.location()
            )),
            Lookup::Unreadable(why) => problems.push(format!("{}: {why}", query.name)),
        }
    }
    for file in cache_files(dir)? {
        if !used.contains(&file) {
            problems.push(format!("{} is not used by any query", file.display()));
        }
    }
    Ok(problems)
}

fn cache_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("query-") && name.ends_with(".json") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::describe::{DescribedColumn, PgType};
    use crate::query::parse_sql_file;

    fn queries(sql: &str) -> Vec<ParsedQuery> {
        parse_sql_file(Path::new("/repo/q.sql"), sql).unwrap()
    }

    fn described(nullable: bool) -> Described {
        Described {
            params: vec![PgType::simple("int4")],
            columns: vec![DescribedColumn {
                name: "n".into(),
                ty: PgType::simple("int4"),
                nullable,
                origin: None,
                facts: Default::default(),
            }],
            param_columns: vec![],
            constraints: vec![],
        }
    }

    #[test]
    fn round_trips_and_detects_staleness() {
        let dir = tempfile::tempdir().unwrap();
        let qs = queries("-- name: A :one\nSELECT @n::int4 AS n;\n");
        assert!(read_all(dir.path(), &qs).is_err());

        let result = write_all(dir.path(), &qs, &[described(false)]).unwrap();
        assert_eq!(result.written, 1);
        assert_eq!(read_all(dir.path(), &qs).unwrap(), vec![described(false)]);
        // Writing the same thing again touches nothing.
        assert_eq!(
            write_all(dir.path(), &qs, &[described(false)])
                .unwrap()
                .written,
            0
        );

        assert!(
            verify(dir.path(), &qs, &[described(false)])
                .unwrap()
                .is_empty()
        );
        let problems = verify(dir.path(), &qs, &[described(true)]).unwrap();
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0].contains("A (/repo/q.sql:1) changed"),
            "{problems:?}"
        );

        // Editing the SQL changes the key: the old file is unused, the new one missing.
        let edited = queries("-- name: A :one\nSELECT @n::int4 + 1 AS n;\n");
        let problems = verify(dir.path(), &edited, &[described(false)]).unwrap();
        assert_eq!(problems.len(), 2, "{problems:?}");
        let error = read_all(dir.path(), &edited).unwrap_err().to_string();
        assert!(error.contains("run effql prepare"), "{error}");

        let result = write_all(dir.path(), &edited, &[described(false)]).unwrap();
        assert_eq!((result.written, result.removed), (1, 1));
    }
}
