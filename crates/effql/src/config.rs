//! Loading `effql.toml` / `effql.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::types::TsType;

pub const CONFIG_NAMES: &[&str] = &["effql.toml", "effql.json"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserConfig {
    #[serde(default = "default_dialect")]
    dialect: String,
    db: UserDbConfig,
    queries: Vec<String>,
    out_dir: String,
    /// Directory of `<id>_<name>.sql` migrations that define the schema.
    #[serde(default)]
    migrations: Option<String>,
    #[serde(default)]
    types: BTreeMap<String, UserTypeOverride>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDbConfig {
    url: String,
    /// Server where effql may create a scratch database for migrations
    /// (defaults to `url`). Needs the CREATEDB privilege.
    #[serde(default)]
    shadow_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserTypeOverride {
    ts_type: String,
    schema: String,
}

fn default_dialect() -> String {
    "postgres".to_owned()
}

#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    pub root_dir: PathBuf,
    pub config_file: PathBuf,
    pub db_url: String,
    pub query_patterns: Vec<String>,
    pub out_dir: PathBuf,
    /// Migrations directory, when the schema comes from migrations.
    pub migrations_dir: Option<PathBuf>,
    /// Server for the scratch database built from migrations.
    pub shadow_url: String,
    /// Overrides keyed by lowercase Postgres type name.
    pub types: BTreeMap<String, TsType>,
}

pub fn find_config_file(cwd: &Path) -> Option<PathBuf> {
    CONFIG_NAMES
        .iter()
        .map(|name| cwd.join(name))
        .find(|path| path.is_file())
}

pub fn load_config(cwd: &Path, config_file: Option<&Path>) -> Result<ResolvedConfig> {
    let config_file = match config_file {
        Some(path) => cwd.join(path),
        None => find_config_file(cwd).with_context(|| {
            format!(
                "Could not find an effql config file in {}. Looked for: {}",
                cwd.display(),
                CONFIG_NAMES.join(", ")
            )
        })?,
    };

    let contents = std::fs::read_to_string(&config_file)
        .with_context(|| format!("Could not read {}", config_file.display()))?;

    let env = |name: &str| std::env::var(name).ok();
    parse_config(&config_file, &contents, &env)
}

pub fn parse_config(
    config_file: &Path,
    contents: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<ResolvedConfig> {
    let is_json = config_file.extension().is_some_and(|ext| ext == "json");
    let user: UserConfig = if is_json {
        serde_json::from_str(contents)
            .with_context(|| format!("Invalid config in {}", config_file.display()))?
    } else {
        toml::from_str(contents)
            .with_context(|| format!("Invalid config in {}", config_file.display()))?
    };

    if user.dialect != "postgres" {
        bail!(
            "Unsupported dialect \"{}\" in {}: only \"postgres\" is supported",
            user.dialect,
            config_file.display()
        );
    }

    let db_url = expand_env(&user.db.url, env)
        .with_context(|| format!("Invalid db.url in {}", config_file.display()))?;
    if db_url.is_empty() {
        bail!(
            "db.url in {} resolved to an empty string",
            config_file.display()
        );
    }

    let shadow_url = match &user.db.shadow_url {
        Some(url) => expand_env(url, env)
            .with_context(|| format!("Invalid db.shadow_url in {}", config_file.display()))?,
        None => db_url.clone(),
    };

    if user.queries.is_empty() {
        bail!("queries must contain at least one glob pattern");
    }

    if user.out_dir.is_empty() {
        bail!("out_dir must not be empty");
    }

    let config_file = absolute(config_file);
    let root_dir = config_file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    Ok(ResolvedConfig {
        out_dir: normalize(&root_dir.join(&user.out_dir)),
        migrations_dir: user
            .migrations
            .filter(|dir| !dir.is_empty())
            .map(|dir| normalize(&root_dir.join(dir))),
        shadow_url,
        root_dir,
        config_file,
        db_url,
        query_patterns: user.queries,
        types: user
            .types
            .into_iter()
            .map(|(name, value)| {
                (
                    name.to_lowercase(),
                    TsType {
                        ts_type: value.ts_type,
                        schema: value.schema,
                    },
                )
            })
            .collect(),
    })
}

/// Expands `${VAR}` and `${VAR:-default}` references.
pub fn expand_env(value: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<String> {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;

    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            bail!("unterminated ${{ in \"{value}\"");
        };
        let expr = &after[..end];
        let (name, default) = match expr.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (expr, None),
        };

        match (env(name).filter(|v| !v.is_empty()), default) {
            (Some(v), _) => out.push_str(&v),
            (None, Some(default)) => out.push_str(default),
            (None, None) => bail!("environment variable {name} is not set"),
        }

        rest = &after[end + 1..];
    }

    out.push_str(rest);
    Ok(out)
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize(path)
    } else {
        normalize(
            &std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path),
        )
    }
}

/// Lexically removes `.` and `..` components.
fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        (name == "DATABASE_URL").then(|| "postgres://env".to_owned())
    }

    #[test]
    fn parses_toml_with_env_and_overrides() {
        let config = parse_config(
            Path::new("/repo/effql.toml"),
            r#"
queries = ["./sql/**/*.sql"]
out_dir = "./generated"

[db]
url = "${DATABASE_URL}"

[types.CITEXT]
ts_type = "string"
schema = "Schema.String"
"#,
            &env,
        )
        .unwrap();

        assert_eq!(config.db_url, "postgres://env");
        assert_eq!(config.root_dir, PathBuf::from("/repo"));
        assert_eq!(config.out_dir, PathBuf::from("/repo/generated"));
        assert_eq!(config.types["citext"].schema, "Schema.String");
        assert_eq!(config.migrations_dir, None);
        assert_eq!(config.shadow_url, "postgres://env");
    }

    #[test]
    fn parses_migrations_and_shadow_url() {
        let config = parse_config(
            Path::new("/repo/effql.toml"),
            r#"
queries = ["./sql/*.sql"]
out_dir = "./generated"
migrations = "./db/migrations"

[db]
url = "postgres://app"
shadow_url = "${DATABASE_URL}"
"#,
            &env,
        )
        .unwrap();
        assert_eq!(
            config.migrations_dir,
            Some(PathBuf::from("/repo/db/migrations"))
        );
        assert_eq!(config.shadow_url, "postgres://env");
    }

    #[test]
    fn parses_json() {
        let config = parse_config(
            Path::new("/repo/effql.json"),
            r#"{"db":{"url":"postgres://x"},"queries":["q.sql"],"out_dir":"out"}"#,
            &env,
        )
        .unwrap();
        assert_eq!(config.db_url, "postgres://x");
    }

    #[test]
    fn expands_defaults() {
        assert_eq!(
            expand_env("${NOPE:-a}/${DATABASE_URL}", &env).unwrap(),
            "a/postgres://env"
        );
        assert!(expand_env("${NOPE}", &env).is_err());
    }

    #[test]
    fn rejects_unknown_keys_and_dialects() {
        let unknown = parse_config(
            Path::new("/repo/effql.toml"),
            "queries=[\"a\"]\nout_dir=\"o\"\noutDir=\"o\"\n[db]\nurl=\"x\"\n",
            &env,
        );
        assert!(unknown.is_err());

        let dialect = parse_config(
            Path::new("/repo/effql.toml"),
            "dialect=\"mysql\"\nqueries=[\"a\"]\nout_dir=\"o\"\n[db]\nurl=\"x\"\n",
            &env,
        );
        assert!(format!("{:#}", dialect.unwrap_err()).contains("Unsupported dialect"));
    }
}
