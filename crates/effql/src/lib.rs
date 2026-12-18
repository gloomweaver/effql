//! effql: sqlc-style TypeScript code generation for Effect SQL.

pub mod analyze;
pub mod config;
pub mod generator;
pub mod init;
pub mod query;
pub mod types;

use std::path::{Path, PathBuf};

use anyhow::Result;

pub struct GenerateResult {
    pub config_file: PathBuf,
    pub out_file: PathBuf,
    pub query_count: usize,
}

/// Loads config and queries, analyzes them against Postgres and renders the module.
pub fn render(cwd: &Path, config_file: Option<&Path>) -> Result<(GenerateResult, String)> {
    let config = config::load_config(cwd, config_file)?;
    let queries = query::load_queries(&config)?;
    let analyzed = analyze::analyze_queries(&config, &queries)?;
    let module = generator::render_effect_module(&analyzed);

    Ok((
        GenerateResult {
            config_file: config.config_file.clone(),
            out_file: generator::out_file(&config.out_dir),
            query_count: analyzed.len(),
        },
        module,
    ))
}

pub fn generate(cwd: &Path, config_file: Option<&Path>) -> Result<GenerateResult> {
    let (result, module) = render(cwd, config_file)?;
    if let Some(dir) = result.out_file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&result.out_file, module)?;
    Ok(result)
}

pub enum CheckOutcome {
    UpToDate(GenerateResult),
    Stale(GenerateResult),
}

/// Regenerates in memory and compares with the file on disk.
pub fn check(cwd: &Path, config_file: Option<&Path>) -> Result<CheckOutcome> {
    let (result, module) = render(cwd, config_file)?;
    let current = std::fs::read_to_string(&result.out_file).ok();
    Ok(if current.as_deref() == Some(module.as_str()) {
        CheckOutcome::UpToDate(result)
    } else {
        CheckOutcome::Stale(result)
    })
}
