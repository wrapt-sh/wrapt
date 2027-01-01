//! The static site layer (OS3b, ADR-0116): the built web app served from a directory.
//!
//! [`StaticSite::load`] reads `<dir>/security-headers.json` and checks `<dir>/index.html`;
//! [`crate::layers::apply_with_site`] makes the site the router's fallback. Resolution follows the
//! rules the old web server had: a regular file under the root is served, a missing path under
//! `/assets/` is a 404, any other path gets `index.html` (the SPA fallback). Reserved prefixes,
//! other methods and anything that tries to leave the root are the standard 404 problem.
//!
//! `/plugins/<id>/<version>/<file>` is a file of an installed plugin's screens
//! ([`StaticSite::with_plugins`]), never `index.html`. Other paths below `/plugins/`, such as
//! `/plugins/<id>/panels/<panel>`, are pages of the app.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use futures_util::future::BoxFuture;
use serde::Deserialize;

/// The headers file name inside the site directory.
pub const SECURITY_HEADERS_FILE: &str = "security-headers.json";
const INDEX_FILE: &str = "index.html";
/// Path prefixes the SPA never answers (the plan's D4).
const RESERVED: [&str; 5] = ["api", "auth", "mcp", "problems", ".well-known"];
/// Marks a response the static site answered, so the rate limiter does not count it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Served;

/// Whether `raw_path` starts under a prefix the site never answers.
pub(crate) fn is_reserved(raw_path: &str) -> bool {
    let first = raw_path
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or("");
    RESERVED.contains(&first)
}

