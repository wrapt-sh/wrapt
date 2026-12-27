//! The [`DbtRunner`] of an installation (ADR-0133 section 5): the `wrapt-dbt` image running next to
//! the server as a small service, `images/dbt/service/wrapt_dbt_service.py`. The server has no
//! Docker access there, so it asks the service over the internal network, with a token both got from
//! `wrapt server up`. The ClickHouse password is the service's own setting and is never sent.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wrapt_config::Secret;
use wrapt_revenue::{
    Artefacts, DbtCommand, DbtInvocation, DbtRunner, RunnerError, RunnerHandle, RunnerState,
};

use crate::config::RevenueDbtConfig;

/// Longer than ending a run takes (`GRACE_SECONDS` twice, for every run of a build).
const TIMEOUT: Duration = Duration::from_secs(60);
/// The code of a 404 that comes from the service itself and means the run is gone.
const UNKNOWN_RUN: &str = "unknown_run";

/// Runs dbt in the service next to the server.
pub struct ServiceRunner {
    base: String,
    token: Secret,
    client: OnceLock<Option<reqwest::Client>>,
}

impl std::fmt::Debug for ServiceRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceRunner")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct StartBody<'a> {
    build_db: &'a str,
    command: CommandBody<'a>,
    vars: &'a BTreeMap<String, String>,
    timezone: &'a str,
    settings: &'a BTreeMap<String, String>,
}

#[derive(Serialize)]
#[serde(tag = "name", rename_all = "snake_case")]
enum CommandBody<'a> {
    Run,
    Test { select: &'a str },
    Build { exclude: &'a str },
}

impl<'a> From<&'a DbtCommand> for CommandBody<'a> {
    fn from(command: &'a DbtCommand) -> Self {
        match command {
            DbtCommand::Run => Self::Run,
            DbtCommand::Test { select } => Self::Test { select },
            DbtCommand::Build { exclude } => Self::Build { exclude },
        }
    }
}

#[derive(Deserialize)]
struct Started {
    id: String,
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum State {
    Running,
    Exited { code: i32 },
}

/// The body of every refusal.
#[derive(Default, Deserialize)]
struct Refusal {
    #[serde(default)]
    error: String,
}

fn failed(why: impl Into<String>) -> RunnerError {
    RunnerError::Failed(why.into())
}

impl ServiceRunner {
    /// A runner that asks the service at `url`.
    #[must_use]
    pub fn new(url: &str, token: Secret) -> Self {
        Self {
            base: url.trim_end_matches('/').to_owned(),
            token,
            client: OnceLock::new(),
        }
    }

    /// The runner of `[revenue.dbt]`, or why it cannot be built from it.
    ///
    /// # Errors
    /// Names the missing key.
    pub fn from_config(config: &RevenueDbtConfig) -> Result<Self, &'static str> {
        // An empty variable of a Compose file counts as unset.
        let given = |text: &&str| !text.trim().is_empty();
        let url = config.url.as_deref().filter(given).ok_or("url")?;
        let token = config.token.as_ref().map(Secret::expose);
        let token = token.filter(given).ok_or("token")?;
        Ok(Self::new(url, Secret::new(token.to_owned())))
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::RequestBuilder, RunnerError> {
        let client = self.client.get_or_init(|| {
            // The workspace reqwest has no crypto provider of its own.
            let _ = rustls::crypto::ring::default_provider().install_default();
            reqwest::Client::builder()
                .user_agent("wrapt-server")
                .timeout(TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                // The service is on the internal network; a proxy of the machine is not asked.
                .no_proxy()
                // A question every 15 seconds: a kept connection would only be a dead one after the
                // service restarted.
                .pool_max_idle_per_host(0)
                .build()
                .ok()
        });
        let client = client
            .as_ref()
            .ok_or_else(|| failed("the HTTP client could not be built"))?;
        Ok(client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(self.token.expose()))
    }

    /// The body of a successful answer. A run the service does not know is [`RunnerError::Lost`].
    async fn answer(&self, request: reqwest::RequestBuilder) -> Result<Vec<u8>, RunnerError> {
        let unreachable = |error: reqwest::Error| {
            failed(if error.is_timeout() {
                "the revenue service did not answer in time"
            } else {
                "the revenue service could not be reached"
            })
        };
        let response = request.send().await.map_err(unreachable)?;
        let status = response.status();
        let body = response.bytes().await.map_err(unreachable)?;
        if status.is_success() {
            return Ok(body.to_vec());
        }
        let code = serde_json::from_slice::<Refusal>(&body)
            .unwrap_or_default()
            .error;
        if status == reqwest::StatusCode::NOT_FOUND && code == UNKNOWN_RUN {
            return Err(RunnerError::Lost);
        }
        let code: String = code.chars().take(60).collect();
        Err(failed(format!(
            "the revenue service answered {} {code}",
            status.as_u16()
        )))
    }

    async fn read<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, RunnerError> {
        serde_json::from_slice(&self.answer(request).await?)
            .map_err(|_| failed("the revenue service gave an answer that is not its own"))
    }

    fn json(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<reqwest::RequestBuilder, RunnerError> {
        let body = serde_json::to_vec(body).map_err(|e| failed(e.to_string()))?;
        Ok(self
            .request(reqwest::Method::POST, path)?
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body))
    }
}

#[async_trait]
impl DbtRunner for ServiceRunner {
    fn configured(&self) -> bool {
        true
    }

    /// Asks for a run that never was: only an answer to the right token calls it unknown, so this
    /// checks the address and the token at once.
    async fn check(&self) -> Result<(), RunnerError> {
        match self.poll(&RunnerHandle("none".to_owned())).await {
            Err(RunnerError::Lost) => Ok(()),
            Ok(_) => Err(failed("the service knows a run that never was")),
            Err(error) => Err(error),
        }
    }

    async fn start(&self, invocation: DbtInvocation) -> Result<RunnerHandle, RunnerError> {
        let request = self.json(
            "/runs",
            &StartBody {
                build_db: &invocation.build_db,
                command: (&invocation.command).into(),
                vars: &invocation.vars,
                timezone: &invocation.timezone,
                settings: &invocation.settings,
            },
        )?;
        let started: Started = self.read(request).await?;
        Ok(RunnerHandle(started.id))
    }

    async fn poll(&self, handle: &RunnerHandle) -> Result<RunnerState, RunnerError> {
        let request = self.request(reqwest::Method::GET, &format!("/runs/{}", handle.0))?;
        Ok(match self.read(request).await? {
            State::Running => RunnerState::Running,
            State::Exited { code } => RunnerState::Exited { code },
        })
    }

    async fn artefacts(&self, handle: &RunnerHandle) -> Result<Artefacts, RunnerError> {
        let file = async |name: &str| {
            let path = format!("/runs/{}/artefacts/{name}", handle.0);
            self.answer(self.request(reqwest::Method::GET, &path)?)
                .await
        };
        Ok(Artefacts {
            manifest: file("manifest.json").await?,
            run_results: file("run_results.json").await?,
        })
    }

    async fn cleanup(&self, handle: &RunnerHandle) -> Result<(), RunnerError> {
        let request = self.request(reqwest::Method::DELETE, &format!("/runs/{}", handle.0))?;
        self.answer(request).await.map(drop)
    }

    async fn stop(&self, build_db: &str) -> Result<(), RunnerError> {
        #[derive(Serialize)]
        struct StopBody<'a> {
            build_db: &'a str,
        }
        // A service that does not answer proves nothing: the error keeps the purge from going on.
        let request = self.json("/stop", &StopBody { build_db })?;
        self.answer(request).await.map(drop)
    }
}
