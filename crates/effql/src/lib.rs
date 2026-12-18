//! effql: sqlc-style TypeScript code generation for Effect SQL.

pub mod analyze;
pub mod brands;
pub mod cache;
pub mod config;
pub mod db;
pub mod describe;
pub mod generator;
pub mod init;
pub mod migrations;
pub mod pglite;
pub mod plans;
pub mod query;
pub mod sqlinfo;
pub mod types;
pub mod watch;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::ResolvedConfig;
use crate::describe::Described;
use crate::types::ParsedQuery;

/// Where the schema used for analysis comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaSource {
    /// The live database in `db.url`.
    Database,
    /// A scratch database built by running the `migrations` directory.
    Migrations,
    /// The offline query cache written by `effql prepare`.
    Cache,
}

impl SchemaSource {
    /// `Cache` when `EFFQL_OFFLINE` is set, else `Migrations` when the config
    /// has a `migrations` directory, else `Database` when `db.url` is set,
    /// else `Cache`.
    pub fn default_for(config: &ResolvedConfig) -> Self {
        let offline = std::env::var("EFFQL_OFFLINE")
            .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        if offline {
            Self::Cache
        } else if config.migrations_dir.is_some() {
            Self::Migrations
        } else if config.has_db_url() {
            Self::Database
        } else {
            Self::Cache
        }
    }
}

/// How generate, check and render get their schema.
#[derive(Debug, Default, Clone, Copy)]
pub struct Options {
    /// Where the schema comes from (default: [`SchemaSource::default_for`]).
    pub source: Option<SchemaSource>,
    /// EXPLAIN every query and report sequential scans no index can avoid.
    pub check_plans: bool,
}

impl From<Option<SchemaSource>> for Options {
    fn from(source: Option<SchemaSource>) -> Self {
        Self {
            source,
            check_plans: false,
        }
    }
}

pub struct GenerateResult {
    pub config_file: PathBuf,
    /// The entry module, `index.ts`.
    pub out_file: PathBuf,
    /// Every file generated (the first is `out_file`).
    pub files: Vec<PathBuf>,
    pub query_count: usize,
    pub source: SchemaSource,
    /// Number of migrations applied, when the source is `Migrations`.
    pub migration_count: usize,
    /// Findings of `--check-plans` (empty when it is off).
    pub plan_warnings: Vec<plans::PlanWarning>,
}

struct Loaded {
    config: ResolvedConfig,
    queries: Vec<ParsedQuery>,
    described: Vec<Described>,
    source: SchemaSource,
    migration_count: usize,
    plan_warnings: Vec<plans::PlanWarning>,
}

/// Query descriptions and `--check-plans` findings.
type Inspected = (Vec<Described>, Vec<plans::PlanWarning>);

/// Describes the queries and, with `check_plans`, lints their plans.
fn inspect(
    client: &mut postgres::Client,
    queries: &[ParsedQuery],
    check_plans: bool,
) -> Result<Inspected> {
    let described = describe::describe_queries(client, queries)?;
    let warnings = if check_plans {
        plans::lint_queries(client, queries, &described)?
    } else {
        Vec::new()
    };
    Ok((described, warnings))
}

fn load(cwd: &Path, config_file: Option<&Path>, options: Options) -> Result<Loaded> {
    let config = config::load_config(cwd, config_file)?;
    let source = options
        .source
        .unwrap_or_else(|| SchemaSource::default_for(&config));
    let queries = query::load_queries(&config)?;
    if options.check_plans && source == SchemaSource::Cache {
        bail!(
            "--check-plans needs a database or migrations to EXPLAIN against, not the offline cache"
        );
    }

    let ((described, plan_warnings), migration_count) = match source {
        SchemaSource::Database => {
            let mut client = db::connect(config.db_url()?).with_context(|| {
                format!(
                    "Could not connect to the database in {}",
                    config.config_file.display()
                )
            })?;
            (inspect(&mut client, &queries, options.check_plans)?, 0)
        }
        SchemaSource::Migrations => {
            describe_from_migrations(&config, &queries, options.check_plans)?
        }
        SchemaSource::Cache => (
            (cache::read_all(&config.cache_dir, &queries)?, Vec::new()),
            0,
        ),
    };

    Ok(Loaded {
        config,
        queries,
        described,
        source,
        migration_count,
        plan_warnings,
    })
}

/// Loads config and queries, analyzes them and renders the module. The
/// string is the entry module (`index.ts`).
pub fn render(
    cwd: &Path,
    config_file: Option<&Path>,
    options: impl Into<Options>,
) -> Result<(GenerateResult, String)> {
    let loaded = load(cwd, config_file, options.into())?;
    let (result, mut files) = render_loaded(&loaded)?;
    Ok((result, files.swap_remove(0).1))
}

type Files = Vec<(PathBuf, String)>;

fn render_loaded(loaded: &Loaded) -> Result<(GenerateResult, Files)> {
    let analyzed = analyze::analyze_queries(&loaded.config, &loaded.queries, &loaded.described)?;
    let files = generator::render_files(&loaded.config.out_dir, &loaded.config.layout, &analyzed)?;
    Ok((
        GenerateResult {
            config_file: loaded.config.config_file.clone(),
            out_file: files[0].0.clone(),
            files: files.iter().map(|(path, _)| path.clone()).collect(),
            query_count: analyzed.len(),
            source: loaded.source,
            migration_count: loaded.migration_count,
            plan_warnings: loaded.plan_warnings.clone(),
        },
        files,
    ))
}