/// The only directives `csp_extra` may extend.
const EXTRA_DIRECTIVES: [&str; 3] = ["connect-src", "img-src", "media-src"];
/// How long a [`FrameSourceProvider`] answer is reused unless the site is told otherwise.
pub const DEFAULT_FRAME_SOURCE_TTL: Duration = Duration::from_secs(5);
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// Why a site could not be loaded. The messages name the file and the rule, never a path.
#[derive(Debug, thiserror::Error)]
pub enum StaticSiteError {
    /// A required file is missing or unreadable.
    #[error("the web directory has no readable {file}: {rule}")]
    Missing {
        /// The file name.
        file: &'static str,
        /// What is required of it.
        rule: &'static str,
    },
    /// `security-headers.json` breaks a rule.
    #[error("{SECURITY_HEADERS_FILE} is invalid: {0}")]
    Headers(String),
    /// A `csp_extra` entry breaks a rule.
    #[error("[web] csp_extra is invalid: {0}")]
    CspExtra(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeadersFile {
    content_security_policy: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

/// The security headers every static response carries.
#[derive(Debug, Clone)]
struct SecurityHeaders {
    csp: HeaderValue,
    /// The parsed policy, kept to rebuild the header with a `frame-src` directive.
    policy: BTreeMap<String, Vec<String>>,
    others: Vec<(HeaderName, HeaderValue)>,
}

/// A built web app, ready to serve.
#[derive(Debug, Clone)]
pub struct StaticSite {
    root: PathBuf,
    canonical_root: PathBuf,
    security: SecurityHeaders,
    frames: Option<Arc<FrameSources>>,
    plugins: Option<Arc<dyn PluginFolders>>,
}

/// Where the built screens of the installed plugins are on the disk. The files of a version never
/// change.
pub trait PluginFolders: Send + Sync + std::fmt::Debug {
    /// The folder with the screens of `plugin` in this version, when the server has it.
    fn folder(&self, plugin: &str, version: &str) -> Option<PathBuf>;
}

/// Where the origins a page may frame come from (PL8-2: the panel origins of the installed
/// service plugins). Asked at most once per ttl; an error keeps the last good list.
pub trait FrameSourceProvider: Send + Sync {
    /// The bare `http(s)` origins to admit in `frame-src`. Invalid ones are dropped and logged.
    fn origins(&self) -> BoxFuture<'_, Result<Vec<String>, String>>;
}

/// The provider, its ttl and the last good answer (header included).
struct FrameSources {
    provider: Arc<dyn FrameSourceProvider>,
    ttl: Duration,
    cache: Mutex<FrameCache>,
}

struct FrameCache {
    fetched: Option<Instant>,
    csp: Option<HeaderValue>,
}

impl std::fmt::Debug for FrameSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameSources")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

fn bad_source(s: &str) -> bool {
    s.is_empty()
        || s.chars()
            .any(|c| c.is_control() || c == ';' || c == ',' || c.is_whitespace())
}

impl StaticSite {
    /// Loads the site in `dir`; `csp_extra` (directive to origins) is appended to the policy.
    ///
    /// # Errors
    /// [`StaticSiteError`] when `index.html` or `security-headers.json` is missing or invalid, or
    /// when `csp_extra` names a directive other than `connect-src`, `img-src` or `media-src`, or an
    /// origin that is not a bare `http`, `https`, `ws` or `wss` origin (no wildcard, quote,
    /// semicolon, whitespace or path).
    pub fn load(
        dir: &Path,
        csp_extra: &BTreeMap<String, Vec<String>>,
    ) -> Result<Self, StaticSiteError> {
        let canonical_root = dir.canonicalize().map_err(|_| StaticSiteError::Missing {
            file: INDEX_FILE,
            rule: "the directory must exist",
        })?;
        let index = canonical_root
            .join(INDEX_FILE)
            .canonicalize()
            .ok()
            .filter(|p| p.is_file())
            .ok_or(StaticSiteError::Missing {
                file: INDEX_FILE,
                rule: "the built app's entry page is required",
            })?;
        if !index.starts_with(&canonical_root) {
            return Err(StaticSiteError::Missing {
                file: INDEX_FILE,
                rule: "the entry page must stay inside the web directory",
            });
        }
        let raw =
            std::fs::read_to_string(canonical_root.join(SECURITY_HEADERS_FILE)).map_err(|_| {
                StaticSiteError::Missing {
                    file: SECURITY_HEADERS_FILE,
                    rule: "the build emits it next to index.html",
                }
            })?;
        let file: HeadersFile =
            serde_json::from_str(&raw).map_err(|e| StaticSiteError::Headers(e.to_string()))?;
        let security = build_headers(file, csp_extra)?;
        Ok(Self {
            root: dir.to_path_buf(),
            canonical_root,
            security,
            frames: None,
            plugins: None,
        })
    }

    /// Serves the files of the plugins' screens too.
    #[must_use]
    pub fn with_plugins(mut self, folders: Arc<dyn PluginFolders>) -> Self {
        self.plugins = Some(folders);
        self
    }

    /// Adds a `frame-src 'self' <origins>` directive to every response's policy, with the origins
    /// from `provider`, reused for `ttl` (see [`DEFAULT_FRAME_SOURCE_TTL`]).
    #[must_use]
    pub fn with_frame_sources(
        mut self,
        provider: Arc<dyn FrameSourceProvider>,
        ttl: Duration,
    ) -> Self {
        self.frames = Some(Arc::new(FrameSources {
            provider,
            ttl,
            cache: Mutex::new(FrameCache {
                fetched: None,
                csp: None,
            }),
        }));
        self
    }

    /// The policy header for the next response. No lock is held across the provider call.
    async fn csp(&self) -> HeaderValue {
        let Some(frames) = &self.frames else {
            return self.security.csp.clone();
        };
        {
            let cache = frames
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let (Some(at), Some(csp)) = (cache.fetched, &cache.csp)
                && at.elapsed() < frames.ttl
            {
                return csp.clone();
            }
        }
        let fetched = frames.provider.origins().await;
        let mut cache = frames
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match fetched {
            Ok(origins) => {
                let csp = frame_policy(&self.security.policy, &origins)
                    .or_else(|| cache.csp.clone())
                    .unwrap_or_else(|| self.security.csp.clone());
                cache.csp = Some(csp);
                cache.fetched = Some(Instant::now());
            }
            Err(error) => {
                tracing::warn!(%error, "the frame-src origins could not be read; keeping the last list");
                if cache.csp.is_none() {
                    cache.csp = frame_policy(&self.security.policy, &[]);
                }
                cache.fetched = Some(Instant::now());
            }
        }
        cache
            .csp
            .clone()
            .unwrap_or_else(|| self.security.csp.clone())
    }

    /// The directory the site was loaded from.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.root
    }

    /// The entry page (`index.html`) with the site's security headers: what a server route that
    /// hands a path to the SPA returns (OS6g). `None` when the entry page cannot be read.
    pub async fn index_response(&self) -> Option<Response> {
        self.serve(&Method::GET, "/").await
    }

    /// Answers a request the router did not match: `None` means the standard 404 problem.
    pub(crate) async fn serve(&self, method: &Method, raw_path: &str) -> Option<Response> {
        if method != Method::GET && method != Method::HEAD {
            return None;
        }
        let segments = clean_segments(raw_path)?;
        if segments
            .first()
            .is_some_and(|s| RESERVED.contains(&s.as_str()))
        {
            return None;
        }
        if segments.len() == 1 && segments[0] == SECURITY_HEADERS_FILE {
            return None;
        }
        let head = *method == Method::HEAD;
        let site = self.clone();
        let found = tokio::task::spawn_blocking(move || match segments.as_slice() {
            // A version begins with a digit, and no page below `/plugins/<id>/` does.
            [first, id, version, file @ ..]
                if first == "plugins" && version.starts_with(|c: char| c.is_ascii_digit()) =>
            {
                site.read_plugin(id, version, &file.join("/"), head)
            }
            _ => {
                let under_assets = segments.len() > 1 && segments[0] == "assets";
                site.read(&segments.join("/"), under_assets, head)
            }
        })
        .await
        .ok()??;
        let csp = self.csp().await;
        Some(self.respond(found, csp))
    }

    /// Resolves and reads `relative`, or the `index.html` fallback.
    fn read(&self, relative: &str, under_assets: bool, head: bool) -> Option<Found> {
        let candidate = if relative.is_empty() {
            None
        } else {
            self.canonical_root.join(relative).canonicalize().ok()
        };
        let (path, name) = match candidate {
            Some(p) if p.starts_with(&self.canonical_root) && p.is_file() => {
                if p == self.canonical_root.join(SECURITY_HEADERS_FILE) {
                    return None;
                }
                (p, relative.to_owned())
            }
            // A file that resolves outside the root is never followed and never falls back.
            Some(p) if p.exists() && !p.starts_with(&self.canonical_root) => return None,
            _ => {
                if under_assets {
                    return None;
                }
                // The fallback is re-resolved: a swapped-in link out of the root is a 404.
                let index = self.canonical_root.join(INDEX_FILE).canonicalize().ok()?;
                if !index.starts_with(&self.canonical_root) || !index.is_file() {
                    return None;
                }
                (index, INDEX_FILE.to_owned())
            }
        };
        Found::read(&path, &name, name.starts_with("assets/"), head)
    }

    /// Reads `relative` in the folder of a plugin's version; a link out of it is not followed.
    fn read_plugin(&self, id: &str, version: &str, relative: &str, head: bool) -> Option<Found> {
        let folder = self.plugins.as_ref()?.folder(id, version)?;
        let folder = folder.canonicalize().ok()?;
        let path = folder.join(relative).canonicalize().ok()?;
        if !path.starts_with(&folder) || !path.is_file() {
            return None;
        }
        Found::read(&path, relative, true, head)
    }

    fn respond(&self, found: Found, csp: HeaderValue) -> Response {
        let mut response = Response::new(Body::from(found.body));
        *response.status_mut() = StatusCode::OK;
        let h = response.headers_mut();
        h.insert(CONTENT_TYPE, HeaderValue::from_static(found.content_type));
        h.insert(CONTENT_LENGTH, HeaderValue::from(found.length));
        h.insert(
            CACHE_CONTROL,
            HeaderValue::from_static(if found.immutable {
                IMMUTABLE
            } else {
                "no-cache"
            }),
        );
        h.insert(CONTENT_SECURITY_POLICY, csp);
        for (name, value) in &self.security.others {
            h.insert(name.clone(), value.clone());
        }
        response
    }
}

struct Found {
    body: Vec<u8>,
    length: usize,
    content_type: &'static str,
    immutable: bool,
}

impl Found {
    fn read(path: &Path, name: &str, immutable: bool, head: bool) -> Option<Self> {
        let (body, length) = if head {
            (
                Vec::new(),
                usize::try_from(std::fs::metadata(path).ok()?.len()).ok()?,
            )
        } else {
            let bytes = std::fs::read(path).ok()?;
            let length = bytes.len();
            (bytes, length)
        };
        Some(Self {
            immutable,
            content_type: content_type(name),
            body,
            length,
        })
    }
}

/// The decoded, validated path segments, or `None` for anything that must be a 404: bad
/// percent-encoding, a NUL, a backslash or a `..` segment (in any encoded form).
fn clean_segments(raw: &str) -> Option<Vec<String>> {
    let decoded = percent_decode(raw)?;
    if decoded.contains(['\0', '\\']) {
        return None;
    }
    let mut out = Vec::new();
    for segment in decoded.split('/') {
        match segment {
            "" | "." => {}
            ".." => return None,
            s => out.push(s.to_owned()),
        }
    }
    Some(out)
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The `Content-Type` for a file name; unknown extensions are `application/octet-stream`.
fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "wasm" => "application/wasm",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

fn build_headers(
    file: HeadersFile,
    extra: &BTreeMap<String, Vec<String>>,
) -> Result<SecurityHeaders, StaticSiteError> {
    let mut policy = file.content_security_policy;
    for (directive, sources) in &policy {
        let name_ok = !directive.is_empty()
            && directive
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !name_ok || sources.iter().any(|s| bad_source(s)) {
            return Err(StaticSiteError::Headers(format!(
                "content_security_policy directive {directive:?} must be a lowercase name with sources free of whitespace, semicolons and commas"
            )));
        }
    }
    for (directive, origins) in extra {
        if !EXTRA_DIRECTIVES.contains(&directive.as_str()) {
            return Err(StaticSiteError::CspExtra(format!(
                "only connect-src, img-src and media-src may be extended, not {directive:?}"
            )));
        }
        for origin in origins {
            check_origin(directive, origin)?;
        }
        let sources = policy
            .entry(directive.clone())
            .or_insert_with(|| vec!["'self'".to_owned()]);
        sources.extend(origins.iter().cloned());
    }
    let csp = policy_header(&policy)
        .ok_or_else(|| StaticSiteError::Headers("the policy is not a valid header value".into()))?;
    let mut others = Vec::new();
    for (name, value) in file.headers {
        let bad = |why: &str| StaticSiteError::Headers(format!("header {name:?}: {why}"));
        let header =
            HeaderName::from_bytes(name.as_bytes()).map_err(|_| bad("not a header name"))?;
        if [
            CONTENT_SECURITY_POLICY,
            CONTENT_TYPE,
            CONTENT_LENGTH,
            CACHE_CONTROL,
        ]
        .contains(&header)
        {
            return Err(bad("set by the server, not by this file"));
        }
        let value = HeaderValue::from_str(&value).map_err(|_| bad("not a header value"))?;
        others.push((header, value));
    }
    Ok(SecurityHeaders {
        csp,
        policy,
        others,
    })
}

/// An origin: `http`, `https`, `ws` or `wss`, a host and an optional port, nothing else.
fn check_origin(directive: &str, origin: &str) -> Result<(), StaticSiteError> {
    let fail =
        |why: &str| StaticSiteError::CspExtra(format!("{directive} entry {origin:?}: {why}"));
    let rest = ["https://", "http://", "wss://", "ws://"]
        .iter()
        .find_map(|p| origin.strip_prefix(p))
        .ok_or_else(|| fail("must start with https://, http://, wss:// or ws://"))?;
    let valid = valid_host_port(rest);
    if valid {
        Ok(())
    } else {
        Err(fail(
            "must be a bare origin (host and optional port): no wildcard, quote, semicolon, whitespace or path",
        ))
    }
}

/// `host` or `host:port`: a DNS-style name, an IPv4 address or a bracketed IPv6 literal, and a
/// port of 1 to 65535 digits when present.
fn valid_host_port(rest: &str) -> bool {
    let (host, port) = if let Some(inner) = rest.strip_prefix('[') {
        let Some((v6, after)) = inner.split_once(']') else {
            return false;
        };
        let ok = !v6.is_empty() && v6.bytes().all(|b| b.is_ascii_hexdigit() || b == b':');
        if !ok {
            return false;
        }
        match after {
            "" => (v6, None),
            _ => match after.strip_prefix(':') {
                Some(p) => (v6, Some(p)),
                None => return false,
            },
        }
    } else {
        match rest.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        }
    };
    if let Some(port) = port {
        let digits = !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
        if !digits || !port.parse::<u16>().is_ok_and(|n| n > 0) {
            return false;
        }
    }
    if rest.starts_with('[') {
        return true;
    }
    !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn policy_header(policy: &BTreeMap<String, Vec<String>>) -> Option<HeaderValue> {
    let csp = policy
        .iter()
        .map(|(d, s)| {
            if s.is_empty() {
                d.clone()
            } else {
                format!("{d} {}", s.join(" "))
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    HeaderValue::from_str(&csp).ok()
}

/// The policy with `frame-src 'self'` plus the valid `origins` (an existing `frame-src` keeps its
/// sources). Invalid origins are dropped and logged, never emitted.
fn frame_policy(policy: &BTreeMap<String, Vec<String>>, origins: &[String]) -> Option<HeaderValue> {
    let mut policy = policy.clone();
    let sources = policy
        .entry("frame-src".to_owned())
        .or_insert_with(|| vec!["'self'".to_owned()]);
    for origin in origins {
        if !frame_origin_ok(origin) {
            tracing::warn!(origin = %origin, "dropped an invalid frame-src origin");
        } else if !sources.contains(origin) {
            sources.push(origin.clone());
        }
    }
    policy_header(&policy)
}

/// A bare `http` or `https` origin: host and optional port, nothing else.
fn frame_origin_ok(origin: &str) -> bool {
    ["https://", "http://"]
        .iter()
        .find_map(|p| origin.strip_prefix(p))
        .is_some_and(valid_host_port)
}
