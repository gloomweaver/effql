//! A throwaway PGlite database for building the schema from migrations
//! without a Postgres server.
//!
//! PGlite is Postgres compiled to WebAssembly, so it runs in Node, not in
//! this binary. effql starts `pglite-server.mjs` (shipped in `@effql/cli`),
//! which serves an in-memory PGlite over the Postgres wire protocol on a
//! local port; Parse and Describe then work exactly as against a server.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};

use anyhow::{Context, Result, bail};
use postgres::Client;
use serde::Deserialize;

/// Environment variable naming the helper script; set by the `effql` npm launcher.
pub const HELPER_ENV: &str = "EFFQL_PGLITE_HELPER";
/// Environment variable naming the Node executable (default `node`).
pub const NODE_ENV: &str = "EFFQL_NODE";
const HELPER_FILE: &str = "pglite-server.mjs";

pub struct PgliteServer {
    child: Child,
    // Dropping stdin tells the helper to exit.
    stdin: Option<ChildStdin>,
    port: u16,
    pub version: String,
}

#[derive(Deserialize)]
struct Ready {
    port: u16,
    version: String,
}

impl PgliteServer {
    pub fn start(root_dir: &Path, extensions: &[String]) -> Result<Self> {
        let helper = find_helper()?;
        let node = std::env::var(NODE_ENV).unwrap_or_else(|_| "node".to_owned());
        let mut child = Command::new(&node)
            .arg(&helper)
            .args(extensions)
            .current_dir(root_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| {
                format!(
                    "Could not run {node} to start PGlite. The PGlite shadow database needs Node.js; set {NODE_ENV} to its path"
                )
            })?;

        let stdout = child.stdout.take().expect("stdout is piped");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .context("Could not read from the PGlite helper")?;

        let ready: Ready = match serde_json::from_str(line.trim()) {
            Ok(ready) => ready,
            Err(_) => {
                let _ = child.kill();
                let mut stderr = String::new();
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut stderr);
                }
                let _ = child.wait();
                let detail = stderr.trim();
                bail!(
                    "Could not start the PGlite shadow database: {}",
                    if detail.is_empty() {
                        line.trim()
                    } else {
                        detail
                    }
                );
            }
        };

        let stdin = child.stdin.take();
        Ok(Self {
            child,
            stdin,
            port: ready.port,
            version: ready.version,
        })
    }

    pub fn url(&self) -> String {
        format!(
            "postgres://postgres@127.0.0.1:{}/postgres?sslmode=disable",
            self.port
        )
    }

    pub fn connect(&self) -> Result<Client> {
        crate::db::connect(&self.url()).context("Could not connect to the PGlite shadow database")
    }
}

impl Drop for PgliteServer {
    fn drop(&mut self) {
        drop(self.stdin.take());
        // Give the helper a moment to exit on its own, then make sure.
        for _ in 0..20 {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `EFFQL_PGLITE_HELPER`, else `packages/cli/bin/` when running a cargo build
/// from the effql repository.
fn find_helper() -> Result<PathBuf> {
    if let Ok(path) = std::env::var(HELPER_ENV) {
        return Ok(PathBuf::from(path));
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1) {
            let candidate = dir.join("packages/cli/bin").join(HELPER_FILE);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    bail!(
        "Could not find {HELPER_FILE}. The PGlite shadow database runs through the @effql/cli npm package: run effql with npx or from node_modules/.bin, or set {HELPER_ENV}"
    )
}
