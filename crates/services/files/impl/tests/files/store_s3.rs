//! `S3Store` against this machine's Garage (`WRAPT_TEST_S3_*`; skipped when unset, a failure
//! when `CI` is set). Everything here is fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use sha2::{Digest, Sha256};
use wrapt_core::Timestamp;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_files::testing::GarageStore;
use wrapt_files::{BucketSetup, ObjectStore, StoreError};
use wrapt_files_api::CompletedPart;

const MIB: usize = 1024 * 1024;

fn http() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::new()
}

fn now() -> Timestamp {
    SystemClock.now()
}

async fn put(url: &str, body: Vec<u8>) -> reqwest::Response {
    let res = http().put(url).body(body).send().await.unwrap();
    assert!(res.status().is_success(), "PUT failed: {}", res.status());
    res
}

fn query_param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.into_owned())
}

#[tokio::test]
async fn presigned_put_then_get_round_trips() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("files").await;
    let url = g
        .store
        .presign_put(&bucket, "incoming/a", Duration::from_secs(3600), now())
        .await
        .unwrap();
    put(&url, b"hello files".to_vec()).await;

    let head = g.store.head(&bucket, "incoming/a").await.unwrap().unwrap();
    assert_eq!(head.size, 11);
    assert!(head.etag.starts_with('"'), "{}", head.etag);
    assert!(g.store.head(&bucket, "missing").await.unwrap().is_none());

    let get = g
        .store
        .presign_get(
            &bucket,
            "incoming/a",
            Duration::from_secs(300),
            now(),
            "text/plain",
            "attachment; filename=\"a.txt\"",
        )
        .await
        .unwrap();
    let res = http().get(&get).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"hello files");

    assert_eq!(
        g.store
            .read_range(&bucket, "incoming/a", 0..5)
            .await
            .unwrap(),
        b"hello"
    );
    assert_eq!(
        g.store
            .read_range(&bucket, "incoming/a", 6..1000)
            .await
            .unwrap(),
        b"files"
    );
    let digest: [u8; 32] = Sha256::digest(b"hello files").into();
    assert_eq!(g.store.sha256(&bucket, "incoming/a").await.unwrap(), digest);
    assert_eq!(
        g.store
            .read_range(&bucket, "incoming/a", 3..3)
            .await
            .unwrap(),
        b""
    );
}

#[tokio::test]
async fn reading_an_empty_object_gives_no_bytes() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("files").await;
    let url = g
        .store
        .presign_put(&bucket, "empty", Duration::from_secs(60), now())
        .await
        .unwrap();
    put(&url, Vec::new()).await;
    assert_eq!(
        g.store.head(&bucket, "empty").await.unwrap().unwrap().size,
        0
    );
    assert!(
        g.store
            .read_range(&bucket, "empty", 0..8192)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn presigned_get_has_the_ttl_the_start_and_the_requested_headers() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("files").await;
    let put_url = g
        .store
        .presign_put(&bucket, "doc", Duration::from_secs(60), now())
        .await
        .unwrap();
    put(&put_url, b"%PDF-1.4 fictional".to_vec()).await;

    let start: Timestamp = "2026-10-24T12:00:00Z".parse().unwrap();
    let url = g
        .store
        .presign_get(
            &bucket,
            "doc",
            Duration::from_secs(300),
            start,
            "application/pdf",
            "attachment; filename=\"report.pdf\"",
        )
        .await
        .unwrap();
    assert_eq!(query_param(&url, "X-Amz-Expires").as_deref(), Some("300"));
    assert_eq!(
        query_param(&url, "X-Amz-Date").as_deref(),
        Some("20261024T120000Z")
    );
    assert!(query_param(&url, "X-Amz-Signature").is_some());
    assert!(url.starts_with(&g.env.endpoint), "{url}");

    // The URL works and carries the server-chosen headers. (Garage does not enforce the
    // expiry of a presigned URL whose start lies in the past; S3 does. Not tested here.)
    let live = g
        .store
        .presign_get(
            &bucket,
            "doc",
            Duration::from_secs(300),
            now(),
            "application/pdf",
            "attachment; filename=\"report.pdf\"",
        )
        .await
        .unwrap();
    let res = http().get(&live).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "application/pdf");
    assert_eq!(
        res.headers()["content-disposition"],
        "attachment; filename=\"report.pdf\""
    );
}

