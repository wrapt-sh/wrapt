//! The media origin (CC3 plan D2, G1): `GET /api/v1/media/g/{token}/{*rel}` serves a bundle to
//! the holder of a grant token, with streaming, ranges, content types, cache headers and
//! revocation; it is not a files REST endpoint. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use support::http::{Api, token};
use support::media::packaged;
use support::service::World;
use support::{ALICE, Entity, ROOT};
use tower::ServiceExt;
use wrapt_core::auth::Authenticated;
use wrapt_files::media::fake::FakeToolchain;
use wrapt_files_api::PackagedMedia;
use wrapt_http::Authentication;

const TTL: Duration = Duration::from_secs(4 * 3600);

struct Fixture {
    w: World,
    owner: Entity,
    bundle: PackagedMedia,
    router: Router,
}

async fn fixture() -> Fixture {
    let w = World::memory_media(FakeToolchain::new(), |_| {}).await;
    let owner = w.task().await;
    let bundle = packaged(&w, &owner).await;
    let router = wrapt_files::media_origin(w.deps.clone());
    Fixture {
        w,
        owner,
        bundle,
        router,
    }
}

impl Fixture {
    async fn grant_url(&self) -> String {
        self.w
            .svc
            .media_grant(
                &self.w.system_cx(),
                &self.owner.reference,
                &self.bundle.prefix,
                TTL,
            )
            .await
            .unwrap()
            .base_url
    }

    async fn get(
        &self,
        path: &str,
        range: Option<&str>,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut request = Request::builder().uri(path);
        if let Some(range) = range {
            request = request.header(header::RANGE, range);
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        (
            parts.status,
            parts.headers,
            body.collect().await.unwrap().to_bytes().to_vec(),
        )
    }
}

#[tokio::test]
async fn origin_streams_object_with_type_and_cache_headers() {
    let f = fixture().await;
    let base = f.grant_url().await;

    let (status, headers, body) = f.get(&format!("{base}video/seg_00000.m4s"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"segment 0");
    assert_eq!(headers[header::CONTENT_TYPE], "video/iso.segment");
    assert_eq!(
        headers[header::CACHE_CONTROL],
        "private, max-age=31536000, immutable"
    );
    assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(headers[header::CONTENT_LENGTH], "9");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");

    let (status, headers, body) = f.get(&format!("{base}master.m3u8"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(body).unwrap().starts_with("#EXTM3U"));
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/vnd.apple.mpegurl"
    );
    assert_eq!(headers[header::CACHE_CONTROL], "private, max-age=60");

    // The relative URIs inside a playlist resolve under the same token.
    let (_, _, playlist) = f.get(&format!("{base}video/index.m3u8"), None).await;
    let playlist = String::from_utf8(playlist).unwrap();
    for uri in playlist.lines().filter(|l| l.ends_with(".m4s")) {
        let (status, ..) = f.get(&format!("{base}video/{uri}"), None).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
    }
    for (rel, ct) in [
        ("thumbs.vtt", "text/vtt; charset=utf-8"),
        ("peaks.json", "application/json"),
        ("thumbs/sprite_001.jpg", "image/jpeg"),
        ("video/init.mp4", "video/mp4"),
    ] {
        let (status, headers, _) = f.get(&format!("{base}{rel}"), None).await;
        assert_eq!(
            (status, headers[header::CONTENT_TYPE].to_str().unwrap()),
            (StatusCode::OK, ct)
        );
    }

    // HEAD answers the headers only.
    let head = Request::builder()
        .method("HEAD")
        .uri(format!("{base}video/seg_00000.m4s"))
        .body(Body::empty())
        .unwrap();
    let (status, headers, body) = f.send(head).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_LENGTH], "9");
    assert!(body.is_empty());
}

