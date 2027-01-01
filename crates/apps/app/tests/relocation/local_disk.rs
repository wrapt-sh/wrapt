//! A move between two installations that keep their files on disk: the objects of the buckets
//! arrive, and what the old server keeps beside its buckets does not. The new server makes its own
//! key for signed URLs and its own authority for the terminal. Needs `WRAPT_TEST_PG_BIN`.

use std::path::{Path, PathBuf};

use wrapt_app::relocation::storage::{bucket_name, suffix};
use wrapt_files::ObjectStore as _;
use wrapt_files::testing::LocalStoreFixture;
use wrapt_testkit::{TestDb, manual_clock};

use crate::mv::{Dst, TestSource, Upload, pg_bin, upload};
use crate::support::grant_platform_roles;

const PREFIX: &str = "hns-disk";

fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_below(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn a_move_leaves_the_servers_own_keys_behind() {
    let Some(bin) = pg_bin() else { return };
    let (old, new) = (LocalStoreFixture::new(), LocalStoreFixture::new());
    let authority = old
        .dir
        .path()
        .join(wrapt_app::terminal::DIR)
        .join("tunnel-ca");
    std::fs::create_dir_all(&authority).unwrap();
    for file in ["ca.crt", "ca.key"] {
        std::fs::write(
            authority.join(file),
            "fictional authority of the old server",
        )
        .unwrap();
    }
    old.store
        .put_object(
            &bucket_name(PREFIX, suffix::FILES),
            "k/object.txt",
            "text/plain",
            b"an attachment".to_vec(),
        )
        .await
        .unwrap();

    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let source = TestSource {
        url: test.url_with_password(),
        opts: test.connect_options(),
        timeout: test.db().statement_timeout(),
        clock: manual_clock(),
        store: old.store.clone(),
        prefix: PREFIX.to_owned(),
        settings: vec![("WRAPT__RELOCATION__PG_BIN_DIR".to_owned(), bin.clone())],
    };
    let app = source.make(false, None).await;
    let attempt = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO relocation.attempt (id, state, created_at, updated_at) VALUES ($1, 'draft', now(), now())")
        .bind(attempt)
        .execute(test.admin())
        .await
        .unwrap();
    let bundle = app.export_move_bundle(attempt).await.unwrap();
    let moved: Vec<String> = suffix::MOVED
        .iter()
        .map(|name| bucket_name(PREFIX, name))
        .collect();
    for bucket in &bundle.manifest.buckets {
        assert!(moved.contains(&bucket.name), "{}", bucket.name);
    }

    let dst = Dst::build(&bin, &[], new.store.clone(), PREFIX).await;
    let connected = dst.connect(&app).await;
    let sent = upload(&app, &dst, &connected, &bundle, Upload::default()).await;
    assert!(sent.is_ok(), "{:?}", sent.error_code());
    assert_eq!(dst.settle().await.0, "ready");
    let got = new
        .store
        .read_range(&bucket_name(PREFIX, suffix::FILES), "k/object.txt", 0..100)
        .await
        .unwrap();
    assert_eq!(got, b"an attachment");

    assert!(!new.dir.path().join(wrapt_app::terminal::DIR).exists());
    let key = |fx: &LocalStoreFixture| std::fs::read(fx.dir.path().join(".signing-key")).unwrap();
    assert_ne!(key(&old), key(&new));
    for file in files_below(new.dir.path()) {
        let bytes = std::fs::read(&file).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("authority of the old server"), "{file:?}");
    }
}
