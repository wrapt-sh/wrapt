//! CSRF verification and the WebSocket origin check (plan D8). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use http::Method;
use support::{Fixture, fixture};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{Authentication, CsrfRequest, SessionInfo};

const TOKEN: &str = "k3Jx0b2m8e9QpLz4wYv7TnA1cRdUfGhS6iOaB5sWqXE";
const ORIGIN: &str = "http://localhost:5173";

fn session() -> Authentication {
    Authentication::Session {
        principal: Arc::new(Principal::new(
            UserId::new(),
            Role::Member,
            PrincipalKind::Session,
        )),
        session: SessionInfo {
            id: Uuid::now_v7(),
            csrf_token: TOKEN.to_owned(),
            auth_time: None,
        },
    }
}

fn pat() -> Authentication {
    Authentication::Pat {
        principal: Arc::new(Principal::new(
            UserId::new(),
            Role::Member,
            PrincipalKind::Pat,
        )),
        token_id: Uuid::now_v7(),
    }
}

/// A request that passes: a JSON `POST` with the token and the right origin.
fn good<'a>() -> CsrfRequest<'a> {
    CsrfRequest {
        method: &Method::POST,
        csrf_header: Some(TOKEN),
        origin: Some(ORIGIN),
        sec_fetch_site: None,
        content_type: Some("application/json"),
        has_body: true,
    }
}

fn forbidden(f: &Fixture, auth: &Authentication, req: &CsrfRequest<'_>) {
    let e = f.identity.verify_csrf(auth, req).unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden, "{e}");
    // The reason stays in the log: the message names none of the inputs.
    let text = e.to_string();
    for secret in [TOKEN, ORIGIN] {
        assert!(!text.contains(secret), "{text}");
    }
}

#[tokio::test]
async fn a_complete_request_passes() {
    let f = fixture().await;
    f.identity.verify_csrf(&session(), &good()).unwrap();
}

#[tokio::test]
async fn each_condition_fails_alone() {
    let f = fixture().await;
    let a = session();
    // No token, a wrong token, a token of another length.
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            csrf_header: None,
            ..good()
        },
    );
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            csrf_header: Some("k3Jx0b2m8e9QpLz4wYv7TnA1cRdUfGhS6iOaB5sWqXF"),
            ..good()
        },
    );
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            csrf_header: Some(""),
            ..good()
        },
    );
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            csrf_header: Some("short"),
            ..good()
        },
    );
    // No origin and no same-origin fetch metadata, or a foreign one.
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            origin: None,
            ..good()
        },
    );
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            origin: Some("https://evil.example"),
            ..good()
        },
    );
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            origin: Some("null"),
            ..good()
        },
    );
    // No content type on a request with a body.
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            content_type: None,
            ..good()
        },
    );
}

#[tokio::test]
async fn the_origin_must_match_scheme_host_and_port() {
    let f = fixture().await;
    let a = session();
    for bad in [
        "https://localhost:5173",
        "http://localhost:5174",
        "http://localhost",
        "http://localhost.evil.example:5173",
        "http://localhost:5173/",
        "http://localhost:5173/x",
        "http://user@localhost:5173",
        "HTTP://LOCALHOST:5173/",
    ] {
        forbidden(
            &f,
            &a,
            &CsrfRequest {
                origin: Some(bad),
                ..good()
            },
        );
    }
}

#[tokio::test]
async fn without_origin_same_origin_fetch_metadata_is_enough() {
    let f = fixture().await;
    let a = session();
    let ok = CsrfRequest {
        origin: None,
        sec_fetch_site: Some("same-origin"),
        ..good()
    };
    f.identity.verify_csrf(&a, &ok).unwrap();
    for site in ["same-site", "cross-site", "none", ""] {
        forbidden(
            &f,
            &a,
            &CsrfRequest {
                origin: None,
                sec_fetch_site: Some(site),
                ..good()
            },
        );
    }
    // A present, wrong Origin is not rescued by the header.
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            origin: Some("https://evil.example"),
            sec_fetch_site: Some("same-origin"),
            ..good()
        },
    );
}

