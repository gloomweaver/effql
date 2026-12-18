//! Building the schema from plain `.sql` migrations in a scratch database.
//!
//! Migrations follow the Effect `Migrator` naming convention, `<id>_<name>.sql`
//! (for example `0001_create_users.sql`), and run in ascending id order. Each
//! file is sent as one simple-protocol batch, so it may hold several statements.
//!
//! The scratch ("shadow") database is created on the configured server with a
//! unique name from `template0`, so it starts empty, and is dropped afterwards.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use postgres::{Client, NoTls};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
}

/// Lists the `<id>_<name>.sql` files in `dir`, sorted by id.
pub fn load_migrations(dir: &Path) -> Result<Vec<Migration>> {
    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("Could not read migrations directory {}", dir.display()))?;

    let mut migrations = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if !path.is_file() || path.extension().is_none_or(|ext| ext != "sql") {
            continue;
        }
        let file_name = path.file_name().unwrap_or_default().to_string_lossy();
        let Some((id, name)) = parse_file_name(&file_name) else {
            bail!(
                "{}: migration files must be named <id>_<name>.sql, for example 0001_create_users.sql",
                path.display()
            );
        };
        migrations.push(Migration {
            id,
            name: name.to_owned(),
            path,
        });
    }

    migrations.sort_by_key(|migration| migration.id);
    for pair in migrations.windows(2) {
        if pair[0].id == pair[1].id {
            bail!(
                "Duplicate migration id {} in {} and {}",
                pair[0].id,
                pair[0].path.display(),
                pair[1].path.display()
            );
        }
    }

    if migrations.is_empty() {
        bail!("No <id>_<name>.sql migrations found in {}", dir.display());
    }

    Ok(migrations)
}

fn parse_file_name(file_name: &str) -> Option<(u64, &str)> {
    let stem = file_name.strip_suffix(".sql")?;
    let (id, name) = stem.split_once('_')?;
    if id.is_empty() || name.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((id.parse().ok()?, name))
}

/// Runs each migration in order, naming the failing file on error.
pub fn apply_migrations(client: &mut Client, migrations: &[Migration]) -> Result<()> {
    for migration in migrations {
        let sql = std::fs::read_to_string(&migration.path)
            .with_context(|| format!("Could not read {}", migration.path.display()))?;
        client.batch_execute(&sql).map_err(|error| {
            let detail = match error.as_db_error() {
                Some(db) => {
                    let position = match db.position() {
                        Some(postgres::error::ErrorPosition::Original(offset)) => {
                            let line = line_of(&sql, *offset as usize);
                            format!(" (line {line})")
                        }
                        _ => String::new(),
                    };
                    format!("{}{position}", db.message())
                }
                None => error.to_string(),
            };
            anyhow::anyhow!("Migration {} failed: {detail}", migration.path.display())
        })?;
    }
    Ok(())
}

/// Line number of a 1-based character offset reported by Postgres.
fn line_of(sql: &str, offset: usize) -> usize {
    sql.chars()
        .take(offset.saturating_sub(1))
        .filter(|c| *c == '\n')
        .count()
        + 1
}

/// A temporary database that is dropped when this value is dropped.
pub struct ShadowDatabase {
    server: postgres::Config,
    name: String,
}

impl ShadowDatabase {
    pub fn create(server_url: &str) -> Result<Self> {
        let server = postgres::Config::from_str(server_url)
            .context("Could not parse the database URL for the scratch database")?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let name = format!("effql_shadow_{}_{nanos}", std::process::id());

        let mut admin = server
            .connect(NoTls)
            .context("Could not connect to Postgres to create the scratch database")?;
        admin
            .batch_execute(&format!("CREATE DATABASE \"{name}\" TEMPLATE template0"))
            .map_err(|error| {
                anyhow::anyhow!(
                    "Could not create scratch database {name}: {}. effql builds the schema from migrations in a temporary database, so the role in db.url (or db.shadow_url) needs the CREATEDB privilege",
                    error.as_db_error().map_or_else(|| error.to_string(), |db| db.message().to_owned())
                )
            })?;

        Ok(Self { server, name })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn connect(&self) -> Result<Client> {
        let mut config = self.server.clone();
        config.dbname(&self.name);
        config
            .connect(NoTls)
            .with_context(|| format!("Could not connect to scratch database {}", self.name))
    }
}

impl Drop for ShadowDatabase {
    fn drop(&mut self) {
        if let Ok(mut admin) = self.server.connect(NoTls) {
            // WITH (FORCE) needs Postgres 13+; fall back for older servers.
            let drop = format!("DROP DATABASE IF EXISTS \"{}\"", self.name);
            if admin
                .batch_execute(&format!("{drop} WITH (FORCE)"))
                .is_err()
            {
                let _ = admin.batch_execute(&drop);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_migrator_file_names() {
        assert_eq!(
            parse_file_name("0001_create_users.sql"),
            Some((1, "create_users"))
        );
        assert_eq!(parse_file_name("12_a_b.sql"), Some((12, "a_b")));
        assert_eq!(parse_file_name("create_users.sql"), None);
        assert_eq!(parse_file_name("0001.sql"), None);
        assert_eq!(parse_file_name("0001_.sql"), None);
    }

    #[test]
    fn loads_in_id_order_and_rejects_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["10_c.sql", "2_b.sql", "0001_a.sql", "README.md"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let names: Vec<_> = load_migrations(dir.path())
            .unwrap()
            .into_iter()
            .map(|m| m.name)
            .collect();
        assert_eq!(names, vec!["a", "b", "c"]);

        std::fs::write(dir.path().join("02_dup.sql"), "").unwrap();
        let error = load_migrations(dir.path()).unwrap_err().to_string();
        assert!(error.contains("Duplicate migration id 2"), "{error}");
    }

    #[test]
    fn rejects_badly_named_and_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_migrations(dir.path()).is_err());
        std::fs::write(dir.path().join("users.sql"), "").unwrap();
        let error = load_migrations(dir.path()).unwrap_err().to_string();
        assert!(error.contains("<id>_<name>.sql"), "{error}");
    }

    #[test]
    fn reports_lines() {
        assert_eq!(line_of("a\nb\nc", 1), 1);
        assert_eq!(line_of("a\nb\nc", 3), 2);
    }
}
