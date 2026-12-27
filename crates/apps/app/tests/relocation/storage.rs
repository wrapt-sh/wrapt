//! The storage inventory (plan D4): every namespace a service owns is registered by
//! that service when it is built, independent of provisioning; the bundle's own bucket is never
//! in it; the estimate reads sizes through `list_objects`.

use std::path::{Path, PathBuf};

use wrapt_app::relocation::StorageInventory;
use wrapt_app::relocation::storage::{bucket_name, move_bucket, suffix};

use crate::fx::World;

const PREFIX: &str = "hns-test";

fn names() -> Vec<String> {
    let mut all: Vec<String> = suffix::MOVED
        .iter()
        .map(|s| bucket_name(PREFIX, s))
        .collect();
    all.sort();
    all
}

#[tokio::test]
async fn every_service_that_owns_a_bucket_has_registered_it_and_the_move_bucket_is_not_among_them()
{
    // Provisioning is off in this app (`create_buckets` is a development default): the names
    // are there anyway.
    let w = World::new().await;
    let inventory = w.t.app.platform.files.inventory.clone();
    let mut have = inventory.buckets();
    have.sort();
    assert_eq!(have, names());
    inventory.register(&move_bucket(PREFIX));
    assert!(!inventory.buckets().contains(&move_bucket(PREFIX)));
    // Registering twice changes nothing.
    inventory.register(&bucket_name(PREFIX, suffix::FILES));
    assert_eq!(inventory.buckets().len(), names().len());
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The suffix of every `format!("{...}-<suffix>"` that names a bucket in the services' source.
fn suffixes_in(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (at, _) in source.match_indices("format!(\"{") {
        let rest = &source[at + "format!(\"".len()..];
        let Some(close) = rest.find('}') else {
            continue;
        };
        let Some(after) = rest[close + 1..].strip_prefix('-') else {
            continue;
        };
        let end = after.find('"').unwrap_or(0);
        let literal = &after[..end];
        // Only names built from the bucket prefix: the argument list mentions it.
        let statement_end = rest.find(");").unwrap_or(rest.len());
        if !rest[..statement_end].contains("prefix") {
            continue;
        }
        // A name whose suffix is itself a placeholder is a helper that takes it (a test store).
        if !literal.starts_with('{') {
            found.push(literal.to_owned());
        }
    }
    found
}

#[test]
fn a_bucket_name_used_anywhere_in_the_services_is_in_the_inventorys_list() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for dir in ["apps/app/src", "services/files/impl/src"] {
        rust_files(&root.join(dir), &mut files);
    }
    let mut seen = 0;
    for file in files {
        // The inventory's own list is the thing under test.
        if file.ends_with("relocation/storage.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&file).unwrap();
        for found in suffixes_in(&source) {
            seen += 1;
            assert!(
                suffix::MOVED.contains(&found.as_str()),
                "{} names a bucket `-{found}` that is not in the move's inventory list \
                 (`relocation::storage::suffix::MOVED`)",
                file.display()
            );
        }
    }
    // The scan found the names it is supposed to guard (the files crate's two, at least).
    assert!(seen >= 2, "the scan found {seen} bucket names");
}

#[test]
fn the_scan_would_catch_a_new_bucket() {
    assert_eq!(
        suffixes_in("let b = format!(\"{}-brand-new\", cfg.bucket_prefix);"),
        ["brand-new"]
    );
    assert!(suffixes_in("let t = format!(\"{}-x\", unrelated);").is_empty());
}

#[tokio::test]
async fn usage_counts_objects_and_bytes_per_registered_bucket() {
    let w = World::new().await;
    let files = &w.t.app.platform.files;
    let files_bucket = bucket_name(PREFIX, suffix::FILES);
    let media_bucket = bucket_name(PREFIX, suffix::MEDIA);
    files
        .store
        .put_object(&files_bucket, "a/1", "text/plain", b"12345".to_vec())
        .await
        .unwrap();
    files
        .store
        .put_object(&files_bucket, "a/2", "text/plain", b"123".to_vec())
        .await
        .unwrap();
    files
        .store
        .put_object(&media_bucket, "m", "video/mp4", vec![0; 10])
        .await
        .unwrap();
    // The bundle's bucket is not counted even when it holds data.
    files
        .store
        .put_object(
            &move_bucket(PREFIX),
            "bundles/x/0",
            "application/octet-stream",
            vec![0; 99],
        )
        .await
        .unwrap();
    let usage = files.inventory.usage(files.store.as_ref()).await.unwrap();
    let of = |name: &str| usage.iter().find(|b| b.name == name).unwrap();
    assert_eq!((of(&files_bucket).objects, of(&files_bucket).bytes), (2, 8));
    assert_eq!(
        (of(&media_bucket).objects, of(&media_bucket).bytes),
        (1, 10)
    );
    assert!(usage.iter().all(|b| !b.name.ends_with("-move")));
    assert_eq!(
        usage.len(),
        names().len(),
        "a bucket with nothing in it still counts"
    );
    let _ = StorageInventory::default();
}
