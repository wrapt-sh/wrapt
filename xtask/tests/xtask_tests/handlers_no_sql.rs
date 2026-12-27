//! ADR-0004 ("No authorization or SQL in handlers") and ADR-0009: a module's HTTP files under
//! `crates/modules/*/impl/src/http*` run no SQL. Queries live in the repository or service layer
//! behind `&Ctx` methods, where the visibility predicate is applied once.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

const SQL_MARKERS: [&str; 6] = [
    "QueryBuilder",
    "query!",
    "sqlx::query",
    "query_as",
    "query_scalar",
    "sqlx::raw_sql",
];

fn rust_files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for entry in fs::read_dir(path).expect("read dir") {
            rust_files(&entry.expect("entry").path(), out);
        }
    } else if path.extension().is_some_and(|e| e == "rs") {
        out.push(path.to_path_buf());
    }
}

/// `http.rs`, `http_*.rs` and everything under `http/` of each module implementation.
fn http_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for module in fs::read_dir(root.join("crates/modules")).expect("modules dir") {
        let src = module.expect("module").path().join("impl/src");
        let Ok(entries) = fs::read_dir(&src) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "http" || name.starts_with("http.") || name.starts_with("http_") {
                rust_files(&path, &mut files);
            }
        }
    }
    files.sort();
    files
}

#[test]
fn module_http_files_run_no_sql() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let files = http_files(&root);
    assert!(!files.is_empty(), "no module HTTP files found");
    let mut offenders = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).expect("read file");
        for (n, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            if let Some(marker) = SQL_MARKERS.iter().find(|m| line.contains(**m)) {
                let rel = file.strip_prefix(&root).unwrap_or(&file);
                offenders.push(format!("{}:{}: {marker}", rel.display(), n + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "SQL in an HTTP handler file (move it behind a repo or service method):\n{}",
        offenders.join("\n")
    );
}
