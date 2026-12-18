//! effql: sqlc-style TypeScript code generation for Effect SQL.

pub mod analyze;
pub mod config;
pub mod db;
pub mod generator;
pub mod init;
pub mod migrations;
pub mod query;
pub mod sqlinfo;
pub mod types;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::ResolvedConfig;
use crate::types::{AnalyzedQuery, ParsedQuery};

/// Where the schema used for analysis comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaSource {
    /// The live database in `db.url`.
    Database,
    /// A scratch database built by running the `migrations` directory.
    Migrations,
}

impl SchemaSource {
    /// `Migrations` when the config has a `migrations` directory, else `Database`.
    pub fn default_for(config: &ResolvedConfig) -> Self {
        if config.migrations_dir.is_some() {
            Self::Migrations
        } else {
            Self::Database
        }
    }
}

pub struct GenerateResult {
    pub config_file: PathBuf,
    pub out_file: PathBuf,
    pub query_count: usize,
    pub source: SchemaSource,
    /// Number of migrations applied, when the source is `Migrations`.
    pub migration_count: usize,
}

/// Loads config and queries, analyzes them against Postgres and renders the module.
pub fn render(
    cwd: &Path,
    config_file: Option<&Path>,
    source: Option<SchemaSource>,
) -> Result<(GenerateResult, String)> {
    let config = config::load_config(cwd, config_file)?;
    let source = source.unwrap_or_else(|| SchemaSource::default_for(&config));
    let queries = query::load_queries(&config)?;

    let (analyzed, migration_count) = match source {
        SchemaSource::Database => (analyze::analyze_queries(&config, &queries)?, 0),
        SchemaSource::Migrations => analyze_from_migrations(&config, &queries)?,
    };
    let module = generator::render_effect_module(&analyzed);

    Ok((
        GenerateResult {
            config_file: config.config_file.clone(),
            out_file: generator::out_file(&config.out_dir),
            query_count: analyzed.len(),
            source,
            migration_count,
        },
        module,
    ))
}

/// Builds the schema from migrations in a scratch database and analyzes against it.
fn analyze_from_migrations(
    config: &ResolvedConfig,
    queries: &[ParsedQuery],
) -> Result<(Vec<AnalyzedQuery>, usize)> {
    let Some(dir) = &config.migrations_dir else {
        bail!(
            "--from migrations needs a `migrations` directory in {}",
            config.config_file.display()
        );
    };
    let migrations = migrations::load_migrations(dir)?;
    let shadow = migrations::ShadowDatabase::create(&config.shadow_url)?;
    let mut client = shadow.connect()?;
    migrations::apply_migrations(&mut client, &migrations)?;
    let analyzed = analyze::analyze_queries_with(&mut client, config, queries).with_context(
        || "Queries do not match the schema built from migrations; fix the query or the migration",
    )?;
    Ok((analyzed, migrations.len()))
}

pub fn generate(
    cwd: &Path,
    config_file: Option<&Path>,
    source: Option<SchemaSource>,
) -> Result<GenerateResult> {
    let (result, module) = render(cwd, config_file, source)?;
    if let Some(dir) = result.out_file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&result.out_file, module)?;
    Ok(result)
}

pub enum CheckOutcome {
    UpToDate(GenerateResult),
    Stale {
        result: GenerateResult,
        /// Unified diff from the file on disk to the freshly generated module.
        diff: String,
    },
}

/// Regenerates in memory and compares with the file on disk.
pub fn check(
    cwd: &Path,
    config_file: Option<&Path>,
    source: Option<SchemaSource>,
) -> Result<CheckOutcome> {
    let (result, module) = render(cwd, config_file, source)?;
    let current = std::fs::read_to_string(&result.out_file).ok();
    if current.as_deref() == Some(module.as_str()) {
        return Ok(CheckOutcome::UpToDate(result));
    }

    let name = result.out_file.display().to_string();
    let diff = similar::TextDiff::from_lines(current.as_deref().unwrap_or(""), &module)
        .unified_diff()
        .context_radius(3)
        .header(
            &format!("{name} (committed)"),
            &format!("{name} (expected)"),
        )
        .to_string();
    Ok(CheckOutcome::Stale { result, diff })
}
