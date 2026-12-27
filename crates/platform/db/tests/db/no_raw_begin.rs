//! Source lint (plan db-timeouts-locks, P5): outside `crates/platform/db`, no `pool.begin()`
//! style raw transactions; they go through `wrapt_db::begin_bounded` or `Tx`, so they carry a
//! statement timeout (ADR-0003).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

const FORBIDDEN: [&str; 3] = [".pool().begin()", "ddl.begin()", "pool.begin()"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// each file with a forbidden call under a `src/` directory of `root`, skipping `skip`.
fn violations(root: &Path, skip: &Path) -> Vec<String> {
    let mut files = Vec::new();
    rust_files(root, &mut files);
    let mut found = Vec::new();
    for file in files {
        let in_src = file.components().any(|c| c.as_os_str() == "src");
        if !in_src || file.starts_with(skip) {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        // Comments out, then all whitespace out, so a call split over lines is still seen.
        let code: String = text
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<String>()
            .split_whitespace()
            .collect();
        if FORBIDDEN.iter().any(|f| code.contains(f)) {
            found.push(file.display().to_string());
        }
    }
    found
}

#[test]
fn the_lint_flags_a_forbidden_call() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("m/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("a.rs"),
        "fn f() {\n    let tx = db.pool().begin().await;\n}\n",
    )
    .unwrap();
    fs::write(
        src.join("b.rs"),
        "fn g() {\n    let tx = ddl.begin().await;\n}\n",
    )
    .unwrap();
    fs::write(src.join("c.rs"), "// ddl.begin() in a comment\nfn h() {}\n").unwrap();
    let found = violations(dir.path(), &dir.path().join("skip"));
    assert_eq!(found.len(), 2, "{found:?}");
}

#[test]
fn no_crate_outside_wrapt_db_begins_a_raw_transaction() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let skip = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../platform/db");
    let skip = skip.canonicalize().unwrap();
    let crates = crates.canonicalize().unwrap();
    // `starts_with` needs the same prefix form: walk the canonical root.
    let found = violations(&crates, &skip);
    assert!(
        found.is_empty(),
        "raw begin() without a statement timeout: {found:#?}"
    );
}
