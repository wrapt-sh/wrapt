//! The outbound client of the service tier (PL8 D3): the one place core calls a service plugin.
//!
//! It copies the setup of the MCP internet fetcher: proxies off, no redirects (a 3xx is returned
//! as it is and never followed), a body cap, a connect timeout and a total timeout, one
//! resolution per call whose addresses go through the egress [`AddressGuard`], and the dial goes
//! only to what the guard let through (resolve-then-dial, so a name is never resolved twice).
//!
//! The guard keeps refusing private and loopback addresses. The only exemption is the **exact host
//! and port of the approved endpoint of an installed, enabled service plugin**, built from the
//! plugin's current stored manifest on every call ([`Plugins::service_call`]); another port of the
//! same host, another host and a plugin that is not enabled are refused. Production and tests
//! take the same path: a fake plugin on loopback is reached because its endpoint is the approved
//! one.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use url::{Host, Url};
use wrapt_core::Ctx;
use wrapt_egress_api::{AddressGuard, DenyReason};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_plugins_api::PluginsError;

use crate::error::{internal, sqlx_err};
use crate::repo;
use crate::service::{Plugins, is_http_service};
use crate::service_tier::repo as tier_repo;

/// How long one connection attempt may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The default total time of a call.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// The default cap on a response body.
pub const DEFAULT_MAX_RESPONSE: usize = 1024 * 1024;
const AGENT: &str = "wrapt-plugins/1";

/// The HTTP methods core uses towards a service plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// `GET` (health).
    Get,
    /// `POST` (webhooks, MCP).
    Post,
}

/// One request to a service plugin. The target is always `endpoint + path`.
#[derive(Debug, Clone)]
pub struct ServiceRequest {
    /// The method.
    pub method: Method,
    /// The path under the endpoint, starting with `/`.
    pub path: String,
    /// Extra headers (`Content-Type`, the webhook headers).
    pub headers: Vec<(String, String)>,
    /// The body, if any.
    pub body: Option<Vec<u8>>,
    /// The total time of the call.
    pub timeout: Duration,
    /// The most response bytes kept; more is cut and flagged.
    pub max_response: usize,
}

impl ServiceRequest {
    /// A `GET` of `path` with the default limits.
    #[must_use]
    pub fn get(path: impl Into<String>) -> Self {
        Self {
            method: Method::Get,
            path: path.into(),
            headers: Vec::new(),
            body: None,
            timeout: DEFAULT_TIMEOUT,
            max_response: DEFAULT_MAX_RESPONSE,
        }
    }

    /// A `POST` of `body` to `path` with the default limits.
    #[must_use]
    pub fn post(path: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            method: Method::Post,
            path: path.into(),
            headers: Vec::new(),
            body: Some(body),
            timeout: DEFAULT_TIMEOUT,
            max_response: DEFAULT_MAX_RESPONSE,
        }
    }

    /// With the total time of the call.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// With a response cap.
    #[must_use]
    pub const fn max_response(mut self, max: usize) -> Self {
        self.max_response = max;
        self
    }

    /// With one more header.
    #[must_use]
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }
}

/// What a service plugin answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceResponse {
    /// The HTTP status (a 3xx is not followed).
    pub status: u16,
    /// The body, at most the request's cap.
    pub body: Vec<u8>,
    /// Whether the body was cut at the cap.
    pub truncated: bool,
}

/// Why a call to a service plugin did not produce a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ServiceCallError {
    /// The plugin is not an installed, enabled service plugin with an endpoint.
    #[error("the plugin has no approved endpoint")]
    NotApproved,
    /// The guard refused the address (the reason is the guard's wire name).
    #[error("the address is refused: {0}")]
    Refused(DenyReason),
    /// The service could not be reached or the connection broke.
    #[error("the service is unreachable")]
    Unreachable,
    /// The call took longer than its limit.
    #[error("the call timed out")]
    Timeout,
}

/// The approved endpoint a call may reach even when it is private or loopback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedEndpoint {
    /// The host as the manifest wrote it (lower case).
    pub host: String,
    /// The port (explicit or the scheme's default).
    pub port: u16,
}

impl ApprovedEndpoint {
    /// The host and port of `endpoint`.
    #[must_use]
    pub fn of(endpoint: &Url) -> Option<Self> {
        Some(Self {
            host: endpoint.host_str()?.to_ascii_lowercase(),
            port: endpoint.port_or_known_default()?,
        })
    }