#[tokio::test]
async fn safe_methods_and_bearer_skip_the_checks() {
    let f = fixture().await;
    let nothing = CsrfRequest {
        method: &Method::GET,
        csrf_header: None,
        origin: None,
        sec_fetch_site: None,
        content_type: None,
        has_body: false,
    };
    for m in [Method::GET, Method::HEAD, Method::OPTIONS] {
        f.identity
            .verify_csrf(
                &session(),
                &CsrfRequest {
                    method: &m,
                    ..nothing
                },
            )
            .unwrap();
    }
    let post = CsrfRequest {
        method: &Method::POST,
        has_body: true,
        ..nothing
    };
    f.identity.verify_csrf(&pat(), &post).unwrap();
    f.identity
        .verify_csrf(&Authentication::Anonymous, &post)
        .unwrap();
    forbidden(&f, &session(), &post);
    for m in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
        forbidden(
            &f,
            &session(),
            &CsrfRequest {
                method: &m,
                ..nothing
            },
        );
    }
}

#[tokio::test]
async fn json_media_types_pass() {
    let f = fixture().await;
    let a = session();
    for ct in [
        "application/json",
        "application/json; charset=utf-8",
        "Application/JSON",
        "application/merge-patch+json",
        "application/problem+json; charset=utf-8",
        "application/vnd.wrapt.v1+json",
    ] {
        f.identity
            .verify_csrf(
                &a,
                &CsrfRequest {
                    method: &Method::PATCH,
                    content_type: Some(ct),
                    ..good()
                },
            )
            .unwrap_or_else(|e| panic!("{ct}: {e}"));
    }
}

#[tokio::test]
async fn other_content_types_fail_when_there_is_a_body() {
    let f = fixture().await;
    let a = session();
    for ct in [
        "text/plain",
        "text/plain; charset=utf-8",
        "application/x-www-form-urlencoded",
        "multipart/form-data; boundary=abc",
        "application/xml",
        "application/+json",
        "application/json2",
        "text/json",
        "application/x/y+json",
        "",
    ] {
        forbidden(
            &f,
            &a,
            &CsrfRequest {
                content_type: Some(ct),
                ..good()
            },
        );
    }
}

#[tokio::test]
async fn a_bodiless_request_needs_no_content_type() {
    let f = fixture().await;
    let a = session();
    let delete = CsrfRequest {
        method: &Method::DELETE,
        content_type: None,
        has_body: false,
        ..good()
    };
    f.identity.verify_csrf(&a, &delete).unwrap();
    // It still needs the token and the origin.
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            csrf_header: None,
            ..delete
        },
    );
    forbidden(
        &f,
        &a,
        &CsrfRequest {
            origin: None,
            ..delete
        },
    );
    // A custom method works the same way.
    let custom = Method::from_bytes(b"PURGE").unwrap();
    f.identity
        .verify_csrf(
            &a,
            &CsrfRequest {
                method: &custom,
                ..delete
            },
        )
        .unwrap();
}

#[tokio::test]
async fn from_parts_reads_the_headers_and_the_body_hint() {
    let build = |extra: &[(&str, &str)]| {
        let mut b = http::Request::builder()
            .method(Method::POST)
            .uri("/api/v1/tasks")
            .header("x-csrf-token", TOKEN)
            .header("origin", ORIGIN)
            .header("sec-fetch-site", "same-origin");
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        b.body(()).unwrap().into_parts().0
    };
    let parts = build(&[
        ("content-type", "application/json"),
        ("content-length", "12"),
    ]);
    let r = CsrfRequest::from_parts(&parts);
    assert_eq!(r.csrf_header, Some(TOKEN));
    assert_eq!(r.origin, Some(ORIGIN));
    assert_eq!(r.sec_fetch_site, Some("same-origin"));
    assert_eq!(r.content_type, Some("application/json"));
    assert!(r.has_body);
    assert_eq!(r.method, &Method::POST);

    assert!(!CsrfRequest::from_parts(&build(&[])).has_body);
    assert!(!CsrfRequest::from_parts(&build(&[("content-length", "0")])).has_body);
    assert!(CsrfRequest::from_parts(&build(&[("content-length", "1")])).has_body);
    assert!(CsrfRequest::from_parts(&build(&[("transfer-encoding", "chunked")])).has_body);
    // An unreadable length counts as a body.
    assert!(CsrfRequest::from_parts(&build(&[("content-length", "x")])).has_body);
}

#[tokio::test]
async fn websocket_origin_must_equal_the_public_origin() {
    let f = fixture().await;
    f.identity.check_websocket_origin(Some(ORIGIN)).unwrap();
    for bad in [
        None,
        Some("https://evil.example"),
        Some("null"),
        Some("http://localhost:5173/"),
        Some("https://localhost:5173"),
    ] {
        let e = f.identity.check_websocket_origin(bad).unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::Forbidden);
    }
}
