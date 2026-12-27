//! The HTTP client: one place that sends requests and one decoder for the answers.

use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};

use crate::config::{Env, Server};
use crate::exit::CliError;
use crate::mcp;
use crate::store::Secret;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(70);

/// Turns a non-2xx answer into an error: a problem document with a `code` exits by the table;
/// anything else exits 1.
#[must_use]
pub fn problem_error(status: u16, document: Option<Value>) -> CliError {
    if let Some(document) = document
        && let Some(error) = CliError::from_document(document)
    {
        return error;
    }
    CliError::with_exit(
        1,
        &format!("http_{status}"),
        format!("the server answered {status} without a problem document"),
        None,
    )
}

/// An authenticated client for one server.
pub struct Client {
    inner: reqwest::Client,
    server: Server,
    token: Option<Secret>,
    /// `WRAPT_SANDBOX`: the sandbox key sent as `X-Workplace-Sandbox` (threads' development path).
    sandbox: Option<String>,
    /// The project scope (`--project` / `WRAPT_PROJECT`), sent to tools that declare `project`.
    project: Option<String>,
    /// The tools that declare a `project` argument, read from `tools/list` at most once.
    project_tools: std::sync::Mutex<Option<std::collections::HashSet<String>>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("server", &self.server)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

/// A plain client without credentials, for the login exchange.
///
/// # Errors
/// [`CliError`] when the client cannot be built.
pub fn plain_client() -> Result<reqwest::Client, CliError> {
    // The first call installs the provider; later calls find it installed.
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("wrapt-cli/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| CliError::failure(format!("cannot build the HTTP client: {e}")))
}

/// Sends `request`, returning the status and the body bytes.
///
/// # Errors
/// A network [`CliError`].
pub async fn send(request: reqwest::RequestBuilder) -> Result<(u16, Vec<u8>), CliError> {
    let response = request
        .send()
        .await
        .map_err(|e| CliError::network(format!("the request failed: {}", describe(e))))?;
    let status = response.status().as_u16();
    let body = response
        .bytes()
        .await
        .map_err(|e| CliError::network(format!("reading the answer failed: {}", describe(e))))?;
    Ok((status, body.to_vec()))
}

/// The error without its URL chain details that could echo query strings.
fn describe(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(next) = source {
        text.push_str(": ");
        text.push_str(&next.to_string());
        source = next.source();
    }
    text
}

impl Client {
    /// A client for `server` that sends `token` as a bearer when there is one.
    ///
    /// # Errors
    /// [`CliError`] when the client cannot be built.
    pub fn new(server: Server, token: Option<Secret>) -> Result<Self, CliError> {
        Ok(Self {
            inner: plain_client()?,
            server,
            token,
            sandbox: None,
            project: None,
            project_tools: std::sync::Mutex::new(None),
        })
    }

    /// Scopes tool calls to `project` (a slug); `None` sends nothing.
    #[must_use]
    pub fn with_project(mut self, project: Option<String>) -> Self {
        self.project = project;
        self
    }

    /// The project scope, if any.
    #[must_use]
    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    async fn declares_project(&self, name: &str) -> Result<bool, CliError> {
        let cached = self
            .project_tools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let tools = match cached {
            Some(tools) => tools,
            None => {
                let listing = self.mcp("tools/list", json!({})).await?;
                let tools: std::collections::HashSet<String> = listing
                    .get("tools")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|tool| tool.pointer("/inputSchema/properties/project").is_some())
                    .filter_map(|tool| tool.get("name").and_then(Value::as_str))
                    .map(mcp::wire_name)
                    .collect();
                *self
                    .project_tools
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tools.clone());
                tools
            }
        };
        Ok(tools.contains(&mcp::wire_name(name)))
    }

    /// Sends `X-Workplace-Sandbox` on every request when `WRAPT_SANDBOX` is set. The core
    /// requires it for agent tokens (`cnf.sandbox`); threadd writes it next to `WRAPT_TOKEN`.
    #[must_use]
    pub fn with_sandbox_from(mut self, env: &Env) -> Self {
        self.sandbox = env.var("WRAPT_SANDBOX").map(str::to_owned);
        self
    }

    fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let request = match &self.sandbox {
            Some(sandbox) => request.header("X-Workplace-Sandbox", sandbox),
            None => request,
        };
        match &self.token {
            Some(token) => request.bearer_auth(token.expose()),
            None => request,
        }
    }

    /// `POST /mcp` with `method` and `params`; the `result` object of the answer.
    ///
    /// # Errors
    /// [`CliError`] by the shared decoder.
    pub async fn mcp(&self, method: &str, params: Value) -> Result<Value, CliError> {
        let req = mcp::request(1, method, params);
        let mut builder = self.inner.post(self.server.join("/mcp")?);
        for (name, value) in &req.headers {
            builder = builder.header(*name, value);
        }
        let body = serde_json::to_vec(&req.body)
            .map_err(|e| CliError::failure(format!("cannot encode the request: {e}")))?;
        let (status, bytes) = send(self.authorize(builder).body(body)).await?;
        mcp::decode(status, &bytes)
    }

    /// Calls a tool and returns its structured content (or the whole result when it has none).
    ///
    /// # Errors
    /// [`CliError`] by the shared decoder.
    pub async fn tool(&self, name: &str, mut arguments: Value) -> Result<Value, CliError> {
        if let Some(project) = &self.project
            && let Some(map) = arguments.as_object_mut()
            && !map.contains_key("project")
            && self.declares_project(name).await?
        {
            map.insert("project".to_owned(), Value::from(project.clone()));
        }
        let result = self
            .mcp("tools/call", json!({"name": name, "arguments": arguments}))
            .await?;
        Ok(match result.get("structuredContent") {
            Some(content) if !content.is_null() => content.clone(),
            _ => result,
        })
    }

    /// Downloads a REST response unchanged, with the same authentication and error table.
    ///
    /// # Errors
    /// [`CliError`] for a transport failure or a non-2xx response.
    pub async fn get_bytes(&self, path: &str) -> Result<Vec<u8>, CliError> {
        let request = self.inner.get(self.server.join(path)?);
        let (status, bytes) = send(self.authorize(request)).await?;
        if (200..300).contains(&status) {
            Ok(bytes)
        } else {
            Err(problem_error(status, serde_json::from_slice(&bytes).ok()))
        }
    }

    /// A REST call. A 2xx answer is its JSON body (`null` when empty, a string when it is not
    /// JSON); anything else goes through [`problem_error`].
    ///
    /// # Errors
    /// [`CliError`] as above.
    pub async fn api(
        &self,
        method: &Method,
        path: &str,
        headers: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Value, CliError> {
        Ok(self.api_with_etag(method, path, headers, body).await?.0)
    }

    /// [`Client::api`] that also returns the answer's `ETag`, which `If-Match` on the next write
    /// needs.
    ///
    /// # Errors
    /// [`CliError`] as for [`Client::api`].
    pub async fn api_with_etag(
        &self,
        method: &Method,
        path: &str,
        headers: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<(Value, Option<String>), CliError> {
        let mut builder = self.inner.request(method.clone(), self.server.join(path)?);
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = body {
            let bytes = serde_json::to_vec(body)
                .map_err(|e| CliError::failure(format!("cannot encode the body: {e}")))?;
            let content_type = if *method == Method::PATCH {
                "application/merge-patch+json"
            } else {
                "application/json"
            };
            builder = builder.header("Content-Type", content_type).body(bytes);
        }
        let response = self
            .authorize(builder)
            .send()
            .await
            .map_err(|e| CliError::network(format!("the request failed: {}", describe(e))))?;
        let status = response.status().as_u16();
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = response.bytes().await.map_err(|e| {
            CliError::network(format!("reading the answer failed: {}", describe(e)))
        })?;
        if (200..300).contains(&status) {
            if bytes.is_empty() {
                return Ok((Value::Null, etag));
            }
            let value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::from(String::from_utf8_lossy(&bytes).into_owned()));
            return Ok((value, etag));
        }
        Err(problem_error(status, serde_json::from_slice(&bytes).ok()))
    }
}