    fn covers(&self, url: &Url) -> bool {
        url.host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(&self.host))
            && url.port_or_known_default() == Some(self.port)
    }
}

/// Calls service plugins. Stateless: each call resolves, checks the guard and builds its own
/// connection, so no pooled connection outlives an approval.
#[derive(Debug, Clone, Copy, Default)]
pub struct ServiceClient;

impl ServiceClient {
    /// Sends `request` to `url`. A private or loopback address is allowed only when `url` is the
    /// `approved` endpoint's exact host and port.
    ///
    /// # Errors
    /// [`ServiceCallError`].
    pub async fn send(
        &self,
        url: &Url,
        approved: Option<&ApprovedEndpoint>,
        request: &ServiceRequest,
    ) -> Result<ServiceResponse, ServiceCallError> {
        let port = url
            .port_or_known_default()
            .ok_or(ServiceCallError::Refused(DenyReason::InvalidHost))?;
        let host = url
            .host()
            .ok_or(ServiceCallError::Refused(DenyReason::InvalidHost))?;
        let found: Vec<SocketAddr> = match &host {
            Host::Ipv4(ip) => vec![SocketAddr::new(IpAddr::V4(*ip), port)],
            Host::Ipv6(ip) => vec![SocketAddr::new(IpAddr::V6(*ip), port)],
            Host::Domain(name) => {
                tokio::time::timeout(request.timeout, tokio::net::lookup_host((*name, port)))
                    .await
                    .map_err(|_| ServiceCallError::Timeout)?
                    .map(Iterator::collect)
                    .unwrap_or_default()
            }
        };
        let mut guard = AddressGuard::new();
        if approved.is_some_and(|a| a.covers(url)) {
            for addr in &found {
                guard = guard.with_approved_endpoint(*addr);
            }
        }
        let allowed = guard.filter(found).map_err(ServiceCallError::Refused)?;
        rustls_provider();
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(request.timeout)
            .pool_max_idle_per_host(0);
        if let Host::Domain(name) = &host {
            builder = builder.resolve_to_addrs(name, &allowed);
        }
        let client = builder.build().map_err(|_| ServiceCallError::Unreachable)?;
        let mut call = match request.method {
            Method::Get => client.get(url.clone()),
            Method::Post => client.post(url.clone()),
        }
        .header(reqwest::header::USER_AGENT, AGENT);
        for (name, value) in &request.headers {
            call = call.header(name, value);
        }
        if let Some(body) = &request.body {
            call = call.body(body.clone());
        }
        let mut response = call.send().await.map_err(|e| map_error(&e))?;
        let status = response.status().as_u16();
        let mut body: Vec<u8> = Vec::new();
        let mut truncated = false;
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let room = request.max_response.saturating_sub(body.len());
                    if chunk.len() > room {
                        body.extend_from_slice(&chunk[..room]);
                        truncated = true;
                        break;
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => return Err(map_error(&e)),
            }
        }
        Ok(ServiceResponse {
            status,
            body,
            truncated,
        })
    }
}

fn map_error(e: &reqwest::Error) -> ServiceCallError {
    if e.is_timeout() {
        ServiceCallError::Timeout
    } else {
        ServiceCallError::Unreachable
    }
}

/// Installs the process-wide TLS provider once; harmless if one is already installed (the
/// workspace reqwest has no crypto provider of its own).
pub(crate) fn rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// An installed, enabled HTTP service plugin as its stored manifest describes it: what core may
/// call and what the admin approved.
#[derive(Debug, Clone)]
pub(crate) struct ApprovedService {
    pub id: String,
    /// The approved endpoint, normalized.
    pub endpoint: Url,
    /// The installed (approved) manifest.
    pub manifest: Manifest,
    /// The plugin's `service_generation` now.
    pub generation: i64,
    /// Who installed it (the admin to tell about problems).
    pub installed_by: Option<uuid::Uuid>,
}

impl ApprovedService {
    /// The MCP path the manifest declares (`service.mcp`); `None` when the plugin declares no MCP
    /// endpoint, so it has no tools. The one place that names it: discovery, reads and approved
    /// writes all go through it.
    pub(crate) fn mcp_path(&self) -> Option<&str> {
        self.manifest
            .service
            .as_ref()
            .and_then(|s| s.mcp.as_deref())
            .filter(|p| !p.is_empty())
    }

