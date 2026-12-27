//! A move over an S3 store whose buckets were provisioned by the operator (`create_buckets =
//! false`, the CI Garage; OV4f plan D4, review M4): every namespace of the inventory is exported,
//! the target's freshness check lists them, and a discard cleans them. Needs `WRAPT_TEST_S3_*` and
//! `WRAPT_TEST_PG_BIN` (skips locally, fails under CI when they are missing).

use std::sync::Arc;

use wrapt_app::relocation::storage::{bucket_name, suffix};
use wrapt_files::testing::GarageStore;
use wrapt_relocation_api::protocol::{DiscardRequestV1, DiscardThen};
use wrapt_testkit::{TestDb, manual_clock};

use crate::mv::{Dst, TestSource, Upload, pg_bin, upload};
use crate::support::grant_platform_roles;

#[tokio::test]
async fn with_pre_provisioned_s3_buckets_every_namespace_is_exported_checked_for_freshness_and_cleaned()
 {
    let Some(bin) = pg_bin() else { return };
    let Some(garage) = GarageStore::connect().await else {
        return;
    };
    for name in suffix::MOVED {
        garage.bucket(name).await;
    }
    let store: Arc<dyn wrapt_files::ObjectStore> = garage.store.clone();

    // The source: its own database, the operator's buckets, one object in each namespace.
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let source = TestSource {
        url: test.url_with_password(),
        opts: test.connect_options(),
        timeout: test.db().statement_timeout(),
        clock: manual_clock(),
        store: store.clone(),
        prefix: garage.prefix.clone(),
        settings: vec![
            ("WRAPT__RELOCATION__PG_BIN_DIR".to_owned(), bin.clone()),
            (
                "WRAPT__RELOCATION__PART_BYTES".to_owned(),
                "262144".to_owned(),
            ),
        ],
    };
    let app = source.make(false, None).await;
    let attempt = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO relocation.attempt (id, state, created_at, updated_at) VALUES ($1, 'draft', now(), now())")
        .bind(attempt)
        .execute(test.admin())
        .await
        .unwrap();
    for name in suffix::MOVED {
        store
            .put_object(
                &bucket_name(&garage.prefix, name),
                "k/object.bin",
                "application/octet-stream",
                name.as_bytes().to_vec(),
            )
            .await
            .unwrap();
    }
    let bundle = app.export_move_bundle(attempt).await.unwrap();
    assert_eq!(bundle.manifest.buckets.len(), suffix::MOVED.len());
    assert!(bundle.manifest.buckets.iter().all(|b| b.objects == 1));

    // The operator gives the target empty buckets (the source's objects are gone with its store).
    for name in suffix::MOVED {
        store
            .delete_all_versions(&bucket_name(&garage.prefix, name), "k/object.bin")
            .await
            .unwrap();
    }
    let dst = Dst::build(&bin, &[], store.clone(), &garage.prefix).await;
    // Freshness lists every namespace: an object in any of them refuses the claim.
    let media = bucket_name(&garage.prefix, suffix::MEDIA);
    store
        .put_object(&media, "leftover", "application/octet-stream", vec![1])
        .await
        .unwrap();
    let params = wrapt_relocation::client::HelloParams {
        source_origin: "https://old.example".to_owned(),
        source_release: "1.0.0".to_owned(),
        migrations_max: wrapt_app::relocation::target::embedded_max(&app.plan),
        bucket_prefix: garage.prefix.clone(),
    };
    let refused = wrapt_relocation::client::connect(&dst.wire, &dst.code, &params)
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, wrapt_relocation::client::ClientError::Refused { error, .. } if error == "target_not_fresh"),
        "{refused}"
    );
    store.delete_all_versions(&media, "leftover").await.unwrap();

    let connected = dst.connect(&app).await;
    assert!(
        upload(&app, &dst, &connected, &bundle, Upload::default())
            .await
            .is_ok()
    );
    assert_eq!(dst.settle().await.0, "ready");
    for name in suffix::MOVED {
        let got = store
            .read_range(&bucket_name(&garage.prefix, name), "k/object.bin", 0..100)
            .await
            .unwrap();
        assert_eq!(got, name.as_bytes(), "{name}");
    }

    // A discard cleans every namespace.
    let c = dst.client(&connected);
    let done = c
        .write(
            "POST",
            &wrapt_relocation::wire::receive_path(&connected.receive_id.to_string(), ":discard"),
            bytes::Bytes::from(
                serde_json::to_vec(&DiscardRequestV1 {
                    then: DiscardThen::Retry,
                })
                .unwrap(),
            ),
            &[],
        )
        .await
        .unwrap();
    assert!(done.is_ok());
    for name in suffix::MOVED {
        let left = store
            .list_keys(&bucket_name(&garage.prefix, name), "")
            .await
            .unwrap();
        assert!(left.is_empty(), "{name}: {left:?}");
    }
}
