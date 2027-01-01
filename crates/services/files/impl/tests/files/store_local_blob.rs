//! The blob server over a real ephemeral listener (OS3c plan T5): signed URLs, headers, ranges,
//! uploads, CORS, traversal, no cookies, and the media grant route on the blob origin.
//! Everything here is fictional. The media tests need `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use support::media::packaged;
use support::service::World;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use wrapt_core::Timestamp;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_files::media::fake::FakeToolchain;
use wrapt_files::testing::{LOCAL_APP_ORIGIN, LOCAL_BLOB_ORIGIN, LocalStoreFixture};
use wrapt_files::{FilesBackend, LocalConfig, ObjectStore, blob_router};
use wrapt_files_api::CompletedPart;

const TTL: Duration = Duration::from_secs(300);

fn now() -> Timestamp {
    SystemClock.now()
}

fn client() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// Serves `router` on an ephemeral port; returns its base URL.
async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn rebase(url: &str, base: &str) -> String {
    format!("{base}{}", url.strip_prefix(LOCAL_BLOB_ORIGIN).unwrap())
}

struct Blob {
    fx: LocalStoreFixture,
    base: String,
    http: reqwest::Client,
}

impl Blob {
    async fn new() -> Self {
        let fx = LocalStoreFixture::new();
        let router = blob_router(fx.store.clone(), Arc::new(SystemClock), None);
        let base = serve(router).await;
        Self {
            fx,
            base,
            http: client(),
        }
    }

    fn store(&self) -> &dyn ObjectStore {
        self.fx.store.as_ref()
    }

    fn b(&self) -> &str {
        &self.fx.bucket
    }

    async fn get_url(&self, key: &str, ct: &str, cd: &str) -> String {
        let url = self
            .store()
            .presign_get(self.b(), key, TTL, now(), ct, cd)
            .await
            .unwrap();
        rebase(&url, &self.base)
    }

    async fn put_object(&self, key: &str, bytes: &[u8]) {
        self.store()
            .put_object(self.b(), key, "text/plain", bytes.to_vec())
            .await
            .unwrap();
    }
}

/// One raw HTTP/1.1 request (the client library would normalise `..` and `%2e`).
async fn raw(base: &str, method: &str, target: &str, extra: &[&str]) -> (u16, String, Vec<u8>) {
    let addr = base.strip_prefix("http://").unwrap();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut request =
        format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for h in extra {
        request.push_str(h);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let split = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&buf[..split]).into_owned();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head, buf[split + 4..].to_vec())
}

fn header(res: &reqwest::Response, name: &str) -> Option<String> {
    res.headers()
        .get(name)
        .map(|v| v.to_str().unwrap().to_owned())
}

#[tokio::test]
async fn expired_and_tampered_urls_are_403_without_detail() {
    let t = Blob::new().await;
    t.put_object("doc.txt", b"hello blob").await;
    let url = t.get_url("doc.txt", "text/plain", "inline").await;
    assert_eq!(t.http.get(&url).send().await.unwrap().status(), 200);

    // Expired: signed an hour ago for five minutes.
    let past = Timestamp::from_jiff(
        now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    );
    let old = t
        .store()
        .presign_get(t.b(), "doc.txt", TTL, past, "text/plain", "inline")
        .await
        .unwrap();
    let mut tampered = vec![
        rebase(&old, &t.base),
        url.replace("doc.txt", "other.txt"),
        url.replace("inline", "attachment"),
        url.replace("text/plain", "text/html")
            .replace("text%2Fplain", "text%2Fhtml"),
        url.replace("op=get", "op=put"),
        url.replace("exp=", "exp=9"),
    ];
    tampered.push(format!("{url}x"));
    tampered.push(url.split("&sig=").next().unwrap().to_owned());
    for bad in tampered {
        let res = t.http.get(&bad).send().await.unwrap();
        assert_eq!(res.status(), 403, "{bad}");
        assert_eq!(header(&res, "cache-control").as_deref(), Some("no-store"));
        assert!(res.bytes().await.unwrap().is_empty(), "no detail: {bad}");
    }
}

