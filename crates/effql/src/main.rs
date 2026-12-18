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
        /// Schema to analyze against (default: migrations when configured, else database)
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
        /// Schema to check against (default: migrations when configured, else database)
        #[arg(long, value_enum)]
        from: Option<SourceArg>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum SourceArg {
    /// The live database in db.url
    Database,
    /// A scratch database built from the migrations directory
    Migrations,
}

impl SourceArg {
    fn source(self) -> SchemaSource {
        match self {
            Self::Database => SchemaSource::Database,
            Self::Migrations => SchemaSource::Migrations,
        }
    }
}

fn describe_source(result: &effql::GenerateResult) -> String {
    match result.source {
        SchemaSource::Database => "database".to_owned(),
        SchemaSource::Migrations => match result.migration_count {
            1 => "1 migration".to_owned(),
            n => format!("{n} migrations"),
        },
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
        Command::Generate { config, from } => {
            let result = effql::generate(&cwd, config.as_deref(), from.map(SourceArg::source))?;
            println!(
                "Generated {} queries to {} (schema from {})",
                result.query_count,
                result.out_file.display(),
                describe_source(&result)
            );
        }
        Command::Check { config, from } => {
            match effql::check(&cwd, config.as_deref(), from.map(SourceArg::source))? {
                effql::CheckOutcome::UpToDate(result) => {
                    println!(
                        "{} is up to date ({} queries, schema from {})",
                        result.out_file.display(),
                        result.query_count,
                        describe_source(&result)
                    );
                }
                effql::CheckOutcome::Stale { result, diff } => {
                    eprint!("{diff}");
                    let message = format!(
                        "{} does not match the schema from {}; run effql generate and commit the result",
                        result.out_file.display(),
                        describe_source(&result)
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
            }
        }
    }

    Ok(ExitCode::SUCCESS)
}
