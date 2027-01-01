//! OS3b T1: the static layer (plan D3 to D6, D10). Everything here uses fictional values.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::response::Response;
use axum::routing::get;
use support::{assert_problem, body_bytes, header_str, send, wrapt};
use wrapt_http::{HttpApp, StaticSite, layers};

const POLICY: &str = r#"{
  "content_security_policy": {
    "default-src": ["'self'"],
    "script-src": ["'self'", "'sha256-abc123='"],
    "connect-src": ["'self'"],
    "img-src": ["'self'", "data:"]
  },
  "headers": {
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "strict-origin-when-cross-origin"
  }
}"#;

const INDEX: &str = "<!doctype html><title>Wrapt</title>";

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "wp-static-site-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(dir.join("root/assets")).unwrap();
        let root = dir.join("root");
        std::fs::write(root.join("index.html"), INDEX).unwrap();
        std::fs::write(root.join("assets/app.abc123.js"), "console.log(1);").unwrap();
        std::fs::write(root.join("favicon.svg"), "<svg/>").unwrap();
        std::fs::write(root.join("security-headers.json"), POLICY).unwrap();
        std::fs::write(dir.join("secret.txt"), "outside the root").unwrap();
        Self(dir)
    }

    fn root(&self) -> PathBuf {
        self.0.join("root")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn app_for(root: &Path, extra: &BTreeMap<String, Vec<String>>) -> HttpApp {
    let site = StaticSite::load(root, extra).unwrap();
    let router = Router::new().route("/api/v1/known", get(|| async { "known" }));
    let w = wrapt(Router::new());
    layers::apply_with_site(router, &Default::default(), w.cx.clone(), Some(site))
}

fn app(dir: &Dir) -> HttpApp {
    app_for(&dir.root(), &BTreeMap::new())
}

fn req(method: &str, path: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .unwrap()
}

async fn text(res: Response) -> String {
    String::from_utf8(body_bytes(res).await.to_vec()).unwrap()
}

#[tokio::test]
async fn root_and_client_routes_get_index_html() {
    let dir = Dir::new();
    let app = app(&dir);
    for path in ["/", "/projects/x/tasks", "/index.html"] {
        let res = send(&app, req("GET", path)).await;
        assert_eq!(res.status(), 200, "{path}");
        assert_eq!(header_str(&res, "cache-control"), "no-cache", "{path}");
        assert!(header_str(&res, "content-type").starts_with("text/html"));
        assert_eq!(text(res).await, INDEX);
    }
}

#[tokio::test]
async fn assets_are_immutable_with_a_javascript_type() {
    let dir = Dir::new();
    let res = send(&app(&dir), req("GET", "/assets/app.abc123.js")).await;
    assert_eq!(res.status(), 200);
    assert_eq!(
        header_str(&res, "cache-control"),
        "public, max-age=31536000, immutable"
    );
    assert!(header_str(&res, "content-type").contains("javascript"));
    assert_eq!(text(res).await, "console.log(1);");
}

#[tokio::test]
async fn a_missing_asset_is_404_not_index_html() {
    let dir = Dir::new();
    let res = send(&app(&dir), req("GET", "/assets/x.js")).await;
    assert_problem(404, "not_found", &res);
}

#[tokio::test]
async fn other_files_are_no_cache() {
    let dir = Dir::new();
    let res = send(&app(&dir), req("GET", "/favicon.svg")).await;
    assert_eq!(res.status(), 200);
    assert_eq!(header_str(&res, "cache-control"), "no-cache");
    assert_eq!(header_str(&res, "content-type"), "image/svg+xml");
    assert_eq!(text(res).await, "<svg/>");
}

#[tokio::test]
async fn reserved_prefixes_are_the_standard_404_problem() {
    let dir = Dir::new();
    let app = app(&dir);
    for path in [
        "/api/v1/unknown",
        "/api",
        "/auth/x",
        "/mcp",
        "/problems/x",
        "/.well-known/x",
        "/%61pi/v1/unknown",
    ] {
        let res = send(&app, req("GET", path)).await;
        assert_problem(404, "not_found", &res);
    }
}

#[tokio::test]
async fn a_similar_prefix_is_the_spa() {
    let dir = Dir::new();
    let res = send(&app(&dir), req("GET", "/apix")).await;
    assert_eq!(res.status(), 200);
    assert_eq!(text(res).await, INDEX);
}

#[tokio::test]
async fn matched_routes_still_work() {
    let dir = Dir::new();
    let res = send(&app(&dir), req("GET", "/api/v1/known")).await;
    assert_eq!(res.status(), 200);
    assert_eq!(text(res).await, "known");
}

#[tokio::test]
async fn other_methods_are_404() {
    let dir = Dir::new();
    let app = app(&dir);
    for method in ["POST", "PUT", "DELETE"] {
        let res = send(&app, req(method, "/")).await;
        assert_problem(404, "not_found", &res);
    }
}

#[tokio::test]
async fn head_has_headers_and_no_body() {
    let dir = Dir::new();
    let res = send(&app(&dir), req("HEAD", "/")).await;
    assert_eq!(res.status(), 200);
    assert_eq!(header_str(&res, "cache-control"), "no-cache");
    assert_eq!(header_str(&res, "content-length"), INDEX.len().to_string());
    assert!(body_bytes(res).await.is_empty());
}

#[tokio::test]
async fn the_headers_file_is_not_served() {
    let dir = Dir::new();
    let res = send(&app(&dir), req("GET", "/security-headers.json")).await;
    assert_problem(404, "not_found", &res);
}

#[tokio::test]
async fn traversal_never_leaks_a_file() {
    let dir = Dir::new();
    let app = app(&dir);
    for path in [
        "/..%2f..%2fetc/passwd",
        "/..%2fsecret.txt",
        "/%2e%2e/secret.txt",
        "/%2e%2e/x",
        "/a\\..\\b",
        "/a%5c..%5cb",
        "/a%00b",
        "/assets/../../secret.txt",
        "/%2e%2e%2fsecret.txt",
    ] {
        let res = send(&app, req("GET", path)).await;
        assert_eq!(res.status(), 404, "{path}");
        assert!(
            !text(res).await.contains("outside the root"),
            "{path} leaked a file"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_out_of_the_root_is_not_followed() {
    let dir = Dir::new();
    std::os::unix::fs::symlink(dir.0.join("secret.txt"), dir.root().join("leak.txt")).unwrap();
    std::os::unix::fs::symlink(&dir.0, dir.root().join("assets/up")).unwrap();
    let app = app(&dir);
    for path in ["/leak.txt", "/assets/up/secret.txt"] {
        let res = send(&app, req("GET", path)).await;
        assert_eq!(res.status(), 404, "{path}");
        assert!(!text(res).await.contains("outside the root"), "{path}");
    }
}

/// The folder of the only plugin, Counters 1.0.0.
#[derive(Debug)]
struct Counters(PathBuf);

impl wrapt_http::PluginFolders for Counters {
    fn folder(&self, plugin: &str, version: &str) -> Option<PathBuf> {
        (plugin == "counters" && version == "1.0.0").then(|| self.0.clone())
    }
}

#[tokio::test]
async fn the_screens_of_a_plugin_are_files_of_its_version_only() {
    let dir = Dir::new();
    let web = dir.0.join("counters/web");
    std::fs::create_dir_all(web.join("parts")).unwrap();
    std::fs::write(web.join("entry-1a2b.js"), "export {};").unwrap();
    std::fs::write(web.join("parts/some.css"), ".counters {}").unwrap();
    std::fs::write(dir.0.join("counters/program"), "outside the root").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.0.join("secret.txt"), web.join("leak.js")).unwrap();
    let site = StaticSite::load(&dir.root(), &BTreeMap::new())
        .unwrap()
        .with_plugins(std::sync::Arc::new(Counters(web)));
    let w = wrapt(Router::new());
    let app = layers::apply_with_site(Router::new(), &Default::default(), w.cx.clone(), Some(site));

    for (path, kind, body) in [
        ("entry-1a2b.js", "text/javascript", "export {};"),
        ("parts/some.css", "text/css", ".counters {}"),
    ] {
        let path = format!("/plugins/counters/1.0.0/{path}");
        let res = send(&app, req("GET", &path)).await;
        assert_eq!(res.status(), 200, "{path}");
        assert!(header_str(&res, "content-type").starts_with(kind), "{path}");
        assert_eq!(header_str(&res, "x-content-type-options"), "nosniff");
        assert_eq!(
            header_str(&res, "cache-control"),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(text(res).await, body);
    }

    // Never the app's page, and never kept by the browser: the file may come with an update.
    for path in [
        "/plugins/counters/1.0.0/gone.js",
        "/plugins/counters/1.0.0/",
        "/plugins/counters/1.0.0/parts",
        "/plugins/counters/1.1.0/entry-1a2b.js",
        "/plugins/other/1.0.0/entry-1a2b.js",
        "/plugins/counters/1.0.0/leak.js",
        "/plugins/counters/1.0.0/../program",
        "/plugins/counters/1.0.0/%2e%2e/program",
        "/plugins/counters/1.0.0/..%2fprogram",
    ] {
        let res = send(&app, req("GET", path)).await;
        assert_eq!(res.status(), 404, "{path}");
        assert_eq!(header_str(&res, "cache-control"), "no-store", "{path}");
        let text = text(res).await;
        assert!(
            !text.contains("outside the root") && text != INDEX,
            "{path}"
        );
    }

    // Pages of the app.
    for path in ["/plugins/counters/panels/main", "/plugins/counters"] {
        let res = send(&app, req("GET", path)).await;
        assert_eq!(text(res).await, INDEX, "{path}");
    }
}

#[tokio::test]
async fn static_responses_carry_the_file_headers() {
    let dir = Dir::new();
    let app = app(&dir);
    for path in ["/", "/assets/app.abc123.js", "/favicon.svg"] {
        let res = send(&app, req("GET", path)).await;
        assert_eq!(
            header_str(&res, "content-security-policy"),
            "connect-src 'self'; default-src 'self'; img-src 'self' data:; script-src 'self' 'sha256-abc123='",
            "{path}"
        );
        assert_eq!(header_str(&res, "x-content-type-options"), "nosniff");
        assert_eq!(
            header_str(&res, "referrer-policy"),
            "strict-origin-when-cross-origin"
        );
        assert!(res.headers().contains_key("x-request-id"));
    }
}

#[tokio::test]
async fn without_a_site_the_fallback_is_unchanged() {
    let w = wrapt(Router::new());
    let app = layers::apply_with_site(Router::new(), &Default::default(), w.cx.clone(), None);
    for path in ["/", "/projects/x", "/favicon.svg"] {
        let res = send(&app, support::get(path)).await;
        assert_problem(404, "not_found", &res);
    }
    let res = send(&w.app, support::get("/")).await;
    assert_problem(404, "not_found", &res);
}

#[tokio::test]
async fn csp_extra_is_appended_to_the_directive() {
    let dir = Dir::new();
    let extra = BTreeMap::from([
        (
            "connect-src".to_owned(),
            vec![
                "https://s3.example".to_owned(),
                "wss://gw.example:8443".to_owned(),
            ],
        ),
        (
            "media-src".to_owned(),
            vec!["https://media.example".to_owned()],
        ),
    ]);
    let res = send(&app_for(&dir.root(), &extra), req("GET", "/")).await;
    let csp = header_str(&res, "content-security-policy");
    assert!(
        csp.contains("connect-src 'self' https://s3.example wss://gw.example:8443;"),
        "{csp}"
    );
    assert!(
        csp.contains("media-src 'self' https://media.example"),
        "{csp}"
    );
    assert!(csp.contains("img-src 'self' data:"), "{csp}");
}

#[test]
fn invalid_csp_extra_refuses_to_load() {
    let dir = Dir::new();
    let bad: [(&str, &str); 11] = [
        ("script-src", "https://a.example"),
        ("default-src", "https://a.example"),
        ("connect-src", "*"),
        ("connect-src", "https://*.example"),
        ("connect-src", "'self'"),
        ("connect-src", "https://a.example; script-src *"),
        ("connect-src", "https://a.example https://b.example"),
        ("connect-src", "ftp://a.example"),
        ("connect-src", "https://a.example/path"),
        ("connect-src", "a.example"),
        ("connect-src", "data:"),
    ];
    for (directive, origin) in bad {
        let extra = BTreeMap::from([(directive.to_owned(), vec![origin.to_owned()])]);
        let err = StaticSite::load(&dir.root(), &extra)
            .unwrap_err()
            .to_string();
        assert!(err.contains("csp_extra"), "{directive} {origin}: {err}");
    }
}

#[test]
fn load_names_the_missing_or_invalid_file() {
    let dir = Dir::new();
    let none = BTreeMap::new();

    std::fs::remove_file(dir.root().join("security-headers.json")).unwrap();
    let err = StaticSite::load(&dir.root(), &none)
        .unwrap_err()
        .to_string();
    assert!(err.contains("security-headers.json"), "{err}");

    std::fs::write(dir.root().join("security-headers.json"), "{not json").unwrap();
    let err = StaticSite::load(&dir.root(), &none)
        .unwrap_err()
        .to_string();
    assert!(err.contains("security-headers.json"), "{err}");

    std::fs::write(dir.root().join("security-headers.json"), POLICY).unwrap();
    std::fs::remove_file(dir.root().join("index.html")).unwrap();
    let err = StaticSite::load(&dir.root(), &none)
        .unwrap_err()
        .to_string();
    assert!(err.contains("index.html"), "{err}");
}

#[test]
fn load_rejects_a_bad_header_entry() {
    let dir = Dir::new();
    let none = BTreeMap::new();
    for body in [
        r#"{"content_security_policy":{"default-src":["'self'; x"]},"headers":{}}"#,
        r#"{"content_security_policy":{},"headers":{"Bad Name":"v"}}"#,
        r#"{"content_security_policy":{},"headers":{"X-A":"line\nbreak"}}"#,
        r#"{"content_security_policy":{},"headers":{"Content-Security-Policy":"x"}}"#,
    ] {
        std::fs::write(dir.root().join("security-headers.json"), body).unwrap();
        let err = StaticSite::load(&dir.root(), &none)
            .unwrap_err()
            .to_string();
        assert!(err.contains("security-headers.json"), "{body}: {err}");
    }
}

#[cfg(unix)]
#[test]
fn an_index_symlink_out_of_the_root_refuses_to_load() {
    let dir = Dir::new();
    let index = dir.root().join("index.html");
    std::fs::remove_file(&index).unwrap();
    std::os::unix::fs::symlink(dir.0.join("secret.txt"), &index).unwrap();
    let err = StaticSite::load(&dir.root(), &BTreeMap::new()).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("index.html"), "{text}");
    assert!(
        !text.contains("wp-static-site"),
        "no path in the message: {text}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_index_swapped_to_an_outside_symlink_after_load_is_not_served() {
    let dir = Dir::new();
    let app = app(&dir);
    let index = dir.root().join("index.html");
    std::fs::remove_file(&index).unwrap();
    std::os::unix::fs::symlink(dir.0.join("secret.txt"), &index).unwrap();
    for path in ["/", "/projects/x/tasks"] {
        let res = send(&app, req("GET", path)).await;
        assert_eq!(res.status(), 404, "{path}");
        assert!(!text(res).await.contains("outside the root"), "{path}");
    }
}

#[test]
fn csp_extra_host_and_port_syntax_is_validated() {
    let dir = Dir::new();
    for origin in [
        "https://files.example:abc",
        "https://:443",
        "https://exa mple",
        "https://files.example:65536",
        "https://files.example:",
        "https://files.example:1:2",
        "https://[::1",
        "https://-files.example",
        "https://files..example",
        "https://[files]:443",
    ] {
        let extra = BTreeMap::from([("connect-src".to_owned(), vec![origin.to_owned()])]);
        assert!(StaticSite::load(&dir.root(), &extra).is_err(), "{origin}");
    }
    for origin in [
        "https://files.example",
        "https://files.example:8443",
        "http://localhost:65535",
        "wss://a-b.example:443",
        "https://[::1]",
        "https://[::1]:8443",
    ] {
        let extra = BTreeMap::from([("connect-src".to_owned(), vec![origin.to_owned()])]);
        assert!(StaticSite::load(&dir.root(), &extra).is_ok(), "{origin}");
    }
}

// PL8-2 D2: the `frame-src` directive from the panel origins of the installed service plugins.

struct Frames(std::sync::Mutex<Result<Vec<String>, String>>);

impl Frames {
    fn new(origins: &[&str]) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self(std::sync::Mutex::new(Ok(origins
            .iter()
            .map(|o| (*o).to_owned())
            .collect()))))
    }
    fn set(&self, next: Result<Vec<String>, String>) {
        *self.0.lock().unwrap() = next;
    }
}

impl wrapt_http::FrameSourceProvider for Frames {
    fn origins(&self) -> futures_util::future::BoxFuture<'_, Result<Vec<String>, String>> {
        let now = self.0.lock().unwrap().clone();
        Box::pin(async move { now })
    }
}

fn framed_app(dir: &Dir, provider: std::sync::Arc<Frames>, ttl: std::time::Duration) -> HttpApp {
    let site = StaticSite::load(&dir.root(), &BTreeMap::new())
        .unwrap()
        .with_frame_sources(provider, ttl);
    let w = wrapt(Router::new());
    layers::apply_with_site(Router::new(), &Default::default(), w.cx.clone(), Some(site))
}

async fn frame_src(app: &HttpApp) -> Option<String> {
    let res = send(app, req("GET", "/")).await;
    let csp = header_str(&res, "content-security-policy");
    assert!(!csp.contains('*'), "{csp}");
    assert!(csp.contains("default-src 'self'; "), "{csp}");
    csp.split("; ")
        .find(|d| d.starts_with("frame-src"))
        .map(str::to_owned)
}

const TTL0: std::time::Duration = std::time::Duration::ZERO;

#[tokio::test]
async fn frame_src_lists_exactly_the_providers_origins() {
    let dir = Dir::new();
    let p = Frames::new(&["https://scoring.acme.example", "http://localhost:4100"]);
    let app = framed_app(&dir, p, TTL0);
    assert_eq!(
        frame_src(&app).await.as_deref(),
        Some("frame-src 'self' https://scoring.acme.example http://localhost:4100")
    );
}

#[tokio::test]
async fn an_empty_list_is_frame_src_self() {
    let dir = Dir::new();
    let app = framed_app(&dir, Frames::new(&[]), TTL0);
    assert_eq!(frame_src(&app).await.as_deref(), Some("frame-src 'self'"));
}

#[tokio::test]
async fn no_provider_leaves_the_policy_unchanged() {
    let dir = Dir::new();
    let app = app(&dir);
    assert_eq!(frame_src(&app).await, None);
}

#[tokio::test]
async fn invalid_and_wildcard_origins_are_dropped() {
    let dir = Dir::new();
    let p = Frames::new(&[
        "*",
        "https://*.acme.example",
        "https://ok.example",
        "https://a.example/path",
        "https://a.example; script-src *",
        "https://a.example b.example",
        "'none'",
        "ftp://a.example",
        "wss://a.example",
        "https://",
        "",
    ]);
    let app = framed_app(&dir, p, TTL0);
    assert_eq!(
        frame_src(&app).await.as_deref(),
        Some("frame-src 'self' https://ok.example")
    );
}

#[tokio::test]
async fn a_provider_failure_keeps_the_last_good_list() {
    let dir = Dir::new();
    let p = Frames::new(&["https://scoring.acme.example"]);
    let app = framed_app(&dir, p.clone(), TTL0);
    let good = "frame-src 'self' https://scoring.acme.example";
    assert_eq!(frame_src(&app).await.as_deref(), Some(good));
    p.set(Err("db down".into()));
    assert_eq!(frame_src(&app).await.as_deref(), Some(good));
}

#[tokio::test]
async fn a_provider_failing_from_the_start_is_frame_src_self() {
    let dir = Dir::new();
    let p = Frames::new(&[]);
    p.set(Err("db down".into()));
    let app = framed_app(&dir, p, TTL0);
    assert_eq!(frame_src(&app).await.as_deref(), Some("frame-src 'self'"));
}

#[tokio::test]
async fn ttl_zero_sees_a_change_on_the_next_response_and_a_long_ttl_caches() {
    let dir = Dir::new();
    let p = Frames::new(&["https://one.example"]);
    let fresh = framed_app(&dir, p.clone(), TTL0);
    let cached = framed_app(&dir, p.clone(), std::time::Duration::from_secs(60));
    assert_eq!(
        frame_src(&fresh).await.as_deref(),
        Some("frame-src 'self' https://one.example")
    );
    assert_eq!(
        frame_src(&cached).await.as_deref(),
        Some("frame-src 'self' https://one.example")
    );
    p.set(Ok(vec!["https://two.example".to_owned()]));
    assert_eq!(
        frame_src(&fresh).await.as_deref(),
        Some("frame-src 'self' https://two.example")
    );
    assert_eq!(
        frame_src(&cached).await.as_deref(),
        Some("frame-src 'self' https://one.example")
    );
}

#[tokio::test]
async fn an_existing_frame_src_in_the_file_is_extended() {
    let dir = Dir::new();
    let policy = POLICY.replace(
        "\"connect-src\"",
        "\"frame-src\": [\"'self'\", \"https://fixed.example\"],\n    \"connect-src\"",
    );
    std::fs::write(dir.root().join("security-headers.json"), policy).unwrap();
    let p = Frames::new(&["https://scoring.acme.example", "https://fixed.example"]);
    let app = framed_app(&dir, p, TTL0);
    assert_eq!(
        frame_src(&app).await.as_deref(),
        Some("frame-src 'self' https://fixed.example https://scoring.acme.example")
    );
}
