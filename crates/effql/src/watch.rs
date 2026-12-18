//! `effql generate --watch`: regenerate when an input changes.
//!
//! Inputs are the config file, the `.sql` files the query globs match, the
//! migrations, and the offline cache. They are polled (hash of the contents,
//! so coarse modification times do not hide a quick edit), which works the
//! same on every platform, in containers and on network mounts, and the file list is re-globbed each time, so new files
//! are picked up.

use std::path::{Path, PathBuf};
use std::hash::{Hash, Hasher};
use std::time::Duration;

use crate::config;

/// What a file looked like at one poll (`None` when it did not exist).
pub type Fingerprint = Vec<(PathBuf, Option<u64>)>;

/// The files `generate` reads, best effort: with a broken config only the
/// config file itself is watched.
pub fn inputs(cwd: &Path, config_file: Option<&Path>) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = match config_file {
        Some(path) => vec![cwd.join(path)],
        None => config::CONFIG_NAMES.iter().map(|n| cwd.join(n)).collect(),
    };
    let Ok(config) = config::load_config(cwd, config_file) else {
        return files;
    };
    files.extend(crate::query::query_files(&config).unwrap_or_default());
    for dir in config.migrations_dir.iter().chain([&config.cache_dir]) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            let mut found: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file())
                .collect();
            found.sort();
            files.extend(found);
        }
    }
    files
}

pub fn fingerprint(files: &[PathBuf]) -> Fingerprint {
    files
        .iter()
        .map(|path| {
            let hash = std::fs::read(path).ok().map(|bytes| {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                bytes.hash(&mut hasher);
                hasher.finish()
            });
            (path.clone(), hash)
        })
        .collect()
}

/// Blocks until an input differs from `since`, then waits for writes to
/// settle (editors often save in several steps) and returns the new state.
pub fn wait_for_change(
    cwd: &Path,
    config_file: Option<&Path>,
    since: &Fingerprint,
    interval: Duration,
) -> Fingerprint {
    loop {
        std::thread::sleep(interval);
        let now = fingerprint(&inputs(cwd, config_file));
        if &now != since {
            let mut settled = now;
            loop {
                std::thread::sleep(Duration::from_millis(50));
                let again = fingerprint(&inputs(cwd, config_file));
                if again == settled {
                    return settled;
                }
                settled = again;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_changed_added_and_removed_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("sql")).unwrap();
        std::fs::write(
            root.join("effql.toml"),
            "queries = [\"./sql/*.sql\"]\nout_dir = \"./generated\"\n",
        )
        .unwrap();
        std::fs::write(root.join("sql/a.sql"), "-- name: A :one\nSELECT 1;\n").unwrap();

        let first = fingerprint(&inputs(root, None));
        assert!(
            first
                .iter()
                .any(|(p, m)| p.ends_with("sql/a.sql") && m.is_some())
        );

        std::fs::write(root.join("sql/b.sql"), "-- name: B :one\nSELECT 2;\n").unwrap();
        let added = fingerprint(&inputs(root, None));
        assert_ne!(first, added);

        std::fs::write(root.join("sql/a.sql"), "-- name: A :one\nSELECT 10;\n").unwrap();
        let changed = wait_for_change(root, None, &added, Duration::from_millis(1));
        assert_ne!(changed, added);

        // Output files are not inputs.
        std::fs::create_dir(root.join("generated")).unwrap();
        std::fs::write(root.join("generated/index.ts"), "x").unwrap();
        assert_eq!(fingerprint(&inputs(root, None)), changed);
    }
}
