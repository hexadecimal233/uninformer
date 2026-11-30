//! Workspace canary: process monitoring must never spawn helper commands.
//!
//! This test walks the native data-collection crates and fails if they reach
//! for the spawning namespace. User-action features such as Run/Open are
//! outside this boundary. The needle is built at runtime so this source does
//! not contain the banned path.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn visit(dir: &Path, needle: &str, failures: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if name == "target" || name == ".git" {
                continue;
            }
            visit(&path, needle, failures);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            if let Ok(source) = fs::read_to_string(&path) {
                if source.contains(needle) {
                    failures.push(path);
                }
            }
        }
    }
}

#[test]
fn no_process_namespace_in_sources() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let needle = concat!("std::", "process");
    let mut failures = Vec::new();
    for module in [
        "uninformer-platform",
        "uninformer-platform-macos",
        "uninformer-platform-linux",
        "uninformer-sampler",
        "uninformer-ui",
    ] {
        visit(
            &root.join("crates").join(module).join("src"),
            needle,
            &mut failures,
        );
    }
    assert!(
        failures.is_empty(),
        "process spawning namespace is banned; found in: {failures:?}"
    );
}
