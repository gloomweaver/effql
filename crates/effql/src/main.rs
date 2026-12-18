use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use effql::SchemaSource;

/// sqlc-style TypeScript code generation for Effect SQL.
#[derive(Parser)]
#[command(name = "effql", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create effql.toml and sql/queries.sql
    Init {
        /// Path of the config file to create (effql.toml or effql.json)
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
    /// Analyze queries against Postgres and write the generated module
    Generate {
        /// Path to the config file (default: effql.toml, then effql.json)
        #[arg(short, long)]
        config: Option<PathBuf>,
        #[command(flatten)]
        source: SourceArgs,
        /// Keep running and regenerate when the config, a query file, a
        /// migration or the offline cache changes
        #[arg(short, long)]
        watch: bool,
    },
    /// Describe every query and write the offline cache (.effql/) for --offline
    ///
    /// Commit the cache directory: generate and check then work in CI and on
    /// machines without a database (`--offline`, `EFFQL_OFFLINE=true`, or no
    /// db.url). `effql check` fails when the cache is stale.
    Prepare {
        /// Path to the config file (default: effql.toml, then effql.json)
        #[arg(short, long)]
        config: Option<PathBuf>,
        /// Schema to describe against (default: migrations when configured, else database)
        #[arg(long, value_enum)]
        from: Option<SourceArg>,
    },
    /// Fail if the generated module does not match the schema (for CI)
    ///
    /// With a `migrations` directory in the config, effql builds the schema by
    /// running the migrations in a scratch database, so CI catches a migration
    /// that changed a table without the queries being regenerated.
    Check {
        /// Path to the config file (default: effql.toml, then effql.json)
        #[arg(short, long)]
        config: Option<PathBuf>,
        #[command(flatten)]
        source: SourceArgs,
    },
}

#[derive(clap::Args)]
struct SourceArgs {
    /// Schema to analyze against (default: migrations when configured, else
    /// database, else the offline cache)
    #[arg(long, value_enum, conflicts_with = "offline")]
    from: Option<SourceArg>,
    /// Use the offline cache written by effql prepare (same as --from cache)
    #[arg(long)]
    offline: bool,
    /// EXPLAIN every query and report sequential scans that no index can
    /// avoid (check fails on them). Silence one query with a
    /// `-- effql:allow-seq-scan` comment
    #[arg(long)]
    check_plans: bool,
}

impl SourceArgs {
    fn options(&self) -> effql::Options {
        effql::Options {
            source: if self.offline {
                Some(SchemaSource::Cache)
            } else {
                self.from.map(SourceArg::source)
            },
            check_plans: self.check_plans,
        }
    }
}

/// Prints `--check-plans` findings; returns whether there were any.
fn report_plans(cwd: &std::path::Path, warnings: &[effql::plans::PlanWarning]) -> bool {
    let github = std::env::var_os("GITHUB_ACTIONS").is_some();
    for warning in warnings {
        let file = warning
            .source_file
            .strip_prefix(cwd)
            .unwrap_or(&warning.source_file);
        eprintln!(
            "{}:{}: {}: {}",
            file.display(),
            warning.line,
            warning.query,
            warning.message
        );
        if github {
            println!(
                "::warning file={},line={},title=effql plan {}::{}",
                file.display(),
                warning.line,
                warning.query,
                warning.message
            );
        }
    }
    if !warnings.is_empty() {
        eprintln!(
            "effql: {} plan warning(s); add an index, or mark the query with -- {}",
            warnings.len(),
            effql::plans::ALLOW_DIRECTIVE
        );
    }
    !warnings.is_empty()
}

#[derive(Clone, Copy, ValueEnum)]
enum SourceArg {
    /// The live database in db.url
    Database,
    /// A scratch database built from the migrations directory
    Migrations,
    /// The offline cache written by effql prepare
    Cache,
}

impl SourceArg {
    fn source(self) -> SchemaSource {
        match self {
            Self::Database => SchemaSource::Database,
            Self::Migrations => SchemaSource::Migrations,
            Self::Cache => SchemaSource::Cache,
        }
    }
}

fn describe_source(source: SchemaSource, migration_count: usize) -> String {
    match source {
        SchemaSource::Database => "database".to_owned(),
        SchemaSource::Migrations => match migration_count {
            1 => "1 migration".to_owned(),
            n => format!("{n} migrations"),
        },
        SchemaSource::Cache => "offline cache".to_owned(),
    }
}

