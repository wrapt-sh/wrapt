//! The in-process [`Fetcher`] (AG3 plan D13): `reqwest` with proxies off, redirects handled here
//! one hop at a time, and a DNS resolver that applies the [`AddressGuard`], so the connection goes
//! only to addresses the guard let through and a name is never resolved twice (resolve-then-dial,
//! D5). Every hop is checked against the policy before anything is sent.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION, USER_AGENT};
use url::Url;
use wrapt_egress_api::policy::HTTPS_PORT;
use wrapt_egress_api::{AddressGuard, Decision, DenyReason, Scheme};

use super::fetch::{
    FetchFailure, FetchReport, FetchRequest, Fetched, Fetcher, MAX_BODY_BYTES, MAX_REDIRECTS,
    TOTAL_TIMEOUT,
};

/// How long one connection attempt may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const AGENT: &str = "wrapt-fetch/1";
const ACCEPTED: &str =
    "text/html,text/markdown,text/plain,application/json,application/xml;q=0.9,*/*;q=0.1";

/// Looks a name up. The system resolver in production; tests substitute a stub.
pub trait NameLookup: Send + Sync + 'static {
    /// The addresses of `host` (port 0 unless the lookup knows better).
    ///
    /// # Errors
    ///
    /// The lookup failed (treated as "did not resolve").
    fn lookup<'a>(
        &'a self,
        host: &'a str,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>>;
}

/// The system resolver.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemLookup;

impl NameLookup for SystemLookup {
    fn lookup<'a>(
        &'a self,
        host: &'a str,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, 0)).await?.collect()) })
    }
}

/// The guard refused every address of a name.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("every address of the host is refused: {0}")]
struct GuardRefusal(DenyReason);

/// The reqwest resolver: lookup, then the guard.
struct GuardedResolver {
    guard: AddressGuard,
    lookup: Arc<dyn NameLookup>,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let guard = self.guard.clone();
        let lookup = self.lookup.clone();
        Box::pin(async move {
            let found = lookup.lookup(name.as_str()).await.unwrap_or_default();
            let allowed = guard.filter(found).map_err(|reason| {
                Box::new(GuardRefusal(reason)) as Box<dyn std::error::Error + Send + Sync>
            })?;
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

/// The guard's refusal inside a client error, if that is what the error is.
fn guard_refusal(error: &reqwest::Error) -> Option<DenyReason> {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(e) = source {
        if let Some(refusal) = e.downcast_ref::<GuardRefusal>() {
            return Some(refusal.0);
        }
        source = e.source();
    }
    None
}

/// The development [`Fetcher`]: runs in the server process.
#[derive(Clone)]
pub struct HttpFetcher {
    client: reqwest::Client,
    total_timeout: Duration,
}

impl std::fmt::Debug for HttpFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpFetcher").finish_non_exhaustive()
    }
}

impl HttpFetcher {
    /// The production fetcher: system DNS, the guard without exemptions.
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built.
    pub fn production() -> Result<Self, String> {
        Self::new(AddressGuard::new(), Arc::new(SystemLookup))
    }

    /// A fetcher with `guard` and `lookup` (tests exempt their local upstream and stub the names).
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built.
    pub fn new(guard: AddressGuard, lookup: Arc<dyn NameLookup>) -> Result<Self, String> {
        // The workspace reqwest has no crypto provider of its own (`rustls-no-provider`).
        rustls_provider();
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(GuardedResolver { guard, lookup }))
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|e| format!("cannot build the fetch client: {e}"))?;
        Ok(Self {
            client,
            total_timeout: TOTAL_TIMEOUT,
        })
    }

    /// Shortens the overall time limit (tests only need this; production keeps 10 s).
    #[must_use]
    pub const fn with_total_timeout(mut self, total_timeout: Duration) -> Self {
        self.total_timeout = total_timeout;
        self
    }
}