#[tokio::test]
async fn get_sets_the_signed_and_security_headers() {
    let t = Blob::new().await;
    t.put_object("a/page.html", b"<script>1</script>").await;
    let url = t
        .get_url(
            "a/page.html",
            "text/html",
            "attachment; filename=\"page.html\"",
        )
        .await;
    let res = t.http.get(&url).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let h = |n: &str| header(&res, n);
    assert_eq!(h("content-type").as_deref(), Some("text/html"));
    assert_eq!(
        h("content-disposition").as_deref(),
        Some("attachment; filename=\"page.html\"")
    );
    assert_eq!(h("x-content-type-options").as_deref(), Some("nosniff"));
    assert_eq!(
        h("content-security-policy").as_deref(),
        Some("sandbox; default-src 'none'")
    );
    assert_eq!(h("referrer-policy").as_deref(), Some("no-referrer"));
    assert_eq!(h("cache-control").as_deref(), Some("private, no-store"));
    assert_eq!(
        h("cross-origin-resource-policy").as_deref(),
        Some("cross-origin")
    );
    assert_eq!(h("accept-ranges").as_deref(), Some("bytes"));
    assert_eq!(h("content-length").as_deref(), Some("18"));
    assert!(h("etag").is_some_and(|e| e.starts_with('"')));
    assert!(h("set-cookie").is_none());
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"<script>1</script>");
}

#[tokio::test]
async fn ranges_and_head() {
    let t = Blob::new().await;
    t.put_object("r.bin", b"0123456789").await;
    let url = t
        .get_url("r.bin", "application/octet-stream", "inline")
        .await;

    let res = t
        .http
        .get(&url)
        .header("Range", "bytes=2-5")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 206);
    assert_eq!(
        header(&res, "content-range").as_deref(),
        Some("bytes 2-5/10")
    );
    assert_eq!(header(&res, "content-length").as_deref(), Some("4"));
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"2345");

    let res = t
        .http
        .get(&url)
        .header("Range", "bytes=-3")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 206);
    assert_eq!(
        header(&res, "content-range").as_deref(),
        Some("bytes 7-9/10")
    );
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"789");

    let res = t
        .http
        .get(&url)
        .header("Range", "bytes=40-")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 416);
    assert_eq!(header(&res, "content-range").as_deref(), Some("bytes */10"));

    let res = t.http.head(&url).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(header(&res, "content-length").as_deref(), Some("10"));
    assert_eq!(header(&res, "accept-ranges").as_deref(), Some("bytes"));
    assert!(res.bytes().await.unwrap().is_empty());

    let missing = t.get_url("nope", "text/plain", "inline").await;
    assert_eq!(t.http.get(&missing).send().await.unwrap().status(), 404);
}