#[tokio::test]
async fn presigned_urls_name_the_public_endpoint() {
    let Some(g) = GarageStore::connect_with(Some("http://files.example:3900")).await else {
        return;
    };
    let url = g
        .store
        .presign_put("some-bucket", "k", Duration::from_secs(60), now())
        .await
        .unwrap();
    assert!(
        url.starts_with("http://files.example:3900/some-bucket/k?"),
        "{url}"
    );
    let part = g
        .store
        .presign_part(
            "some-bucket",
            "k",
            "upload-1",
            2,
            Duration::from_secs(60),
            now(),
        )
        .await
        .unwrap();
    assert!(
        part.starts_with("http://files.example:3900/some-bucket/k?"),
        "{part}"
    );
    assert_eq!(query_param(&part, "partNumber").as_deref(), Some("2"));
    assert_eq!(query_param(&part, "uploadId").as_deref(), Some("upload-1"));
    let get = g
        .store
        .presign_get(
            "some-bucket",
            "k",
            Duration::from_secs(300),
            now(),
            "text/plain",
            "inline",
        )
        .await
        .unwrap();
    assert!(
        get.starts_with("http://files.example:3900/some-bucket/k?"),
        "{get}"
    );
}

#[tokio::test]
async fn copy_with_a_matching_etag_copies_and_a_stale_one_is_refused() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("files").await;
    let url = g
        .store
        .presign_put(&bucket, "incoming/x", Duration::from_secs(60), now())
        .await
        .unwrap();
    put(&url, b"first".to_vec()).await;
    let etag = g
        .store
        .head(&bucket, "incoming/x")
        .await
        .unwrap()
        .unwrap()
        .etag;

    g.store
        .copy(&bucket, "incoming/x", "final/x", &etag)
        .await
        .unwrap();
    assert_eq!(
        g.store
            .read_range(&bucket, "final/x", 0..100)
            .await
            .unwrap(),
        b"first"
    );

    // the client rewrites the staging object: the old ETag is stale
    put(&url, b"second!".to_vec()).await;
    let err = g
        .store
        .copy(&bucket, "incoming/x", "final/y", &etag)
        .await
        .unwrap_err();
    assert_eq!(err, StoreError::PreconditionFailed);
    assert!(g.store.head(&bucket, "final/y").await.unwrap().is_none());

    let err = g
        .store
        .copy(&bucket, "incoming/none", "final/z", &etag)
        .await
        .unwrap_err();
    assert_eq!(err, StoreError::NotFound);
}

#[tokio::test]
async fn multipart_upload_lists_parts_completes_and_aborts() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("files").await;
    let key = "owner/file/multipart";
    let id = g.store.create_multipart(&bucket, key).await.unwrap();
    assert!(
        g.store
            .list_parts(&bucket, key, &id)
            .await
            .unwrap()
            .is_empty()
    );

    let first = vec![1u8; 5 * MIB];
    let second = vec![2u8; 1234];
    for (n, body) in [(1, first.clone()), (2, second.clone())] {
        let url = g
            .store
            .presign_part(&bucket, key, &id, n, Duration::from_secs(3600), now())
            .await
            .unwrap();
        put(&url, body).await;
    }
    let parts = g.store.list_parts(&bucket, key, &id).await.unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!((parts[0].n, parts[0].size), (1, (5 * MIB) as u64));
    assert_eq!((parts[1].n, parts[1].size), (2, 1234));
    assert!(parts.iter().all(|p| !p.etag.is_empty()));

    let completed: Vec<CompletedPart> = parts
        .iter()
        .map(|p| CompletedPart {
            n: p.n,
            etag: p.etag.clone(),
        })
        .collect();
    g.store
        .complete_multipart(&bucket, key, &id, &completed)
        .await
        .unwrap();
    let head = g.store.head(&bucket, key).await.unwrap().unwrap();
    assert_eq!(head.size, (5 * MIB + 1234) as u64);
    let mut all = first;
    all.extend(second);
    let digest: [u8; 32] = Sha256::digest(&all).into();
    assert_eq!(g.store.sha256(&bucket, key).await.unwrap(), digest);

    // the upload id is dead after completion
    assert_eq!(
        g.store.list_parts(&bucket, key, &id).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
    assert_eq!(
        g.store
            .complete_multipart(&bucket, key, &id, &completed)
            .await
            .unwrap_err(),
        StoreError::NoSuchUpload
    );
}

#[tokio::test]
async fn abort_multipart_makes_the_upload_unknown_and_is_idempotent() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("files").await;
    let key = "owner/file/multipart";
    let id = g.store.create_multipart(&bucket, key).await.unwrap();
    let url = g
        .store
        .presign_part(&bucket, key, &id, 1, Duration::from_secs(3600), now())
        .await
        .unwrap();
    put(&url, vec![7u8; 5 * MIB]).await;
    g.store.abort_multipart(&bucket, key, &id).await.unwrap();
    assert_eq!(
        g.store.list_parts(&bucket, key, &id).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
    // aborting again, and aborting an id the store never knew, are fine
    g.store.abort_multipart(&bucket, key, &id).await.unwrap();
    g.store
        .abort_multipart(&bucket, key, "never-existed")
        .await
        .unwrap();
}