/// Installs the process-wide TLS provider once; harmless if one is already installed.
fn rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The media type of a `Content-Type` value, lowercased, without parameters.
fn media_type(value: &str) -> String {
    value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn is_text_type(media: &str) -> bool {
    media.starts_with("text/")
        || matches!(
            media,
            "application/json" | "application/xml" | "application/xhtml+xml"
        )
        || media.ends_with("+json")
        || media.ends_with("+xml")
}

/// What one hop is: scheme and port from the address, or why it cannot be fetched.
fn hop(url: &Url) -> Result<(Scheme, String, u16), FetchFailure> {
    let scheme = match url.scheme() {
        "https" => Scheme::Https,
        "http" => Scheme::Http,
        _ => return Err(FetchFailure::Denied("scheme_not_allowed".to_owned())),
    };
    let host = url
        .host_str()
        .ok_or_else(|| FetchFailure::Denied(DenyReason::InvalidHost.as_str().to_owned()))?;
    let port = url.port_or_known_default().unwrap_or(HTTPS_PORT);
    Ok((scheme, host.to_owned(), port))
}

impl HttpFetcher {
    async fn run(&self, request: FetchRequest) -> FetchReport {
        let FetchRequest { mut url, policy } = request;
        let mut redirects = 0_usize;
        let mut report = FetchReport {
            host: url.host_str().unwrap_or_default().to_owned(),
            port: url.port_or_known_default().unwrap_or(0),
            bytes_down: 0,
            result: Err(FetchFailure::Unreachable),
        };
        loop {
            report.host = url.host_str().unwrap_or_default().to_owned();
            report.port = url.port_or_known_default().unwrap_or(0);
            let (scheme, host, port) = match hop(&url) {
                Ok(hop) => hop,
                Err(failure) => {
                    report.result = Err(failure);
                    return report;
                }
            };
            if let Decision::Deny(reason) = policy.fetch(&host, scheme, port) {
                report.result = Err(reason.into());
                return report;
            }
            let response = match self
                .client
                .get(url.clone())
                .header(USER_AGENT, AGENT)
                .header(ACCEPT, ACCEPTED)
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    report.result =
                        Err(guard_refusal(&error)
                            .map_or(FetchFailure::Unreachable, FetchFailure::from));
                    return report;
                }
            };
            let status = response.status();
            if status.is_redirection()
                && let Some(location) = response.headers().get(LOCATION)
            {
                redirects += 1;
                if redirects > MAX_REDIRECTS {
                    report.result = Err(FetchFailure::TooManyRedirects);
                    return report;
                }
                let next = location
                    .to_str()
                    .ok()
                    .and_then(|l| url.join(l).ok())
                    .filter(|u| u.username().is_empty() && u.password().is_none());
                let Some(next) = next else {
                    report.result = Err(FetchFailure::BadRedirect);
                    return report;
                };
                url = next;
                continue;
            }
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(media_type)
                .unwrap_or_default();
            if !is_text_type(&content_type) {
                report.result = Err(FetchFailure::UnsupportedType(content_type));
                return report;
            }
            let mut response = response;
            let mut body: Vec<u8> = Vec::new();
            let mut body_truncated = false;
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        let room = MAX_BODY_BYTES - body.len();
                        if chunk.len() > room {
                            body.extend_from_slice(&chunk[..room]);
                            body_truncated = true;
                            break;
                        }
                        body.extend_from_slice(&chunk);
                    }
                    Ok(None) => break,
                    Err(_) => {
                        report.bytes_down = body.len() as u64;
                        report.result = Err(FetchFailure::Unreachable);
                        return report;
                    }
                }
            }
            report.bytes_down = body.len() as u64;
            report.result = Ok(Fetched {
                final_url: url,
                status: status.as_u16(),
                content_type,
                body,
                body_truncated,
            });
            return report;
        }
    }
}

#[async_trait]
impl Fetcher for HttpFetcher {
    async fn fetch(&self, request: FetchRequest) -> FetchReport {
        let host = request.url.host_str().unwrap_or_default().to_owned();
        let port = request.url.port_or_known_default().unwrap_or(0);
        match tokio::time::timeout(self.total_timeout, self.run(request)).await {
            Ok(report) => report,
            Err(_elapsed) => FetchReport {
                host,
                port,
                bytes_down: 0,
                result: Err(FetchFailure::Timeout),
            },
        }
    }
}