#[tokio::test]
async fn put_object_and_part_answer_an_etag_exposed_to_cors() {
    let t = Blob::new().await;
    let put = rebase(
        &t.store()
            .presign_put(t.b(), "up/one.png", TTL, now())
            .await
            .unwrap(),
        &t.base,
    );
    let res = t
        .http
        .put(&put)
        .header("Origin", LOCAL_APP_ORIGIN)
        .header("Content-Type", "image/png")
        .body(b"png bytes".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let etag = header(&res, "etag").unwrap();
    assert!(
        header(&res, "access-control-expose-headers")
            .unwrap()
            .to_ascii_lowercase()
            .contains("etag")
    );
    assert_eq!(
        t.store()
            .head(t.b(), "up/one.png")
            .await
            .unwrap()
            .unwrap()
            .etag,
        etag
    );
    let opened =
        t.fx.store
            .open_for_get(t.b(), "up/one.png", None)
            .await
            .unwrap();
    assert_eq!(opened.record.content_type, "image/png");

    // A GET URL does not write, a PUT URL does not read.
    let get = t.get_url("up/one.png", "image/png", "inline").await;
    assert_eq!(
        t.http.put(&get).body("x").send().await.unwrap().status(),
        403
    );
    assert_eq!(t.http.get(&put).send().await.unwrap().status(), 403);

    // Multipart.
    let id = t
        .store()
        .create_multipart(t.b(), "up/big.bin")
        .await
        .unwrap();
    let mut parts = Vec::new();
    for (n, body) in [(1u32, "first-"), (2, "second")] {
        let url = rebase(
            &t.store()
                .presign_part(t.b(), "up/big.bin", &id, n, TTL, now())
                .await
                .unwrap(),
            &t.base,
        );
        let res = t.http.put(&url).body(body).send().await.unwrap();
        assert_eq!(res.status(), 200);
        parts.push(CompletedPart {
            n,
            etag: header(&res, "etag").unwrap(),
        });
    }
    t.store()
        .complete_multipart(t.b(), "up/big.bin", &id, &parts)
        .await
        .unwrap();
    assert_eq!(
        t.store()
            .read_range(t.b(), "up/big.bin", 0..100)
            .await
            .unwrap(),
        b"first-second"
    );
    // A part URL for an upload that is gone is 404.
    let url = rebase(
        &t.store()
            .presign_part(t.b(), "up/big.bin", &id, 3, TTL, now())
            .await
            .unwrap(),
        &t.base,
    );
    assert_eq!(
        t.http.put(&url).body("x").send().await.unwrap().status(),
        404
    );
}

#[tokio::test]
async fn cors_answers_for_the_app_origin_only() {
    let t = Blob::new().await;
    t.put_object("c.txt", b"cors").await;
    let url = t.get_url("c.txt", "text/plain", "inline").await;

    let res = t
        .http
        .request(reqwest::Method::OPTIONS, &url)
        .header("Origin", LOCAL_APP_ORIGIN)
        .header("Access-Control-Request-Method", "PUT")
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success());
    assert_eq!(
        header(&res, "access-control-allow-origin").as_deref(),
        Some(LOCAL_APP_ORIGIN)
    );
    assert_eq!(
        header(&res, "access-control-allow-methods").as_deref(),
        Some("GET, HEAD, PUT, OPTIONS")
    );
    assert_eq!(
        header(&res, "access-control-allow-headers").as_deref(),
        Some("Content-Type, Range")
    );
    assert_eq!(header(&res, "vary").as_deref(), Some("Origin"));

    for origin in [
        "http://evil.example",
        "null",
        "http://app.example.evil.example",
    ] {
        let res = t
            .http
            .request(reqwest::Method::OPTIONS, &url)
            .header("Origin", origin)
            .send()
            .await
            .unwrap();
        assert!(
            header(&res, "access-control-allow-origin").is_none(),
            "{origin}"
        );
        let res = t
            .http
            .get(&url)
            .header("Origin", origin)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert!(
            header(&res, "access-control-allow-origin").is_none(),
            "{origin}"
        );
    }

    let res = t
        .http
        .get(&url)
        .header("Origin", LOCAL_APP_ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(
        header(&res, "access-control-allow-origin").as_deref(),
        Some(LOCAL_APP_ORIGIN)
    );
    let expose = header(&res, "access-control-expose-headers").unwrap();
    for h in ["ETag", "Content-Range", "Content-Length", "Accept-Ranges"] {
        assert!(expose.contains(h), "{h} in {expose}");
    }
    // Never `*`, also for a request without an Origin.
    let res = t.http.get(&url).send().await.unwrap();
    assert!(header(&res, "access-control-allow-origin").is_none());
}

fn forge(key: &[u8], op: &str, bucket: &str, path_key: &str, exp: i64) -> String {
    // The canonical string of plan D4, built independently of the crate's signer.
    let mut canon = Vec::new();
    for f in [
        // The HMAC domain stays "workplace-blob-v1" (ADR-0124 keep-list: unexpired URLs stay valid).
        "workplace-blob-v1",
        op,
        bucket,
        path_key,
        &exp.to_string(),
        "",
        "",
        "",
        "",
    ] {
        canon.extend_from_slice(&(f.len() as u64).to_be_bytes());
        canon.extend_from_slice(f.as_bytes());
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(&canon);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

#[tokio::test]
async fn encoded_traversal_is_refused_and_never_reads_outside_the_bucket() {
    let t = Blob::new().await;
    let secret = t.fx.dir.path().join("secret.txt");
    std::fs::write(&secret, b"TOPSECRET").unwrap();
    // The directory above the store root, too.
    let above =
        t.fx.dir
            .path()
            .parent()
            .unwrap()
            .join(format!("outside-{}.txt", uuid::Uuid::new_v4().simple()));
    std::fs::write(&above, b"TOPSECRET").unwrap();
    let above_name = above.file_name().unwrap().to_str().unwrap().to_owned();
    t.put_object("ok.txt", b"fine").await;
    let b = t.b().to_owned();
    let q = "?op=get&exp=4102444800&sig=AAAA";

    for (target, want) in [
        (format!("/b/{b}/%2e%2e%2fsecret.txt{q}"), 400),
        (format!("/b/{b}/%2E%2E/secret.txt{q}"), 400),
        (format!("/b/{b}/..%5csecret.txt{q}"), 400),
        (format!("/b/{b}/../secret.txt{q}"), 400),
        (format!("/b/{b}/a/%2e%2e/%2e%2e/{above_name}{q}"), 400),
        (format!("/b/%2e%2e/secret.txt{q}"), 400),
        (format!("/b/{b}%2f..%2f/x{q}"), 400),
        (format!("/b/a%2fb/k{q}"), 400),
        (format!("/b/{b}/a%00b{q}"), 400),
        // Double-encoded stays literal: a valid key with a percent sign, so only the
        // signature refuses it.
        (format!("/b/{b}/%252e%252e/secret.txt{q}"), 403),
        (format!("/b/{b}/%252e%252e%252fsecret.txt{q}"), 403),
    ] {
        let (status, head, body) = raw(&t.base, "GET", &target, &[]).await;
        assert_eq!(status, want, "{target}");
        assert!(
            !String::from_utf8_lossy(&body).contains("TOPSECRET"),
            "{target}"
        );
        assert!(!head.to_ascii_lowercase().contains("set-cookie"));
    }
    let _ = std::fs::remove_file(&above);

    // A validly signed URL for a key with `..` (signed independently) is 400: validation
    // comes before the signature.
    let key = std::fs::read_to_string(t.fx.dir.path().join(".signing-key")).unwrap();
    let key = key.trim().as_bytes();
    let exp = now().as_jiff().as_second() + 300;
    let sig = forge(key, "get", &b, "../secret.txt", exp);
    let (status, _, body) = raw(
        &t.base,
        "GET",
        &format!("/b/{b}/%2e%2e%2fsecret.txt?op=get&exp={exp}&sig={sig}"),
        &[],
    )
    .await;
    assert_eq!(status, 400);
    assert!(body.is_empty());
    // The same forger signs an ordinary key correctly, so the 400 above is the validator.
    let sig = forge(key, "get", &b, "ok.txt", exp);
    let (status, _, body) = raw(
        &t.base,
        "GET",
        &format!("/b/{b}/ok.txt?op=get&exp={exp}&sig={sig}"),
        &[],
    )
    .await;
    assert_eq!((status, body.as_slice()), (200, b"fine".as_slice()));
}

/// The server keeps the authority of its terminal in `.console` beside the buckets, as it keeps
/// `.signing-key`. Neither is a bucket: no operation of the store and no URL reaches it, also not
/// one that is signed correctly, and the sweep leaves it alone.
#[tokio::test]
async fn what_the_server_keeps_beside_the_buckets_is_out_of_reach() {
    let t = Blob::new().await;
    let folder = t.fx.dir.path().join(".console/tunnel-ca");
    std::fs::create_dir_all(folder.join("objects")).unwrap();
    std::fs::write(folder.join("ca.key"), "fictional").unwrap();
    let signing = std::fs::read_to_string(t.fx.dir.path().join(".signing-key")).unwrap();
    let exp = now().as_jiff().as_second() + 300;
    for (bucket, key) in [
        (".console", "tunnel-ca/ca.key"),
        (".console/tunnel-ca", "ca.key"),
        (".", ".console/tunnel-ca/ca.key"),
        (".", ".signing-key"),
    ] {
        let s = t.store();
        assert!(s.list_keys(bucket, "").await.is_err(), "{bucket}");
        assert!(s.head(bucket, key).await.is_err(), "{bucket}");
        assert!(s.sha256(bucket, key).await.is_err(), "{bucket}");
        assert!(
            s.put_object(bucket, key, "text/plain", b"x".to_vec())
                .await
                .is_err()
        );
        assert!(s.delete_all_versions(bucket, key).await.is_err());
        let presigned = s.presign_get(bucket, key, TTL, now(), "text/plain", "inline");
        assert!(presigned.await.is_err(), "{bucket}");
        let sig = forge(signing.trim().as_bytes(), "get", bucket, key, exp);
        for target in [
            format!("/b/{bucket}/{key}?op=get&exp={exp}&sig={sig}"),
            format!(
                "/b/{}/{key}?op=get&exp={exp}&sig={sig}",
                bucket.replace('.', "%2e").replace('/', "%2f")
            ),
        ] {
            let (status, _, body) = raw(&t.base, "GET", &target, &[]).await;
            assert!(matches!(status, 400 | 404), "{target}: {status}");
            assert!(!String::from_utf8_lossy(&body).contains("fictional"));
        }
    }
    let years = jiff::SignedDuration::from_hours(24 * 365 * 3);
    let later = Timestamp::from_jiff(now().as_jiff().checked_add(years).unwrap());
    t.fx.store.sweep(later).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(folder.join("ca.key")).unwrap(),
        "fictional"
    );
}

/// A program beside the server uploads to the listener itself: the address browsers use may be
/// one that this machine cannot reach, or whose certificate it does not know.
#[tokio::test]
async fn a_program_beside_the_server_uploads_to_the_listener_itself() {
    let fx = LocalStoreFixture::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    for listen in [format!("0.0.0.0:{port}"), format!("127.0.0.1:{port}")] {
        let mut config = LocalStoreFixture::config_at(fx.dir.path());
        config.blob_origin = "https://files.wrapt.example".to_owned();
        config.blob_listen = listen.parse().unwrap();
        let store = wrapt_files::LocalDiskStore::open(&config, LOCAL_APP_ORIGIN).unwrap();
        let url = store
            .presign_put_beside(&fx.bucket, "a/b.bin", TTL, now())
            .await
            .unwrap();
        assert!(
            url.starts_with(&format!("http://127.0.0.1:{port}/b/")),
            "{url}"
        );
        let public = store
            .presign_put(&fx.bucket, "a/b.bin", TTL, now())
            .await
            .unwrap();
        assert!(public.starts_with("https://files.wrapt.example/b/"));
    }
    let router = blob_router(fx.store.clone(), Arc::new(SystemClock), None);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let mut config = LocalStoreFixture::config_at(fx.dir.path());
    config.blob_origin = "https://files.wrapt.example".to_owned();
    config.blob_listen = format!("0.0.0.0:{port}").parse().unwrap();
    let store = wrapt_files::LocalDiskStore::open(&config, LOCAL_APP_ORIGIN).unwrap();
    let url = store
        .presign_put_beside(&fx.bucket, "a/b.bin", TTL, now())
        .await
        .unwrap();
    let answer = client().put(&url).body("bytes").send().await.unwrap();
    assert_eq!(answer.status(), 200, "{url}");
    assert_eq!(
        store
            .head(&fx.bucket, "a/b.bin")
            .await
            .unwrap()
            .unwrap()
            .size,
        5
    );
}

#[tokio::test]
async fn cookies_and_authorization_change_nothing_and_no_cookie_is_set() {
    let t = Blob::new().await;
    t.put_object("k.txt", b"keep").await;
    let good = t.get_url("k.txt", "text/plain", "inline").await;
    let bad = good.replace("sig=", "sig=x");
    let put = rebase(
        &t.store()
            .presign_put(t.b(), "k2.txt", TTL, now())
            .await
            .unwrap(),
        &t.base,
    );
    let plain_cookie = [
        ("Cookie", "session=fictional-session; csrf=fictional"),
        ("Authorization", "Bearer fictional-token"),
    ];
    for (method, url) in [
        (reqwest::Method::GET, &good),
        (reqwest::Method::GET, &bad),
        (reqwest::Method::HEAD, &good),
        (reqwest::Method::PUT, &put),
        (reqwest::Method::OPTIONS, &good),
    ] {
        let mut answers = Vec::new();
        for with_creds in [false, true] {
            let mut req = t.http.request(method.clone(), url).body("payload");
            if with_creds {
                for (k, v) in plain_cookie {
                    req = req.header(k, v);
                }
            }
            let res = req.send().await.unwrap();
            assert!(res.headers().get("set-cookie").is_none());
            let mut headers: Vec<_> = res
                .headers()
                .iter()
                .filter(|(n, _)| n.as_str() != "date")
                .map(|(n, v)| (n.to_string(), v.to_str().unwrap().to_owned()))
                .collect();
            headers.sort();
            answers.push((res.status(), headers, res.bytes().await.unwrap()));
        }
        assert_eq!(answers[0], answers[1], "{method} {url}");
    }
}

// ---- the media grant route on the blob origin ----

async fn media_world() -> (World, Blob, support::Entity, wrapt_files_api::PackagedMedia) {
    let w = World::memory_media(FakeToolchain::new(), |c| {
        c.backend = Some(FilesBackend::Local);
        c.local = Some(LocalConfig {
            dir: "unused".to_owned(),
            blob_listen: "127.0.0.1:8090".parse().unwrap(),
            blob_origin: LOCAL_BLOB_ORIGIN.to_owned(),
            signing_key: None,
        });
    })
    .await;
    let owner = w.task().await;
    let bundle = packaged(&w, &owner).await;
    let fx = LocalStoreFixture::new();
    let router = blob_router(fx.store.clone(), w.deps.clock.clone(), Some(w.deps.clone()));
    let base = serve(router).await;
    (
        w,
        Blob {
            fx,
            base,
            http: client(),
        },
        owner,
        bundle,
    )
}

async fn grant(w: &World, owner: &support::Entity, prefix: &str) -> String {
    w.svc
        .media_grant(
            &w.system_cx(),
            &owner.reference,
            prefix,
            Duration::from_secs(4 * 3600),
        )
        .await
        .unwrap()
        .base_url
}

#[tokio::test]
async fn media_grant_is_absolute_on_the_blob_origin_and_serves_ranges() {
    let (w, t, owner, bundle) = media_world().await;
    let base_url = grant(&w, &owner, &bundle.prefix).await;
    assert!(
        base_url.starts_with(&format!("{LOCAL_BLOB_ORIGIN}/api/v1/media/g/")),
        "{base_url}"
    );
    let url = format!("{}video/seg_00000.m4s", rebase(&base_url, &t.base));
    let res = t
        .http
        .get(&url)
        .header("Origin", LOCAL_APP_ORIGIN)
        .header("Range", "bytes=2-5")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 206);
    assert_eq!(
        header(&res, "content-range").as_deref(),
        Some("bytes 2-5/9")
    );
    assert_eq!(
        header(&res, "access-control-allow-origin").as_deref(),
        Some(LOCAL_APP_ORIGIN)
    );
    assert!(header(&res, "set-cookie").is_none());
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"gmen");
    // A preflight for the media path answers too.
    let res = t
        .http
        .request(reqwest::Method::OPTIONS, &url)
        .header("Origin", LOCAL_APP_ORIGIN)
        .send()
        .await
        .unwrap();
    assert!(header(&res, "access-control-allow-origin").is_some());
}