#[tokio::test]
async fn origin_serves_range() {
    let f = fixture().await;
    let url = format!("{}video/seg_00000.m4s", f.grant_url().await);
    let (status, headers, body) = f.get(&url, Some("bytes=2-5")).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, b"gmen");
    assert_eq!(headers[header::CONTENT_RANGE], "bytes 2-5/9");
    assert_eq!(headers[header::CONTENT_LENGTH], "4");
    let (status, headers, body) = f.get(&url, Some("bytes=-3")).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, b"t 0");
    assert_eq!(headers[header::CONTENT_RANGE], "bytes 6-8/9");
    let (status, headers, _) = f.get(&url, Some("bytes=40-")).await;
    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(headers[header::CONTENT_RANGE], "bytes */9");
    // A header that is not a single bytes range is ignored.
    let (status, _, body) = f.get(&url, Some("bytes=0-1,4-5")).await;
    assert_eq!((status, body.len()), (StatusCode::OK, 9));
}

#[tokio::test]
async fn origin_403_on_bad_token() {
    let f = fixture().await;
    let base = f.grant_url().await;
    let token_part = base
        .trim_start_matches("/api/v1/media/g/")
        .trim_end_matches('/');
    let rel = "master.m3u8";

    // Garbage, a tampered token and a token of another key.
    let mut tampered = token_part.to_owned();
    let at = tampered.len() - 3;
    tampered.replace_range(at..=at, if &tampered[at..=at] == "A" { "B" } else { "A" });
    for bad in ["not-a-token", "a.b", tampered.as_str()] {
        let (status, headers, body) = f.get(&format!("/api/v1/media/g/{bad}/{rel}"), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{bad}");
        assert!(body.is_empty());
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    }
    let other = FakeToolchain::new();
    let w2 = World::memory_media(other, |c| {
        c.media.grant_key = Some(wrapt_config::Secret::new(
            "another-fictional-grant-key-0123456789",
        ));
    })
    .await;
    let owner2 = w2.task().await;
    let bundle2 = packaged(&w2, &owner2).await;
    let foreign = w2
        .svc
        .media_grant(&w2.system_cx(), &owner2.reference, &bundle2.prefix, TTL)
        .await
        .unwrap()
        .base_url;
    let (status, ..) = f.get(&format!("{foreign}{rel}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Expired.
    let (status, ..) = f.get(&format!("{base}{rel}"), None).await;
    assert_eq!(status, StatusCode::OK);
    f.w.advance(4 * 3600 + 1);
    let (status, ..) = f.get(&format!("{base}{rel}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn origin_refuses_unsafe_paths_and_missing_objects() {
    let f = fixture().await;
    let base = f.grant_url().await;
    for bad in [
        "%2e%2e/%2e%2e/secret",
        "video/%2e%2e/master.m3u8",
        "a//b",
        "%2fetc/passwd",
    ] {
        let (status, ..) = f.get(&format!("{base}{bad}"), None).await;
        assert!(
            matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND),
            "{bad}: {status}"
        );
        assert_ne!(status, StatusCode::OK);
    }
    let (status, ..) = f.get(&format!("{base}video/seg_99999.m4s"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn origin_404_outside_media_bucket() {
    let f = fixture().await;
    let base = f.grant_url().await;
    // The same key in the attachments bucket is not served: only the media bucket is.
    let files_bucket = f.w.config.bucket();
    f.w.memory_store().put_object(
        &files_bucket,
        &format!("{}planted.bin", f.bundle.prefix),
        b"planted".to_vec(),
    );
    let (status, ..) = f.get(&format!("{base}planted.bin"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Another owner's key in the media bucket is out of the grant's prefix.
    let (status, ..) = f.get(&format!("{base}../../../other/x"), None).await;
    assert_ne!(status, StatusCode::OK);
}

#[tokio::test]
async fn origin_refuses_agent_principals() {
    let f = fixture().await;
    let url = format!("{}master.m3u8", f.grant_url().await);
    let agent = support::agent(
        ALICE,
        &["meetings:read"],
        wrapt_core::principal::PolicyMode::Direct,
        &f.w.env.clock,
    );
    let who = Authenticated {
        principal: Arc::new(agent),
        credential_id: uuid::Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: None,
    };
    let mut request = Request::builder().uri(&url).body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(Authentication::Authenticated(Arc::new(who)));
    let (status, ..) = f.send(request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // The same request from a person or with no credentials is served.
    let (status, ..) = f.get(&url, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn files_rest_still_hides_media() {
    let f = fixture().await;
    let api = Api::new(&f.w);
    let id = f.bundle.file_id.to_string();
    assert_eq!(api.file(&token(ALICE), &id).await.status, 404);
    assert_eq!(api.content(&token(ALICE), &id).await.status, 404);
    assert_eq!(api.file(&token(ROOT), &id).await.status, 404);
    assert_eq!(api.delete(&token(ALICE), &id).await.status, 404);
    assert_eq!(f.w.get_status(f.bundle.file_id).await, "ready");
    assert!(
        f.w.svc
            .list_for_owner(&f.w.cx(ALICE), &f.owner.reference)
            .await
            .unwrap()
            .is_empty(),
        "the attachment list does not show media"
    );
    // The origin route is not an API operation: it is not in the OpenAPI document.
    let paths = api.spec.document()["paths"].as_object().unwrap();
    assert!(
        !paths.keys().any(|p| p.contains("/media/")),
        "{:?}",
        paths.keys()
    );
}

#[tokio::test]
async fn origin_403_for_token_issued_before_revocation_and_200_for_new_grant() {
    let f = fixture().await;
    let old = f.grant_url().await;
    let rel = "video/seg_00000.m4s";
    let (status, ..) = f.get(&format!("{old}{rel}"), None).await;
    assert_eq!(status, StatusCode::OK, "works before the revocation");

    f.w.advance(60);
    f.w.svc
        .revoke_media_grants(&f.w.system_cx(), std::slice::from_ref(&f.bundle.prefix))
        .await
        .unwrap();
    // Revocation is immediate on the instance that wrote it, and the old token is dead.
    let (status, ..) = f.get(&format!("{old}{rel}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, ..) = f.get(&format!("{old}master.m3u8"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A grant issued after the revocation works, and the old one stays dead.
    f.w.advance(1);
    let fresh = f.grant_url().await;
    assert_ne!(fresh, old);
    let (status, ..) = f.get(&format!("{fresh}{rel}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, ..) = f.get(&format!("{old}{rel}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Revoking another prefix leaves this one alone.
    f.w.svc
        .revoke_media_grants(
            &f.w.system_cx(),
            &["tasks/task/other/media/v1/x/y/".to_owned()],
        )
        .await
        .unwrap();
    let (status, ..) = f.get(&format!("{fresh}{rel}"), None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_grant_authorized_before_a_revocation_is_refused() {
    let f = fixture().await;
    let rel = "video/seg_00000.m4s";
    // The reader is authorized now; the access is then taken away and the grants revoked; only
    // afterwards is the token minted.
    let authorized_at = f.w.system_cx().now();
    f.w.advance(60);
    f.w.svc
        .revoke_media_grants(&f.w.system_cx(), std::slice::from_ref(&f.bundle.prefix))
        .await
        .unwrap();
    f.w.advance(1);
    let late =
        f.w.svc
            .media_grant_authorized(
                &f.w.system_cx(),
                &f.owner.reference,
                &f.bundle.prefix,
                TTL,
                authorized_at,
            )
            .await
            .unwrap()
            .base_url;
    let (status, ..) = f.get(&format!("{late}{rel}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the late token is dead");

    // Authorized after the revocation: works.
    let again =
        f.w.svc
            .media_grant_authorized(
                &f.w.system_cx(),
                &f.owner.reference,
                &f.bundle.prefix,
                TTL,
                f.w.system_cx().now(),
            )
            .await
            .unwrap()
            .base_url;
    let (status, ..) = f.get(&format!("{again}{rel}"), None).await;
    assert_eq!(status, StatusCode::OK);

    // A moment in the future is refused.
    let future = jiff::Timestamp::from_millisecond(
        f.w.system_cx().now().as_jiff().as_millisecond() + 60_000,
    )
    .unwrap();
    assert!(
        f.w.svc
            .media_grant_authorized(
                &f.w.system_cx(),
                &f.owner.reference,
                &f.bundle.prefix,
                TTL,
                wrapt_core::Timestamp::from_jiff(future),
            )
            .await
            .is_err()
    );
}
