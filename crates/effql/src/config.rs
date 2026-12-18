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
    #[serde(default)]
    db: UserDbConfig,
    /// Directory for the offline query cache written by `effql prepare`.
    #[serde(default)]
    cache_dir: Option<String>,
    queries: Vec<String>,
    out_dir: String,
    /// "single" (default): everything in out_dir/index.ts. "per-file": one
    /// module per .sql file, shared.ts, and an index.ts that re-exports them.
    #[serde(default)]
    layout: Option<String>,
    /// Extension of imports between generated files (default ".js").
    #[serde(default)]
    import_extension: Option<String>,
    /// Directory of `<id>_<name>.sql` migrations that define the schema.
    #[serde(default)]
    migrations: Option<String>,
    #[serde(default)]
    types: BTreeMap<String, UserTypeOverride>,
    /// Overrides for one column, keyed "table.column" or "schema.table.column".
    #[serde(default)]
    columns: BTreeMap<String, UserTypeOverride>,
    #[serde(default)]
    shadow: UserShadowConfig,
    /// Branded types to generate: "keys" (primary keys and the foreign keys
    /// that reference them) and/or "domains".
    #[serde(default)]
    brands: Vec<String>,
    /// Brand name overrides: "table.column" or "schema.table.column" for keys,
    /// a domain name for domains.
    #[serde(default)]
    brand_names: BTreeMap<String, String>,
    /// Map constraint violations of INSERT, UPDATE and DELETE queries to
    /// typed errors, one class per constraint.
    #[serde(default)]
    constraint_errors: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserShadowConfig {
    /// `postgres` or `pglite` (default: postgres when db.shadow_url or db.url is set).
    #[serde(default)]
    engine: Option<String>,
    /// PGlite extensions to load, by CREATE EXTENSION name (for example "vector").
    #[serde(default)]
    extensions: Vec<String>,
}

/// Where the scratch database for migrations runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowEngine {
    /// A temporary database on the `db.shadow_url` (or `db.url`) server.
    Postgres,
    /// An in-memory PGlite started through Node.
    Pglite,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDbConfig {
    /// Optional: without it, effql generates from migrations or the offline cache.
    #[serde(default)]
    url: Option<String>,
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
    /// `db.url`, unless it is missing or resolves to an empty string.
    db_url: Setting,
    pub query_patterns: Vec<String>,
    pub out_dir: PathBuf,
    pub layout: crate::generator::Layout,
    /// Migrations directory, when the schema comes from migrations.
    pub migrations_dir: Option<PathBuf>,
    /// Server for the scratch database built from migrations.
    shadow_url: Setting,
    /// Offline query cache directory (default `.effql` next to the config).
    pub cache_dir: PathBuf,
    pub shadow_engine: ShadowEngine,
    /// PGlite extensions to load for the shadow database.
    pub shadow_extensions: Vec<String>,
    pub brand_keys: bool,
    pub brand_domains: bool,
    pub brand_names: BTreeMap<String, String>,
    pub constraint_errors: bool,
    /// Overrides keyed by lowercase Postgres type name.
    pub types: BTreeMap<String, TsType>,
    /// Overrides keyed by "table.column" or "schema.table.column".
    pub columns: BTreeMap<String, TsType>,
}

/// A connection string that may be unset; the reason is kept for the error
/// shown when a command actually needs it.
#[derive(Debug, Clone)]
enum Setting {
    Set(String),
    Unset(String),
}

impl ResolvedConfig {
    pub fn db_url(&self) -> Result<&str> {
        match &self.db_url {
            Setting::Set(url) => Ok(url),
            Setting::Unset(why) => bail!(
                "{why}. Set db.url in {} (or the variable it reads), or generate offline from the query cache with --offline",
                self.config_file.display()
            ),
        }
    }

    pub fn has_db_url(&self) -> bool {
        matches!(self.db_url, Setting::Set(_))
    }

    /// Server for scratch databases: `db.shadow_url`, else `db.url`.
    pub fn shadow_url(&self) -> Result<&str> {
        match &self.shadow_url {
            Setting::Set(url) => Ok(url),
            Setting::Unset(why) => bail!(
                "{why}. effql builds the schema from migrations in a scratch database: set db.shadow_url or db.url in {}",
                self.config_file.display()
            ),
        }
    }

    pub fn has_shadow_url(&self) -> bool {
        matches!(self.shadow_url, Setting::Set(_))
    }
}