#[tokio::test]
async fn delete_all_versions_deletes_and_is_idempotent() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("files").await;
    let url = g
        .store
        .presign_put(&bucket, "gone/1", Duration::from_secs(60), now())
        .await
        .unwrap();
    put(&url, b"bytes".to_vec()).await;
    assert_eq!(
        g.store
            .delete_all_versions(&bucket, "gone/1")
            .await
            .unwrap(),
        1
    );
    assert!(g.store.head(&bucket, "gone/1").await.unwrap().is_none());
    assert_eq!(
        g.store
            .delete_all_versions(&bucket, "gone/1")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        g.store
            .delete_all_versions(&bucket, "never/was")
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn list_keys_returns_every_key_under_the_prefix_and_none_outside() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("files").await;
    let keys = [
        "tasks/task/o1/a/f1/1",
        "tasks/task/o1/a/f2/1",
        "tasks/task/o1/b/f3/m",
        "tasks/task/o10/a/f4/1",
        "incoming/f1",
    ];
    for key in keys {
        let url = g
            .store
            .presign_put(&bucket, key, Duration::from_secs(60), now())
            .await
            .unwrap();
        put(&url, b"x".to_vec()).await;
    }
    let found = g.store.list_keys(&bucket, "tasks/task/o1/").await.unwrap();
    assert_eq!(
        found,
        vec![
            "tasks/task/o1/a/f1/1",
            "tasks/task/o1/a/f2/1",
            "tasks/task/o1/b/f3/m"
        ]
    );
    assert!(
        g.store
            .list_keys(&bucket, "nothing/")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        g.store.list_keys(&bucket, "").await.unwrap().len(),
        keys.len()
    );
}

fn s3_client(g: &GarageStore) -> aws_sdk_s3::Client {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .endpoint_url(&g.env.endpoint)
        .region(Region::new(g.env.region.clone()))
        .credentials_provider(Credentials::new(
            &g.env.access_key,
            &g.env.secret_key,
            None,
            None,
            "test",
        ))
        .force_path_style(true)
        .http_client(
            aws_smithy_http_client::Builder::new()
                .tls_provider(aws_smithy_http_client::tls::Provider::Rustls(
                    aws_smithy_http_client::tls::rustls_provider::CryptoMode::Ring,
                ))
                .build_https(),
        )
        .build();
    aws_sdk_s3::Client::from_conf(config)
}

#[tokio::test]
async fn ensure_bucket_is_idempotent_and_sets_cors_and_lifecycle() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = format!("{}-setup", g.prefix);
    let setup = BucketSetup {
        cors_origin: "http://app.example".to_owned(),
        abort_incomplete_after_days: 7,
        staging_expire_after_days: 1,
    };
    g.store.ensure_bucket(&bucket, &setup).await.unwrap();
    g.store.ensure_bucket(&bucket, &setup).await.unwrap();

    // CORS: a preflight from the app origin for PUT is allowed, from another origin it is not
    let url = g
        .store
        .presign_put(&bucket, "incoming/cors", Duration::from_secs(60), now())
        .await
        .unwrap();
    let preflight = http()
        .request(reqwest::Method::OPTIONS, &url)
        .header("Origin", "http://app.example")
        .header("Access-Control-Request-Method", "PUT")
        .header("Access-Control-Request-Headers", "content-type")
        .send()
        .await
        .unwrap();
    assert!(preflight.status().is_success(), "{}", preflight.status());
    // (Garage answers `*` where S3 echoes the origin; both allow the app origin.)
    let allow_origin = preflight.headers()["access-control-allow-origin"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        allow_origin == "http://app.example" || allow_origin == "*",
        "{allow_origin}"
    );
    let methods = preflight.headers()["access-control-allow-methods"]
        .to_str()
        .unwrap();
    assert!(
        methods.contains("PUT") || methods.contains('*'),
        "{methods}"
    );
    // the stored rule names the app origin, the three methods and exposes the ETag
    let cors = s3_client(&g)
        .get_bucket_cors()
        .bucket(&bucket)
        .send()
        .await
        .unwrap();
    let rule = &cors.cors_rules()[0];
    assert_eq!(rule.allowed_origins(), ["http://app.example"]);
    let mut methods = rule.allowed_methods().to_vec();
    methods.sort();
    assert_eq!(methods, ["GET", "HEAD", "PUT"]);
    assert!(
        rule.expose_headers()
            .iter()
            .any(|h| h.eq_ignore_ascii_case("etag"))
    );

    // lifecycle: read back with GetBucketLifecycleConfiguration
    let lifecycle = s3_client(&g)
        .get_bucket_lifecycle_configuration()
        .bucket(&bucket)
        .send()
        .await
        .unwrap();
    let rules = lifecycle.rules();
    assert_eq!(rules.len(), 2, "{rules:?}");
    let abort = rules
        .iter()
        .find_map(|r| r.abort_incomplete_multipart_upload())
        .expect("abort-incomplete rule");
    assert_eq!(abort.days_after_initiation(), Some(7));
    let staging = rules
        .iter()
        .find(|r| r.expiration().is_some())
        .expect("staging rule");
    assert_eq!(staging.expiration().unwrap().days(), Some(1));
    let prefix = staging.filter().and_then(|f| f.prefix());
    assert_eq!(prefix, Some("incoming/"));
}

