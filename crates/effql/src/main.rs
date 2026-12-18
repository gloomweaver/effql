use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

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
    },
    /// Fail if the generated module is out of date (for CI)
    Check {
        /// Path to the config file (default: effql.toml, then effql.json)
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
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
        Command::Generate { config } => {
            let result = effql::generate(&cwd, config.as_deref())?;
            println!(
                "Generated {} queries to {}",
                result.query_count,
                result.out_file.display()
            );
        }
        Command::Check { config } => match effql::check(&cwd, config.as_deref())? {
            effql::CheckOutcome::UpToDate(result) => {
                println!(
                    "{} is up to date ({} queries)",
                    result.out_file.display(),
                    result.query_count
                );
            }
            effql::CheckOutcome::Stale(result) => {
                eprintln!(
                    "effql: {} is out of date; run effql generate",
                    result.out_file.display()
                );
                return Ok(ExitCode::FAILURE);
            }
        },
    }

    Ok(ExitCode::SUCCESS)
}