fn resolve_setting(
    key: &str,
    value: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Setting {
    match value {
        None => Setting::Unset(format!("{key} is not set")),
        Some(raw) => match expand_env(raw, env) {
            Ok(url) if url.is_empty() => Setting::Unset(format!("{key} is empty")),
            Ok(url) => Setting::Set(url),
            Err(error) => Setting::Unset(format!("{key} could not be read: {error}")),
        },
    }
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

    let db_url = resolve_setting("db.url", user.db.url.as_deref(), env);
    let shadow_url = match &user.db.shadow_url {
        Some(url) => resolve_setting("db.shadow_url", Some(url), env),
        None => db_url.clone(),
    };

    let shadow_engine = match user.shadow.engine.as_deref() {
        Some("postgres") => ShadowEngine::Postgres,
        Some("pglite") => ShadowEngine::Pglite,
        Some(other) => bail!(
            "Unknown shadow.engine \"{other}\" in {}: expected \"postgres\" or \"pglite\"",
            config_file.display()
        ),
        None if matches!(shadow_url, Setting::Set(_)) => ShadowEngine::Postgres,
        None => ShadowEngine::Pglite,
    };

    for brand in &user.brands {
        if brand != "keys" && brand != "domains" {
            bail!(
                "Unknown brands entry \"{brand}\" in {}: expected \"keys\" or \"domains\"",
                config_file.display()
            );
        }
    }

    let per_file = match user.layout.as_deref() {
        None | Some("single") => false,
        Some("per-file") => true,
        Some(other) => bail!(
            "Unknown layout \"{other}\" in {}: expected \"single\" or \"per-file\"",
            config_file.display()
        ),
    };
    let import_extension = user.import_extension.unwrap_or_else(|| ".js".to_owned());
    if !matches!(import_extension.as_str(), ".js" | ".ts" | "") {
        bail!(
            "Unknown import_extension \"{import_extension}\" in {}: expected \".js\", \".ts\" or \"\"",
            config_file.display()
        );
    }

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
        layout: crate::generator::Layout {
            per_file,
            import_extension,
        },
        migrations_dir: user
            .migrations
            .filter(|dir| !dir.is_empty())
            .map(|dir| normalize(&root_dir.join(dir))),
        shadow_url,
        shadow_engine,
        shadow_extensions: user.shadow.extensions,
        brand_keys: user.brands.iter().any(|b| b == "keys"),
        brand_domains: user.brands.iter().any(|b| b == "domains"),
        brand_names: user.brand_names,
        constraint_errors: user.constraint_errors,
        cache_dir: normalize(&root_dir.join(user.cache_dir.as_deref().unwrap_or(".effql"))),
        root_dir,
        config_file,
        db_url,
        query_patterns: user.queries,
        columns: user
            .columns
            .into_iter()
            .map(|(name, value)| {
                (
                    name,
                    TsType {
                        ts_type: value.ts_type,
                        schema: value.schema,
                    },
                )
            })
            .collect(),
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

        assert_eq!(config.db_url().unwrap(), "postgres://env");
        assert_eq!(config.cache_dir, PathBuf::from("/repo/.effql"));
        assert_eq!(config.root_dir, PathBuf::from("/repo"));
        assert_eq!(config.out_dir, PathBuf::from("/repo/generated"));
        assert_eq!(config.types["citext"].schema, "Schema.String");
        assert_eq!(config.migrations_dir, None);
        assert_eq!(config.shadow_url().unwrap(), "postgres://env");
    }

    #[test]
    fn db_url_is_optional_until_needed() {
        let config = parse_config(
            Path::new("/repo/effql.toml"),
            "queries = [\"q.sql\"]\nout_dir = \"o\"\ncache_dir = \"cache\"\n[db]\nurl = \"${NOPE}\"\n",
            &env,
        )
        .unwrap();
        assert!(!config.has_db_url());
        assert_eq!(config.cache_dir, PathBuf::from("/repo/cache"));
        let error = format!("{:#}", config.db_url().unwrap_err());
        assert!(
            error.contains("environment variable NOPE is not set"),
            "{error}"
        );
        assert!(error.contains("--offline"), "{error}");

        let config = parse_config(
            Path::new("/repo/effql.toml"),
            "queries = [\"q.sql\"]\nout_dir = \"o\"\n",
            &env,
        )
        .unwrap();
        assert!(!config.has_db_url());
        assert!(config.shadow_url().is_err());

        let config = parse_config(
            Path::new("/repo/effql.toml"),
            "queries = [\"q.sql\"]\nout_dir = \"o\"\n[db]\nurl = \"${NOPE:-}\"\n",
            &env,
        )
        .unwrap();
        assert!(!config.has_db_url());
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
        assert_eq!(config.shadow_url().unwrap(), "postgres://env");
    }

    #[test]
    fn picks_the_shadow_engine() {
        let parse = |extra: &str| {
            parse_config(
                Path::new("/repo/effql.toml"),
                &format!("queries = [\"q.sql\"]\nout_dir = \"o\"\nmigrations = \"m\"\n{extra}"),
                &env,
            )
        };
        assert_eq!(parse("").unwrap().shadow_engine, ShadowEngine::Pglite);
        assert_eq!(
            parse("[db]\nurl = \"postgres://x\"\n")
                .unwrap()
                .shadow_engine,
            ShadowEngine::Postgres
        );
        let config = parse("[db]\nurl = \"postgres://x\"\n[shadow]\nengine = \"pglite\"\nextensions = [\"vector\"]\n")
            .unwrap();
        assert_eq!(config.shadow_engine, ShadowEngine::Pglite);
        assert_eq!(config.shadow_extensions, ["vector"]);
        assert!(parse("[shadow]\nengine = \"sqlite\"\n").is_err());
    }

    #[test]
    fn parses_json() {
        let config = parse_config(
            Path::new("/repo/effql.json"),
            r#"{"db":{"url":"postgres://x"},"queries":["q.sql"],"out_dir":"out"}"#,
            &env,
        )
        .unwrap();
        assert_eq!(config.db_url().unwrap(), "postgres://x");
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