fn generate_once(
    cwd: &std::path::Path,
    config: Option<&std::path::Path>,
    source: &SourceArgs,
) -> anyhow::Result<()> {
    let result = effql::generate(cwd, config, source.options())?;
    report_plans(cwd, &result.plan_warnings);
    println!(
        "Generated {} queries to {} (schema from {})",
        result.query_count,
        result.out_file.display(),
        describe_source(result.source, result.migration_count)
    );
    Ok(())
}

/// Regenerates on every change; errors are printed and the watch goes on.
fn watch_and_generate(
    cwd: &std::path::Path,
    config: Option<&std::path::Path>,
    source: &SourceArgs,
) -> anyhow::Result<ExitCode> {
    use std::io::Write;
    let mut state = effql::watch::fingerprint(&effql::watch::inputs(cwd, config));
    loop {
        if let Err(error) = generate_once(cwd, config, source) {
            eprintln!("effql: {error:#}");
        }
        let watched = state.iter().filter(|(_, meta)| meta.is_some()).count();
        println!("Watching {watched} files for changes (Ctrl+C to stop)");
        std::io::stdout().flush()?;
        state = effql::watch::wait_for_change(
            cwd,
            config,
            &state,
            std::time::Duration::from_millis(300),
        );
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("effql: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let cwd = std::env::current_dir()?;

    match cli.command {
        Command::Init { config } => {
            let result = effql::init::init_project(&cwd, config.as_deref())?;
            println!("Created {}", result.config_file.display());
            if result.queries_file_created {
                println!("Created {}", result.queries_file.display());
            }
            println!("Next steps:");
            println!("  1. Set DATABASE_URL");
            println!("  2. Edit ./sql/queries.sql");
            println!("  3. Run effql generate");
        }
        Command::Generate {
            config,
            source,
            watch,
        } => {
            if watch {
                return watch_and_generate(&cwd, config.as_deref(), &source);
            }
            generate_once(&cwd, config.as_deref(), &source)?;
        }
        Command::Prepare { config, from } => {
            let result = effql::prepare(&cwd, config.as_deref(), from.map(SourceArg::source))?;
            println!(
                "Prepared {} queries in {} ({} written, {} removed; schema from {})",
                result.query_count,
                result.cache_dir.display(),
                result.written,
                result.removed,
                describe_source(result.source, result.migration_count)
            );
        }
        Command::Check { config, source } => {
            let outcome = effql::check(&cwd, config.as_deref(), source.options())?;
            let result = match &outcome {
                effql::CheckOutcome::UpToDate(result)
                | effql::CheckOutcome::Stale { result, .. }
                | effql::CheckOutcome::StaleCache { result, .. } => result,
            };
            let bad_plans = report_plans(&cwd, &result.plan_warnings);
            match outcome {
                effql::CheckOutcome::UpToDate(_) if bad_plans => return Ok(ExitCode::FAILURE),
                effql::CheckOutcome::UpToDate(result) => {
                    println!(
                        "{} is up to date ({} queries, schema from {})",
                        result.out_file.display(),
                        result.query_count,
                        describe_source(result.source, result.migration_count)
                    );
                }
                effql::CheckOutcome::Stale { result, diff } => {
                    eprint!("{diff}");
                    let message = format!(
                        "{} does not match the schema from {}; run effql generate and commit the result",
                        result.out_file.display(),
                        describe_source(result.source, result.migration_count)
                    );
                    if std::env::var_os("GITHUB_ACTIONS").is_some() {
                        let file = result
                            .out_file
                            .strip_prefix(&cwd)
                            .unwrap_or(&result.out_file);
                        println!(
                            "::error file={},title=effql check::{message}",
                            file.display()
                        );
                    }
                    eprintln!("effql: {message}");
                    return Ok(ExitCode::FAILURE);
                }
                effql::CheckOutcome::StaleCache { result, problems } => {
                    for problem in &problems {
                        eprintln!("  {problem}");
                    }
                    let cache = effql::config::load_config(&cwd, config.as_deref())
                        .map(|c| c.cache_dir.display().to_string())
                        .unwrap_or_else(|_| ".effql".to_owned());
                    let message = format!(
                        "the query cache {cache} is out of date ({} queries, schema from {}); run effql prepare and commit the result",
                        result.query_count,
                        describe_source(result.source, result.migration_count)
                    );
                    if std::env::var_os("GITHUB_ACTIONS").is_some() {
                        println!("::error title=effql check::{message}");
                    }
                    eprintln!("effql: {message}");
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
    }

    Ok(ExitCode::SUCCESS)
}