#[tokio::test]
async fn expiring_bucket_and_direct_put_round_trip_without_cors() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = format!("{}-logs", g.prefix);
    for _ in 0..2 {
        g.store.ensure_expiring_bucket(&bucket, 30).await.unwrap();
    }
    g.store
        .put_object(
            &bucket,
            "calls/one.json",
            "application/json",
            b"{}".to_vec(),
        )
        .await
        .unwrap();
    let client = s3_client(&g);
    let object = client
        .get_object()
        .bucket(&bucket)
        .key("calls/one.json")
        .send()
        .await
        .unwrap();
    assert_eq!(object.content_type(), Some("application/json"));
    assert_eq!(
        object.body.collect().await.unwrap().into_bytes().as_ref(),
        b"{}"
    );
    let lifecycle = client
        .get_bucket_lifecycle_configuration()
        .bucket(&bucket)
        .send()
        .await
        .unwrap();
    let rules = lifecycle.rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].expiration().unwrap().days(), Some(30));
    assert_eq!(rules[0].filter().unwrap().prefix(), Some(""));
    let cors = client
        .get_bucket_cors()
        .bucket(&bucket)
        .send()
        .await
        .unwrap_err();
    use aws_sdk_s3::error::ProvideErrorMetadata;
    assert_eq!(cors.code(), Some("NoSuchCORSConfiguration"));
}

#[tokio::test]
async fn put_with_cache_control_stores_the_header() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("flags").await;
    let cc = "public, max-age=30, stale-while-revalidate=300, stale-if-error=86400";
    g.store
        .put_object_with_cache_control(
            &bucket,
            "flags/v1/sdk-0123456789abcdef.json",
            "application/json",
            cc,
            b"{}".to_vec(),
        )
        .await
        .unwrap();
    // Read it back through the SDK client: the stored object carries the header.
    let get = g
        .store
        .presign_get(
            &bucket,
            "flags/v1/sdk-0123456789abcdef.json",
            Duration::from_secs(300),
            now(),
            "application/json",
            "inline",
        )
        .await
        .unwrap();
    let res = http().get(&get).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some(cc)
    );
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"{}");
}

#[tokio::test]
async fn upload_part_from_memory_completes_a_multipart_upload() {
    let Some(g) = GarageStore::connect().await else {
        return;
    };
    let bucket = g.bucket("media").await;
    let key = "owner/raw/v1/attempt/source.mp4";
    let id = g.store.create_multipart(&bucket, key).await.unwrap();
    let a = vec![1u8; 5 * MIB];
    let b = vec![2u8; 1000];
    let e1 = g
        .store
        .upload_part(&bucket, key, &id, 1, a.clone().into())
        .await
        .unwrap();
    let e2 = g
        .store
        .upload_part(&bucket, key, &id, 2, b.clone().into())
        .await
        .unwrap();
    assert!(e1.starts_with('"') && e2.starts_with('"'), "{e1} {e2}");
    g.store
        .complete_multipart(
            &bucket,
            key,
            &id,
            &[
                CompletedPart { n: 1, etag: e1 },
                CompletedPart { n: 2, etag: e2 },
            ],
        )
        .await
        .unwrap();
    let head = g.store.head(&bucket, key).await.unwrap().unwrap();
    assert_eq!(head.size, (a.len() + b.len()) as u64);
    let gone = g
        .store
        .upload_part(&bucket, key, &id, 3, vec![0u8; 10].into())
        .await;
    assert_eq!(gone, Err(StoreError::NoSuchUpload));
}
