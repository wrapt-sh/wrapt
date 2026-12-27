//! The listener pool (plan db-capacity-reads, T6, audit P20): a `PgListener` never holds a
//! request-pool connection, and no production `LISTEN` site connects from the request pool.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::postgres::PgListener;
use wrapt_config::Secret;
use wrapt_db::{Db, DbConfig, ProcessKind};
use wrapt_testkit::TestDb;

#[tokio::test]
async fn a_listener_leaves_the_request_pool_free() {
    let test = TestDb::empty().await.unwrap();
    let mut cfg = DbConfig::new(Secret::new("unused"));
    cfg.max_connections = Some(1);
    cfg.acquire_timeout_ms = 300;
    cfg.listener_max_connections = 5;
    let db = Db::connect_with(test.connect_options(), &cfg, ProcessKind::Server)
        .await
        .unwrap();
    let mut listener = PgListener::connect_with(db.listener_pool()).await.unwrap();
    listener.listen("t6_probe").await.unwrap();
    // The one request-pool connection is still free.
    let conn = tokio::time::timeout(Duration::from_secs(2), db.pool().acquire())
        .await
        .expect("the request pool must not wait")
        .expect("the request pool must have its connection");
    drop(conn);
    assert_eq!(db.listener_pool().size(), 1);
    assert_eq!(db.pool().size(), 1);
}

#[tokio::test]
async fn from_pool_uses_the_main_pool_as_the_listener_pool() {
    let test = TestDb::empty().await.unwrap();
    let db = Db::from_pool(test.admin().clone(), Duration::from_secs(1));
    let mut listener = PgListener::connect_with(db.listener_pool()).await.unwrap();
    listener.listen("t6_probe").await.unwrap();
    assert_eq!(db.listener_pool().size(), db.pool().size());
}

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

/// The calls in `src/` files that open a listener (or hand a pool to a listen loop) from the
/// request pool: the argument of `PgListener::connect_with(` or `listen::run(` mentions
/// `.pool()`.
fn violations(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    rust_files(root, &mut files);
    let mut found = Vec::new();
    for file in files {
        if !file.components().any(|c| c.as_os_str() == "src") {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        let code: String = text
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<String>()
            .split_whitespace()
            .collect();
        for needle in ["PgListener::connect_with(", "listen::run("] {
            let mut rest = code.as_str();
            while let Some(at) = rest.find(needle) {
                rest = &rest[at + needle.len()..];
                let arg = rest.split(',').next().unwrap_or("");
                let arg = arg.split(')').take(3).collect::<Vec<_>>().join(")");
                if arg.contains(".pool()") {
                    found.push(file.display().to_string());
                }
            }
        }
    }
    found
}

#[test]
fn the_scan_flags_a_listener_on_the_request_pool() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("m/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("a.rs"),
        "fn f() { PgListener::connect_with(db.pool()).await; }\n",
    )
    .unwrap();
    fs::write(
        src.join("b.rs"),
        "fn f() { PgListener::connect_with(db.listener_pool()).await; }\n",
    )
    .unwrap();
    assert_eq!(violations(dir.path()).len(), 1);
}

#[test]
fn no_listen_site_connects_from_the_request_pool() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let found = violations(&crates);
    assert!(found.is_empty(), "LISTEN on the request pool: {found:#?}");
}
