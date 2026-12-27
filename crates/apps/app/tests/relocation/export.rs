//! The export of a frozen source (OV4f Group D2, plan D4): every entry in order, the manifest from
//! the instance, no clear text in the parts, and the parts deleted when the export fails.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_app::relocation::export::AppExportEnv;
use wrapt_relocation::bundle::{BundleError, BundleReader, EntryKind, PartSource};
use wrapt_relocation::crypto::Key32;
use wrapt_relocation::export::{ByteSource, ExportEnv};
use wrapt_relocation_api::BucketEntry;

use crate::mv::{PFX, pg_bin, seat_key, seat_row, source, task};

struct StoreParts {
    store: Arc<dyn wrapt_files::ObjectStore>,
    id: String,
}

#[async_trait]
impl PartSource for StoreParts {
    async fn get(&mut self, index: u64) -> Result<Option<Vec<u8>>, BundleError> {
        let key = format!("bundles/{}/{index}", self.id);
        let bucket = format!("{PFX}-move");
        match self.store.head(&bucket, &key).await.unwrap() {
            None => Ok(None),
            Some(_) => Ok(Some(
                self.store
                    .read_range(&bucket, &key, 0..u64::MAX)
                    .await
                    .unwrap(),
            )),
        }
    }
}

#[tokio::test]
async fn the_bundle_holds_every_entry_in_order_and_nothing_in_clear() {
    let Some(bin) = pg_bin() else { return };
    let key = seat_key(6);
    let (w, attempt) = source(&bin, &[("WRAPT__THREADS__SEAT_KEY", &key)]).await;
    let plugins = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(plugins.path().join("by-hash/aa")).unwrap();
    std::fs::write(
        plugins.path().join("by-hash/aa/plugin.bin"),
        b"plugin bytes",
    )
    .unwrap();
    let cx = crate::mv::cx(&w.t);
    w.t.app
        .platform
        .settings
        .update(
            &cx,
            "plugins.store_dir",
            wrapt_settings::SettingPatch::Merge(serde_json::json!(
                plugins.path().to_str().unwrap()
            )),
            None,
        )
        .await
        .unwrap();
    task(&w, "Plan the move").await;
    seat_row(&w, 6).await;
    let store = w.t.app.platform.files.store.clone();
    store
        .put_object(
            &format!("{PFX}-files"),
            "a/report.txt",
            "text/plain",
            b"quarterly numbers".to_vec(),
        )
        .await
        .unwrap();
    store
        .put_object(
            &format!("{PFX}-media"),
            "m/clip.bin",
            "video/mp4",
            vec![7; 1000],
        )
        .await
        .unwrap();
    w.freeze(attempt).await;

    let bundle = w.t.app.export_move_bundle(attempt).await.unwrap();

    // Parts exist in the source's own move bucket, in order.
    let bucket = format!("{PFX}-move");
    let keys = store
        .list_keys(&bucket, &format!("bundles/{}/", bundle.bundle_id))
        .await
        .unwrap();
    assert_eq!(u32::try_from(keys.len()).unwrap(), bundle.part_count);
    assert!(
        bundle.part_count > 1,
        "small parts make a multi-part bundle"
    );
    // No part holds the key, the title or the file text in clear.
    for key_name in &keys {
        let part = store
            .read_range(&bucket, key_name, 0..u64::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&part);
        assert!(!text.contains("quarterly numbers") && !text.contains(&seat_key(6)));
    }
    // Read it back.
    let mut reader = BundleReader::new(
        StoreParts {
            store: store.clone(),
            id: bundle.bundle_id.clone(),
        },
        Key32::from_slice(bundle.dk.expose()).unwrap(),
        &bundle.bundle_id,
    );
    let mut order = Vec::new();
    let mut manifest = serde_json::Value::Null;
    let mut keys_entry = serde_json::Value::Null;
    let mut objects = Vec::new();
    let mut db_bytes = 0usize;
    while let Some(header) = reader.next_entry().await.unwrap() {
        order.push(header.kind);
        let mut body = Vec::new();
        while let Some(chunk) = reader.read_chunk(1 << 16).await.unwrap() {
            body.extend_from_slice(&chunk);
        }
        match header.kind {
            EntryKind::Manifest => manifest = serde_json::from_slice(&body).unwrap(),
            EntryKind::Keys => keys_entry = serde_json::from_slice(&body).unwrap(),
            EntryKind::Db => db_bytes = body.len(),
            EntryKind::Object => objects.push((header.meta.unwrap(), body)),
            _ => {}
        }
    }
    let kinds: Vec<EntryKind> = order.clone();
    assert_eq!(kinds[0], EntryKind::Manifest);
    assert_eq!(kinds[1], EntryKind::Keys);
    assert_eq!(kinds[2], EntryKind::Db);
    assert!(
        kinds[3..]
            .iter()
            .filter(|k| **k == EntryKind::Object)
            .count()
            == 2
    );
    assert!(kinds.contains(&EntryKind::PluginFile));
    assert!(db_bytes > 10_000, "the dump is in the bundle");
    // The manifest: versions, no relocation schema, namespaces with counts, keys by check value.
    assert_eq!(manifest["format"], "wrapt-move-bundle.v1");
    assert!(manifest["migrations"].get("relocation").is_none());
    assert!(manifest["migrations"].get("tasks").is_some());
    let buckets = manifest["buckets"].as_array().unwrap();
    assert!(
        !buckets
            .iter()
            .any(|b| b["name"].as_str().unwrap().ends_with("-move"))
    );
    let files = buckets
        .iter()
        .find(|b| b["name"] == format!("{PFX}-files"))
        .unwrap();
    assert_eq!(
        (files["objects"].as_u64(), files["bytes"].as_u64()),
        (Some(1), Some(17))
    );
    let seat = manifest["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["name"] == "threads_seat_key")
        .unwrap();
    assert_eq!(seat["configured"], true);
    assert_eq!(seat["check"].as_str().unwrap().len(), 32);
    assert!(
        manifest["stores"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "threads.pool_credential" && s["has_rows"] == true)
    );
    assert!(
        !manifest.to_string().contains(&key),
        "the manifest carries no key value"
    );
    // The keys entry carries the configured values, and only that entry does.
    assert_eq!(keys_entry["threads_seat_key"], key);
    // The objects, byte for byte.
    let report = objects
        .iter()
        .find(|(m, _)| m["key"] == "a/report.txt")
        .unwrap();
    assert_eq!(report.1, b"quarterly numbers");
    assert_eq!(
        bundle.manifest_hash,
        wrapt_relocation::crypto::sha256(&serde_json::to_vec(&bundle.manifest).unwrap())
    );
}

/// An environment that fails reading the n-th object.
struct Failing(AppExportEnv);

#[async_trait]
impl ExportEnv for Failing {
    async fn buckets(&self) -> Result<Vec<BucketEntry>, String> {
        self.0.buckets().await
    }
    async fn objects(&self, bucket: &str) -> Result<Vec<String>, String> {
        self.0.objects(bucket).await
    }
    async fn open_object(
        &self,
        _bucket: &str,
        _key: &str,
    ) -> Result<Option<(String, Box<dyn ByteSource>)>, String> {
        Err("the store is unavailable".to_owned())
    }
    async fn plugin_files(&self) -> Result<Vec<String>, String> {
        self.0.plugin_files().await
    }
    async fn open_plugin_file(&self, path: &str) -> Result<Box<dyn ByteSource>, String> {
        self.0.open_plugin_file(path).await
    }
}

#[tokio::test]
async fn a_failed_export_deletes_the_parts_it_wrote() {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let store = w.t.app.platform.files.store.clone();
    store
        .put_object(
            &format!("{PFX}-files"),
            "a/report.txt",
            "text/plain",
            b"x".to_vec(),
        )
        .await
        .unwrap();
    w.freeze(attempt).await;
    let err =
        w.t.app
            .export_move_bundle_with(attempt, &|_| {}, &|env| Box::new(Failing(env)))
            .await
            .unwrap_err();
    assert_eq!(err.reason(), "export_failed");
    let left = store
        .list_keys(&format!("{PFX}-move"), "bundles/")
        .await
        .unwrap();
    assert!(left.is_empty(), "{left:?}");
}