/// `.ts` files in `out_dir` that effql wrote earlier and no longer generates.
fn stale_files(out_dir: &Path, files: &Files) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(out_dir) else {
        return Vec::new();
    };
    let mut stale: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "ts"))
        .filter(|path| !files.iter().any(|(p, _)| p == path))
        .filter(|path| {
            std::fs::read_to_string(path).is_ok_and(|text| {
                text.lines()
                    .take(3)
                    .any(|line| line == generator::GENERATED_MARKER)
            })
        })
        .collect();
    stale.sort();
    stale
}

/// Builds the schema from migrations in a scratch database and describes against it.
fn describe_from_migrations(
    config: &ResolvedConfig,
    queries: &[ParsedQuery],
    check_plans: bool,
) -> Result<(Inspected, usize)> {
    let Some(dir) = &config.migrations_dir else {
        bail!(
            "--from migrations needs a `migrations` directory in {}",
            config.config_file.display()
        );
    };
    let migrations = migrations::load_migrations(dir)?;
    let describe = |client: &mut postgres::Client| {
        migrations::apply_migrations(client, &migrations)?;
        inspect(client, queries, check_plans).with_context(|| {
            "Queries do not match the schema built from migrations; fix the query or the migration"
        })
    };
    let described = match config.shadow_engine {
        config::ShadowEngine::Postgres => {
            let shadow = migrations::ShadowDatabase::create(config.shadow_url()?)?;
            describe(&mut shadow.connect()?)?
        }
        config::ShadowEngine::Pglite => {
            let server = pglite::PgliteServer::start(&config.root_dir, &config.shadow_extensions)?;
            describe(&mut server.connect()?)?
        }
    };
    Ok((described, migrations.len()))
}

pub fn generate(
    cwd: &Path,
    config_file: Option<&Path>,
    options: impl Into<Options>,
) -> Result<GenerateResult> {
    let loaded = load(cwd, config_file, options.into())?;
    let (result, files) = render_loaded(&loaded)?;
    let out_dir = &loaded.config.out_dir;
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("Could not create {}", out_dir.display()))?;
    for stale in stale_files(out_dir, &files) {
        std::fs::remove_file(&stale)
            .with_context(|| format!("Could not remove {}", stale.display()))?;
    }
    for (path, contents) in &files {
        std::fs::write(path, contents)
            .with_context(|| format!("Could not write {}", path.display()))?;
    }
    Ok(result)
}

pub struct PrepareResult {
    pub cache_dir: PathBuf,
    pub query_count: usize,
    pub written: usize,
    pub removed: usize,
    pub source: SchemaSource,
    pub migration_count: usize,
}

/// Describes every query and writes the offline cache.
pub fn prepare(
    cwd: &Path,
    config_file: Option<&Path>,
    source: Option<SchemaSource>,
) -> Result<PrepareResult> {
    if source == Some(SchemaSource::Cache) {
        bail!(
            "effql prepare needs a database or migrations; it cannot read from the cache it writes"
        );
    }
    let config = config::load_config(cwd, config_file)?;
    let source = match source.unwrap_or_else(|| SchemaSource::default_for(&config)) {
        // EFFQL_OFFLINE or no db.url: prepare still needs a schema.
        SchemaSource::Cache if config.migrations_dir.is_some() => SchemaSource::Migrations,
        SchemaSource::Cache => SchemaSource::Database,
        other => other,
    };
    let loaded = load(cwd, config_file, Some(source).into())?;
    // Fail on queries that would not generate (for example :one without columns).
    analyze::analyze_queries(&loaded.config, &loaded.queries, &loaded.described)?;
    let written = cache::write_all(&loaded.config.cache_dir, &loaded.queries, &loaded.described)?;
    Ok(PrepareResult {
        cache_dir: loaded.config.cache_dir.clone(),
        query_count: loaded.queries.len(),
        written: written.written,
        removed: written.removed,
        source: loaded.source,
        migration_count: loaded.migration_count,
    })
}

pub enum CheckOutcome {
    UpToDate(GenerateResult),
    Stale {
        result: GenerateResult,
        /// Unified diff from the file on disk to the freshly generated module.
        diff: String,
    },
    /// The module is current but the offline cache is not.
    StaleCache {
        result: GenerateResult,
        problems: Vec<String>,
    },
}

/// Regenerates in memory and compares with the file on disk. When the schema
/// comes from a database or migrations and the cache directory exists, the
/// cache must match too.
pub fn check(
    cwd: &Path,
    config_file: Option<&Path>,
    options: impl Into<Options>,
) -> Result<CheckOutcome> {
    let loaded = load(cwd, config_file, options.into())?;
    let (result, files) = render_loaded(&loaded)?;
    let mut diff = String::new();
    for (path, module) in &files {
        let current = std::fs::read_to_string(path).ok();
        if current.as_deref() != Some(module.as_str()) {
            let name = path.display().to_string();
            diff.push_str(
                &similar::TextDiff::from_lines(current.as_deref().unwrap_or(""), module)
                    .unified_diff()
                    .context_radius(3)
                    .header(
                        &format!("{name} (committed)"),
                        &format!("{name} (expected)"),
                    )
                    .to_string(),
            );
        }
    }
    for stale in stale_files(&loaded.config.out_dir, &files) {
        diff.push_str(&format!(
            "{} is no longer generated; delete it\n",
            stale.display()
        ));
    }
    if !diff.is_empty() {
        return Ok(CheckOutcome::Stale { result, diff });
    }

    if loaded.source != SchemaSource::Cache && loaded.config.cache_dir.is_dir() {
        let problems = cache::verify(&loaded.config.cache_dir, &loaded.queries, &loaded.described)?;
        if !problems.is_empty() {
            return Ok(CheckOutcome::StaleCache { result, problems });
        }
    }
    Ok(CheckOutcome::UpToDate(result))
}
