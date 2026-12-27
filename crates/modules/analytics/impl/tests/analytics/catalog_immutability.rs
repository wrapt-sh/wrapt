//! Stored metric versions are immutable by construction (plan DT4 D4): the guide and
//! `sql_lint` forbid triggers, so the crate's code never updates or deletes a row of
//! `analytics.metric_version`. This scans every Rust source of the crate for such a statement.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The statements in `text` that change `metric_version`: `UPDATE [ONLY] [schema.]metric_version`,
/// `DELETE FROM [ONLY] [schema.]metric_version` and `TRUNCATE [TABLE] [schema.]metric_version`.
/// Whitespace and case do not matter.
fn offences(text: &str) -> Vec<String> {
    let upper = text.to_uppercase();
    let words: Vec<&str> = upper
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        .filter(|w| !w.is_empty())
        .collect();
    let names_table = |word: &str| word.rsplit('.').next() == Some("METRIC_VERSION");
    let mut found = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let rest = &words[i + 1..];
        let target = |skip: &[&str]| {
            rest.iter()
                .find(|w| !skip.contains(w))
                .is_some_and(|w| names_table(w))
        };
        let hit = match *word {
            "UPDATE" => target(&["ONLY"]),
            "DELETE" => {
                rest.first() == Some(&"FROM") && {
                    let after = &rest[1..];
                    after
                        .iter()
                        .find(|w| **w != "ONLY")
                        .is_some_and(|w| names_table(w))
                }
            }
            "TRUNCATE" => target(&["TABLE", "ONLY"]),
            _ => false,
        };
        if hit {
            found.push(format!("{word} ... metric_version"));
        }
    }
    found
}

#[test]
fn the_scanner_sees_the_statements_it_forbids() {
    for sql in [
        "UPDATE analytics.metric_version SET spec = $1",
        "update   metric_version set spec = $1",
        "DELETE FROM analytics.metric_version WHERE version = 1",
        "delete\n from only analytics.metric_version",
        "TRUNCATE TABLE analytics.metric_version",
    ] {
        assert!(!offences(sql).is_empty(), "{sql}");
    }
    for sql in [
        "INSERT INTO analytics.metric_version (metric_id) VALUES ($1)",
        "SELECT version FROM analytics.metric_version WHERE metric_id = $1",
        "UPDATE analytics.metric SET name = $1",
        "DELETE FROM analytics.metric_certification WHERE version = 1",
    ] {
        assert!(offences(sql).is_empty(), "{sql}");
    }
}

#[test]
fn no_source_updates_or_deletes_metric_versions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    assert!(files.len() > 10, "the scan found {} files", files.len());
    let mut bad = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for offence in offences(&text) {
            bad.push(format!("{}: {offence}", file.display()));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    // The store does insert and select them, so the scan is looking at the right table.
    let store = std::fs::read_to_string(root.join("catalog/store.rs")).unwrap();
    assert!(store.contains("INSERT INTO analytics.metric_version"));
}
