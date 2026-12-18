//! `effql init`: writes a starter config and query file.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub const DEFAULT_CONFIG_FILE: &str = "effql.toml";
pub const DEFAULT_QUERIES_FILE: &str = "sql/queries.sql";

pub struct InitResult {
    pub config_file: PathBuf,
    pub queries_file: PathBuf,
    pub queries_file_created: bool,
}

pub fn init_project(cwd: &Path, config_file: Option<&Path>) -> Result<InitResult> {
    let config_file = cwd.join(config_file.unwrap_or(Path::new(DEFAULT_CONFIG_FILE)));
    if config_file.exists() {
        bail!("Config file already exists: {}", config_file.display());
    }

    let root = config_file.parent().unwrap_or(cwd);
    std::fs::create_dir_all(root)?;
    let contents = if config_file.extension().is_some_and(|ext| ext == "json") {
        render_json_config()
    } else {
        render_toml_config()
    };
    std::fs::write(&config_file, contents)
        .with_context(|| format!("Could not write {}", config_file.display()))?;

    let queries_file = root.join(DEFAULT_QUERIES_FILE);
    let queries_file_created = !queries_file.exists();
    if queries_file_created {
        std::fs::create_dir_all(queries_file.parent().expect("has parent"))?;
        std::fs::write(&queries_file, render_queries_file())?;
    }

    Ok(InitResult {
        config_file,
        queries_file,
        queries_file_created,
    })
}

pub fn render_toml_config() -> String {
    [
        "dialect = \"postgres\"",
        "queries = [\"./sql/**/*.sql\"]",
        "out_dir = \"./generated\"",
        "# Branded ids: users.id becomes UserId, and foreign keys to it share the brand.",
        "# Add \"domains\" to brand CREATE DOMAIN types too.",
        "brands = [\"keys\"]",
        "# Typed errors (UsersEmailKeyViolation, ...) for constraint violations in writes.",
        "constraint_errors = true",
        "",
        "[db]",
        "# ${VAR} and ${VAR:-default} read environment variables.",
        "url = \"${DATABASE_URL:-postgres://postgres:postgres@127.0.0.1:5432/postgres}\"",
        "",
    ]
    .join("\n")
}

fn render_json_config() -> String {
    "{\n  \"dialect\": \"postgres\",\n  \"db\": {\n    \"url\": \"${DATABASE_URL:-postgres://postgres:postgres@127.0.0.1:5432/postgres}\"\n  },\n  \"queries\": [\"./sql/**/*.sql\"],\n  \"out_dir\": \"./generated\",\n  \"brands\": [\"keys\"]\n}\n".to_owned()
}

pub fn render_queries_file() -> String {
    "-- name: Healthcheck :one\nSELECT now() AS current_time;\n".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_config_and_queries_and_refuses_to_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let result = init_project(dir.path(), None).unwrap();
        assert!(result.queries_file_created);
        assert_eq!(
            std::fs::read_to_string(&result.config_file).unwrap(),
            render_toml_config()
        );

        let config =
            crate::config::parse_config(&result.config_file, &render_toml_config(), &|_| None)
                .unwrap();
        assert_eq!(
            config.db_url().unwrap(),
            "postgres://postgres:postgres@127.0.0.1:5432/postgres"
        );

        assert!(init_project(dir.path(), None).is_err());
    }

    #[test]
    fn json_config_parses() {
        let config =
            crate::config::parse_config(Path::new("/x/effql.json"), &render_json_config(), &|_| {
                None
            })
            .unwrap();
        assert_eq!(config.query_patterns, vec!["./sql/**/*.sql"]);
    }
}