#[tokio::test]
async fn media_grants_expire_and_are_revoked() {
    let (w, t, owner, bundle) = media_world().await;
    let rel = "video/seg_00000.m4s";
    let old = rebase(&grant(&w, &owner, &bundle.prefix).await, &t.base);
    assert_eq!(
        t.http
            .get(format!("{old}{rel}"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    w.advance(60);
    w.svc
        .revoke_media_grants(&w.system_cx(), std::slice::from_ref(&bundle.prefix))
        .await
        .unwrap();
    let res = t.http.get(format!("{old}{rel}")).send().await.unwrap();
    assert_eq!(res.status(), 403);
    assert!(res.bytes().await.unwrap().is_empty());

    w.advance(1);
    let fresh = rebase(&grant(&w, &owner, &bundle.prefix).await, &t.base);
    assert_eq!(
        t.http
            .get(format!("{fresh}{rel}"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    w.advance(4 * 3600 + 1);
    assert_eq!(
        t.http
            .get(format!("{fresh}{rel}"))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
}

#[tokio::test]
async fn cors_allows_credentials_for_the_app_origin_only() {
    let t = Blob::new().await;
    t.put_object("acac.txt", b"cors").await;
    let url = t.get_url("acac.txt", "text/plain", "inline").await;
    let acac = "access-control-allow-credentials";

    let res = t
        .http
        .get(&url)
        .header("Origin", LOCAL_APP_ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(header(&res, acac).as_deref(), Some("true"));
    let res = t
        .http
        .request(reqwest::Method::OPTIONS, &url)
        .header("Origin", LOCAL_APP_ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(header(&res, acac).as_deref(), Some("true"));
    for origin in ["http://evil.example", "null"] {
        let res = t
            .http
            .get(&url)
            .header("Origin", origin)
            .send()
            .await
            .unwrap();
        assert!(header(&res, acac).is_none(), "{origin}");
    }
    let res = t.http.get(&url).send().await.unwrap();
    assert!(header(&res, acac).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn content_length_always_matches_the_bytes_delivered_during_overwrites() {
    let t = Arc::new(Blob::new().await);
    t.put_object("hot.txt", &[b'a'; 10]).await;
    let url = t.get_url("hot.txt", "text/plain", "inline").await;
    let writer = {
        let t = t.clone();
        tokio::spawn(async move {
            for i in 0..300usize {
                let len = if i % 2 == 0 { 3 } else { 200_000 };
                t.put_object("hot.txt", &vec![b'b'; len]).await;
            }
        })
    };
    let mut readers = Vec::new();
    for _ in 0..3 {
        let (t, url) = (t.clone(), url.clone());
        readers.push(tokio::spawn(async move {
            for _ in 0..150 {
                let res = t.http.get(&url).send().await.unwrap();
                if res.status() != 200 {
                    continue;
                }
                let want: usize = header(&res, "content-length").unwrap().parse().unwrap();
                let got = res.bytes().await.map(|b| b.len());
                assert_eq!(got.ok(), Some(want), "Content-Length differs from the body");
            }
        }));
    }
    for r in readers {
        r.await.unwrap();
    }
    writer.await.unwrap();
}

fn tmp_files(t: &Blob) -> usize {
    let dir = t.fx.store.root().join(t.b()).join("tmp");
    std::fs::read_dir(dir).map_or(0, Iterator::count)
}

async fn put_url(t: &Blob, key: &str) -> String {
    rebase(
        &t.store().presign_put(t.b(), key, TTL, now()).await.unwrap(),
        &t.base,
    )
}

fn chunked(chunks: usize, len: usize) -> reqwest::Body {
    let items: Vec<Result<Vec<u8>, std::io::Error>> =
        (0..chunks).map(|_| Ok(vec![7u8; len])).collect();
    reqwest::Body::wrap_stream(futures_util::stream::iter(items))
}

#[tokio::test]
async fn an_upload_body_over_the_cap_is_413_and_leaves_nothing() {
    let t = Blob::new().await;
    t.fx.store.set_upload_caps(1000, 2000);

    // A declared length over the cap is refused before the body is read.
    let url = put_url(&t, "up/big.bin").await;
    let res = t.http.put(&url).body(vec![7u8; 1001]).send().await.unwrap();
    assert_eq!(res.status(), 413);

    // A chunked body without a length is cut off while streaming.
    let url = put_url(&t, "up/chunked.bin").await;
    let res = t.http.put(&url).body(chunked(8, 400)).send().await.unwrap();
    assert_eq!(res.status(), 413);

    assert!(t.store().head(t.b(), "up/big.bin").await.unwrap().is_none());
    assert!(
        t.store()
            .head(t.b(), "up/chunked.bin")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(tmp_files(&t), 0);

    // A body within the cap still succeeds.
    let url = put_url(&t, "up/ok.bin").await;
    let res = t.http.put(&url).body(vec![7u8; 1000]).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        t.store()
            .head(t.b(), "up/ok.bin")
            .await
            .unwrap()
            .unwrap()
            .size,
        1000
    );
}

#[tokio::test]
async fn a_part_over_the_cap_is_413_and_leaves_nothing() {
    let t = Blob::new().await;
    t.fx.store.set_upload_caps(1000, 2000);
    let id = t
        .store()
        .create_multipart(t.b(), "up/parts.bin")
        .await
        .unwrap();
    let url = rebase(
        &t.store()
            .presign_part(t.b(), "up/parts.bin", &id, 1, TTL, now())
            .await
            .unwrap(),
        &t.base,
    );
    let res = t.http.put(&url).body(vec![1u8; 2001]).send().await.unwrap();
    assert_eq!(res.status(), 413);
    assert_eq!(
        t.http
            .put(&url)
            .body(chunked(8, 400))
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    assert_eq!(tmp_files(&t), 0);

    // A part within the cap (above the single cap) still succeeds.
    let res = t.http.put(&url).body(vec![1u8; 2000]).send().await.unwrap();
    assert_eq!(res.status(), 200);
}