    /// A JSON-RPC `POST` to the plugin's declared MCP endpoint.
    pub(crate) fn mcp_request(&self, body: Vec<u8>) -> Result<ServiceRequest, ServiceCallError> {
        let path = self
            .mcp_path()
            .ok_or(ServiceCallError::Refused(DenyReason::InvalidHost))?;
        Ok(ServiceRequest::post(path, body)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream"))
    }

    /// `endpoint + path` (the endpoint's own path prefix is kept).
    pub(crate) fn url(&self, path: &str) -> Result<Url, ServiceCallError> {
        let base = self.endpoint.as_str().trim_end_matches('/');
        Url::parse(&format!("{base}{path}"))
            .map_err(|_| ServiceCallError::Refused(DenyReason::InvalidHost))
    }
}

impl Plugins {
    /// The service plugins that are installed and enabled right now, with their approved
    /// manifests, read in `tx`.
    pub(crate) async fn approved_services(
        &self,
        tx: &mut wrapt_db::Tx,
    ) -> Result<Vec<ApprovedService>, PluginsError> {
        let rows = self.rows(tx, false).await.map_err(sqlx_err)?;
        let mut out = Vec::new();
        for row in rows
            .iter()
            .filter(|r| is_http_service(r) && r.state == "enabled")
        {
            if let Some(service) = self.approved_service_of(tx, row).await? {
                out.push(service);
            }
        }
        Ok(out)
    }

    /// The approved service of one plugin row, or `None` when it is not an enabled service
    /// plugin with a usable endpoint.
    pub(crate) async fn approved_service_of(
        &self,
        tx: &mut wrapt_db::Tx,
        row: &repo::PluginRow,
    ) -> Result<Option<ApprovedService>, PluginsError> {
        if !is_http_service(row) || row.state != "enabled" {
            return Ok(None);
        }
        let Some(manifest) = repo::version_manifest(tx, &row.id, &row.installed_version)
            .await
            .map_err(sqlx_err)?
            .and_then(|v| serde_json::from_value::<Manifest>(v).ok())
        else {
            return Ok(None);
        };
        let Some(endpoint) = manifest
            .service
            .as_ref()
            .and_then(|s| Url::parse(&s.endpoint).ok())
        else {
            return Ok(None);
        };
        let generation = tier_repo::generation(tx, &row.id)
            .await
            .map_err(sqlx_err)?
            .unwrap_or(0);
        let installed_by = repo::installed_by(tx, &row.id).await.map_err(sqlx_err)?;
        Ok(Some(ApprovedService {
            id: row.id.clone(),
            endpoint,
            manifest,
            generation,
            installed_by,
        }))
    }

    /// The approved service of `plugin_id` now (enabled, service tier, endpoint present).
    pub(crate) async fn approved_service(
        &self,
        cx: &Ctx,
        plugin_id: &str,
    ) -> Result<Option<ApprovedService>, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let found = match rows.iter().find(|r| r.id == plugin_id) {
            Some(row) => self.approved_service_of(&mut tx, row).await?,
            None => None,
        };
        tx.rollback().await.map_err(|e| crate::error::db(&e))?;
        Ok(found)
    }

    /// Calls the service plugin `plugin_id` (`endpoint + request.path`). The plugin's approval is
    /// read from the database on every call: a plugin that is disabled, removed or gone, or whose
    /// endpoint changed, is refused or reached at its current endpoint only.
    ///
    /// # Errors
    /// [`ServiceCallError`]; a database failure is [`ServiceCallError::NotApproved`] (the call is
    /// not made) and logged.
    pub async fn service_call(
        &self,
        cx: &Ctx,
        plugin_id: &str,
        request: &ServiceRequest,
    ) -> Result<ServiceResponse, ServiceCallError> {
        let service = match self.approved_service(cx, plugin_id).await {
            Ok(Some(service)) => service,
            Ok(None) => return Err(ServiceCallError::NotApproved),
            Err(e) => {
                internal(&e);
                return Err(ServiceCallError::NotApproved);
            }
        };
        self.call_approved(&service, request).await
    }

    /// Calls an approved service. Callers that already read the approval in a transaction use
    /// this to avoid a second read.
    pub(crate) async fn call_approved(
        &self,
        service: &ApprovedService,
        request: &ServiceRequest,
    ) -> Result<ServiceResponse, ServiceCallError> {
        let url = service.url(&request.path)?;
        let approved = ApprovedEndpoint::of(&service.endpoint);
        ServiceClient.send(&url, approved.as_ref(), request).await
    }
}
