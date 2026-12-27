//! The web app's own files are not rate limited (OS3b as built; ADR-0116): a first page load
//! asks for hundreds of code-split chunks at once. Everything else stays limited as before.
//! The rate-limit clock is a fake that never advances, so no bucket refills during a test.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use axum::response::Response;
use axum::routing::{get, post};
use governor::clock::FakeRelativeClock;
use support::{authenticated_as, config, header_str, send, user_actor, wrapt_cx};
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::PrincipalKind;
use wrapt_http::ratelimit::{RateLimitConfig, RateQuota};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, RouteTable, StaticSite, layers};

const POLICY: &str = r#"{
  "content_security_policy": { "default-src": ["'self'"], "script-src": ["'self'"] },
  "headers": { "X-Content-Type-Options": "nosniff" }
}"#;

const BURST: u32 = 5;
const MANY: usize = 300;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "wp-static-rl-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(
            dir.join("index.html"),
            "<!doctype html><title>Wrapt</title>",
        )
        .unwrap();
        std::fs::write(dir.join("assets/app.abc123.js"), "console.log(1);").unwrap();
        std::fs::write(dir.join("security-headers.json"), POLICY).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn quota(burst: u32) -> RateQuota {
    RateQuota::new(1, 1, burst)
}

fn session_identity() -> Authenticated {
    authenticated_as(&user_actor(), PrincipalKind::Session, "fp")
}

/// The app with a tight `session` (also the anonymous class) and `anonymous_auth` quota.
fn app(dir: &Dir) -> HttpApp {
    let mut cfg: HttpConfig = config();
    cfg.rate_limits = RateLimitConfig {
        session: quota(BURST),
        anonymous_auth: quota(2),
        ..RateLimitConfig::default()
    };
    let auth = StaticAuthenticator::new().with_session("sess-1", session_identity());
    let fake = FakeRelativeClock::default();
    let w = wrapt_cx(Router::new(), &RouteTable::new(), cfg, auth, move |cx| {
        cx.with_rate_limit_clock(fake)
    });
    let site = StaticSite::load(&dir.0, &BTreeMap::new()).unwrap();
    let router = Router::new()
        .route("/api/v1/known", get(|| async { "known" }))
        .route("/auth/login", post(|| async { "in" }));
    layers::apply_with_site(router, &RouteTable::new(), w.cx.clone(), Some(site))
}

fn request(method: &str, path: &str, signed_in: bool) -> Request<Body> {
    let mut req = Request::builder().method(method).uri(path);
    if signed_in {
        req = req.header(header::COOKIE, "__Host-workplace_session=sess-1");
    }
    let mut req = req.body(Body::empty()).unwrap();
    let addr: SocketAddr = "203.0.113.7:4000".parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

async fn statuses(app: &HttpApp, method: &str, path: &str, signed_in: bool, n: usize) -> Vec<u16> {
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(
            send(app, request(method, path, signed_in))
                .await
                .status()
                .as_u16(),
        );
    }
    out
}

fn all(statuses: &[u16], code: u16) -> bool {
    statuses.iter().all(|s| *s == code)
}

#[tokio::test]
async fn an_anonymous_first_load_of_many_assets_is_never_refused() {
    let dir = Dir::new();
    let app = app(&dir);
    let got = statuses(&app, "GET", "/assets/app.abc123.js", false, MANY).await;
    assert!(all(&got, 200), "{got:?}");
}

#[tokio::test]
async fn a_signed_in_first_load_of_many_assets_is_never_refused() {
    let dir = Dir::new();
    let app = app(&dir);
    let got = statuses(&app, "GET", "/assets/app.abc123.js", true, MANY).await;
    assert!(all(&got, 200), "{got:?}");
}

#[tokio::test]
async fn the_shell_for_client_routes_and_head_requests_are_not_counted() {
    let dir = Dir::new();
    let app = app(&dir);
    for signed_in in [false, true] {
        let got = statuses(&app, "GET", "/projects/x/tasks", signed_in, MANY).await;
        assert!(all(&got, 200), "{got:?}");
        let got = statuses(&app, "HEAD", "/assets/app.abc123.js", signed_in, MANY).await;
        assert!(all(&got, 200), "{got:?}");
    }
}

#[tokio::test]
async fn static_requests_do_not_spend_the_budget_of_the_api() {
    let dir = Dir::new();
    let app = app(&dir);
    statuses(&app, "GET", "/assets/app.abc123.js", false, MANY).await;
    let got = statuses(&app, "GET", "/api/v1/known", false, BURST as usize + 1).await;
    assert_eq!(got, [200, 200, 200, 200, 200, 429]);
}

#[tokio::test]
async fn api_routes_stay_limited_anonymous_and_signed_in() {
    let dir = Dir::new();
    let app = app(&dir);
    for signed_in in [false, true] {
        let got = statuses(&app, "GET", "/api/v1/known", signed_in, BURST as usize + 1).await;
        assert_eq!(got[..BURST as usize], [200; BURST as usize], "{signed_in}");
        assert_eq!(got[BURST as usize], 429, "{signed_in}");
    }
}

#[tokio::test]
async fn unknown_paths_that_answer_404_stay_limited() {
    let dir = Dir::new();
    for path in ["/api/v1/unknown", "/assets/missing.js"] {
        let app = app(&dir);
        let got = statuses(&app, "GET", path, false, BURST as usize + 1).await;
        assert_eq!(got[..BURST as usize], [404; BURST as usize], "{path}");
        assert_eq!(got[BURST as usize], 429, "{path}");
    }
}

#[tokio::test]
async fn auth_routes_keep_the_anonymous_auth_class() {
    let dir = Dir::new();
    let app = app(&dir);
    let got = statuses(&app, "POST", "/auth/login", false, 3).await;
    assert_eq!(got, [200, 200, 429]);
}

#[tokio::test]
async fn a_static_response_keeps_its_security_and_cache_headers() {
    let dir = Dir::new();
    let app = app(&dir);
    for path in ["/assets/app.abc123.js", "/projects/x/tasks"] {
        for _ in 0..MANY {
            send(&app, request("GET", path, false)).await;
        }
        let res: Response = send(&app, request("GET", path, false)).await;
        assert_eq!(res.status(), 200, "{path}");
        assert!(header_str(&res, "content-security-policy").contains("default-src 'self'"));
        assert_eq!(header_str(&res, "x-content-type-options"), "nosniff");
        let cache = if path.starts_with("/assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        assert_eq!(header_str(&res, "cache-control"), cache, "{path}");
        assert!(res.headers().get("x-request-id").is_some(), "{path}");
    }
}
