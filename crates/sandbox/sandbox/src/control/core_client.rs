//! Typed AG6a client. Errors contain status metadata only, never URLs, bodies or tokens.
use crate::fence::EpochCell;
use reqwest::{
    Method, Response, StatusCode,
    header::{AUTHORIZATION, DATE, HeaderValue},
};
use secrecy::{ExposeSecret, SecretString};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{fmt, path::Path, sync::Arc, time::Duration};
use wrapt_runner_pairing::{MachineKey, PROOF_HEADER, sign_proof};
use wrapt_threads_api::internal::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CoreError {
    #[error("stale sandbox generation")]
    StaleGeneration,
    #[error("seat lease moved")]
    LeaseMoved,
    #[error("agent grant revoked")]
    GrantRevoked,
    #[error("credential scrub pending")]
    ScrubPending,
    #[error("pinned plugin harness content was removed")]
    HarnessContentGone,
    /// 409 `runner_owned`: another live control plane holds the profile.
    #[error("runner profile is owned by another control plane")]
    RunnerOwned,
    /// 409 `stale_epoch`: a newer owner holds the profile; the report is dropped.
    #[error("stale runner lease epoch")]
    StaleEpoch,
    /// 409 `runner_identity_changed`: the backend behind the profile is not the recorded one.
    #[error("runner backend identity changed")]
    RunnerIdentityChanged,
    /// 403 `runner_not_bound`: the account is not (or no longer) bound to a profile the call
    /// names (it was adopted by another machine, OV4b). The controller drops that profile.
    #[error("this account is not bound to the runner profile")]
    RunnerNotBound,
    /// 409 `runner_retired`: the profile was unpaired; stop serving it, for good.
    #[error("runner profile was unpaired")]
    RunnerRetired,
    /// 503 `tunnel_unavailable`: the core has no tunnel CA to issue identities with (OV4c D9).
    #[error("the core has no tunnel CA")]
    TunnelUnavailable,
    #[error("core resource not found")]
    NotFound,
    #[error("core POST already completed (HTTP {completed_status})")]
    Replayed { completed_status: u16 },
    #[error("core request failed (HTTP {0})")]
    Http(u16),
    /// 401 `runner_proof_invalid`: Wrapt refused the machine's signed request.
    ///
    /// `clock_offset_secs` is Wrapt's time (the answer's `Date`) minus the time of the clock that
    /// signed the request, so a **negative** value means this machine is **ahead** of Wrapt;
    /// `None` when the answer had no usable `Date`.
    #[error("{}", proof_refused_message(*clock_offset_secs))]
    ProofRefused { clock_offset_secs: Option<i64> },
    #[error("core transport unavailable")]
    Transport,
    #[error("invalid core response (possibly an unknown state)")]
    Decode,
    #[error("invalid core client configuration")]
    Configuration,
}
/// The plain-words message of [`CoreError::ProofRefused`]: no internal names.
fn proof_refused_message(clock_offset_secs: Option<i64>) -> String {
    match clock_offset_secs {
        Some(offset) if offset.abs() > wrapt_runner_pairing::CLOCK_WINDOW_SECS => format!(
            "Wrapt refused this machine's signed request: this machine's clock is about {} {} of Wrapt's, and Wrapt accepts at most 5 minutes. Set this machine's clock (turn on automatic time sync); the runner reconnects by itself.",
            clock_amount(offset.abs()),
            if offset < 0 { "ahead" } else { "behind" },
        ),
        _ => "Wrapt refused this machine's signed request; check that this machine's clock is right (Wrapt accepts at most 5 minutes of difference).".to_owned(),
    }
}
/// `secs` as "N seconds" under two minutes, else "N minutes" (rounded).
fn clock_amount(secs: i64) -> String {
    if secs < 120 {
        format!("{secs} seconds")
    } else {
        format!("{} minutes", (secs + 30) / 60)
    }
}
/// Wrapt's time minus `signed_at` (the clock that signed the request), from an answer's `Date`.
#[must_use]
pub fn clock_offset_from_date(
    date: Option<&HeaderValue>,
    signed_at: std::time::SystemTime,
) -> Option<i64> {
    let date = jiff::fmt::rfc2822::parse(date?.to_str().ok()?).ok()?;
    let ours = match signed_at.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok()?,
        Err(e) => -i64::try_from(e.duration().as_secs()).ok()?,
    };
    Some(date.timestamp().as_second() - ours)
}
impl CoreError {
    pub fn retryable(self) -> bool {
        matches!(
            self,
            Self::Transport
                | Self::ScrubPending
                | Self::ProofRefused { .. }
                | Self::Http(408 | 429 | 500..=599)
        )
    }
}
#[derive(Clone)]
pub struct CoreClient {
    http: reqwest::Client,
    base: String,
    token: SecretString,
    /// The lease epoch of the profile this client reports for (OS4b); the poll client has none.
    epoch: EpochCell,
    /// A paired machine's key: every request then carries a `Wrapt-Runner-Proof` (OV4b D6).
    machine_key: Option<Arc<MachineKey>>,
    /// The clock that signs the proof (injectable so a test can run a machine ahead of Wrapt).
    clock: wrapt_runner_pairing::server::Clock,
}
impl fmt::Debug for CoreClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreClient").finish_non_exhaustive()
    }
}
impl CoreClient {
    pub fn new(base: &str, token: SecretString) -> Result<Self, CoreError> {
        let url = reqwest::Url::parse(base).map_err(|_| CoreError::Configuration)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || token.expose_secret().trim().is_empty()
        {
            return Err(CoreError::Configuration);
        }
        HeaderValue::from_str(&format!("Bearer {}", token.expose_secret()))
            .map_err(|_| CoreError::Configuration)?;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| CoreError::Configuration)?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').into(),
            token,
            epoch: EpochCell::new(),
            machine_key: None,
            clock: Arc::new(|| {
                let now = wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock).as_jiff();
                std::time::UNIX_EPOCH
                    + Duration::from_secs(u64::try_from(now.as_second()).unwrap_or(0))
            }),
        })
    }
    /// A copy whose every request also carries the machine key's proof over the method and the
    /// path and query exactly as sent (the bearer token stays). OV4b D6.
    #[must_use]
    pub fn with_machine_key(mut self, key: Arc<MachineKey>) -> Self {
        self.machine_key = Some(key);
        self
    }
    /// The `Wrapt-Runner-Proof` header for a request to `url`, when this client has a key.
    fn proof(&self, method: &Method, url: &reqwest::Url) -> Option<HeaderValue> {
        let key = self.machine_key.as_ref()?;
        let t = match (self.clock)().duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).ok()?,
            Err(e) => -i64::try_from(e.duration().as_secs()).ok()?,
        };
        let path_and_query = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        HeaderValue::from_str(&sign_proof(key, method.as_str(), &path_and_query, t)).ok()
    }
    /// A copy that signs its proofs with `clock`.
    #[must_use]
    pub fn with_clock(mut self, clock: wrapt_runner_pairing::server::Clock) -> Self {
        self.clock = clock;
        self
    }
    /// A copy that reports under the lease epoch `epoch` holds (OS4b): the worker of a runner
    /// profile reads it into every state report, step report and event batch.
    #[must_use]
    pub fn with_epoch(mut self, epoch: EpochCell) -> Self {
        self.epoch = epoch;
        self
    }
    /// The epoch to stamp on reports, when the profile's lease granted one.
    #[must_use]
    pub fn epoch(&self) -> Option<u64> {
        self.epoch.get()
    }
    /// File takes precedence over the environment. Its contents are never returned in errors.
    pub fn load_token(file: Option<&Path>) -> Result<SecretString, CoreError> {
        let token = match file {
            Some(p) => std::fs::read_to_string(p).map_err(|_| CoreError::Configuration)?,
            None => wrapt_core::legacy_env::var("WRAPT_SANDBOX_CORE_TOKEN")
                .ok_or(CoreError::Configuration)?,
        };
        let token = SecretString::from(token.trim().to_owned());
        if token.expose_secret().is_empty() {
            Err(CoreError::Configuration)
        } else {
            Ok(token)
        }
    }
    fn request(&self, method: Method, path: &str) -> Result<reqwest::RequestBuilder, CoreError> {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.token.expose_secret()))
            .map_err(|_| CoreError::Configuration)?;
        auth.set_sensitive(true);
        let url = reqwest::Url::parse(&format!("{}{}", self.base, paths::full(path)))
            .map_err(|_| CoreError::Configuration)?;
        let proof = self.proof(&method, &url);
        let mut request = self.http.request(method, url).header(AUTHORIZATION, auth);
        if let Some(proof) = proof {
            request = request.header(PROOF_HEADER, proof);
        }
        Ok(request)
    }
    async fn checked(
        &self,
        response: Result<Response, reqwest::Error>,
    ) -> Result<Response, CoreError> {
        let r = response.map_err(|_| CoreError::Transport)?;
        let status = r.status();
        let date = r.headers().get(DATE).cloned();
        // Taken before the body is read: the clock that signs, against Wrapt's `Date`.
        if status.is_success() {
            return Ok(r);
        }
        // ADR-0004's replay problem deliberately has no original response body.
        // Read only status metadata; never retain/log untrusted error detail.
        #[derive(serde::Deserialize)]
        struct Problem {
            code: String,
            completed_status: Option<u16>,
        }
        let problem = r.json::<Problem>().await.ok();
        let code = problem.as_ref().map(|p| p.code.as_str());
        if status == StatusCode::CONFLICT
            && code == Some("conflict")
            && let Some(completed_status) = problem.as_ref().and_then(|p| p.completed_status)
            && (200..300).contains(&completed_status)
        {
            return Err(CoreError::Replayed { completed_status });
        }
        Err(match (status, code) {
            (StatusCode::CONFLICT, Some("stale_generation")) => CoreError::StaleGeneration,
            (StatusCode::CONFLICT, Some("scrub_pending")) => CoreError::ScrubPending,
            (StatusCode::CONFLICT, Some("runner_owned")) => CoreError::RunnerOwned,
            (StatusCode::CONFLICT, Some("stale_epoch")) => CoreError::StaleEpoch,
            (StatusCode::CONFLICT, Some("runner_identity_changed")) => {
                CoreError::RunnerIdentityChanged
            }
            (StatusCode::FORBIDDEN, Some("runner_not_bound")) => CoreError::RunnerNotBound,
            (StatusCode::CONFLICT, Some("runner_retired")) => CoreError::RunnerRetired,
            (StatusCode::GONE, Some("lease_moved")) => CoreError::LeaseMoved,
            (StatusCode::GONE, Some("grant_revoked")) => CoreError::GrantRevoked,
            (StatusCode::GONE, Some("harness_content_gone")) => CoreError::HarnessContentGone,
            (StatusCode::SERVICE_UNAVAILABLE, Some("tunnel_unavailable")) => {
                CoreError::TunnelUnavailable
            }
            (StatusCode::UNAUTHORIZED, Some("runner_proof_invalid")) => CoreError::ProofRefused {
                clock_offset_secs: clock_offset_from_date(date.as_ref(), (self.clock)()),
            },
            (StatusCode::NOT_FOUND, _) => CoreError::NotFound,
            _ => CoreError::Http(status.as_u16()),
        })
    }
    fn get_request(
        &self,
        path: &str,
        query: &impl Serialize,
    ) -> Result<reqwest::RequestBuilder, CoreError> {
        // reqwest's optional query feature is not enabled in this workspace.
        // Serialize contract DTOs, then let Url encode their fields (including cursors).
        let mut url = reqwest::Url::parse(&format!("{}{}", self.base, paths::full(path)))
            .map_err(|_| CoreError::Configuration)?;
        if let serde_json::Value::Object(fields) =
            serde_json::to_value(query).map_err(|_| CoreError::Configuration)?
        {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in fields {
                match value {
                    serde_json::Value::String(v) => {
                        pairs.append_pair(&key, &v);
                    }
                    serde_json::Value::Number(v) => {
                        pairs.append_pair(&key, &v.to_string());
                    }
                    serde_json::Value::Bool(v) => {
                        pairs.append_pair(&key, &v.to_string());
                    }
                    serde_json::Value::Null => {}
                    _ => return Err(CoreError::Configuration),
                }
            }
        }
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.token.expose_secret()))
            .map_err(|_| CoreError::Configuration)?;
        auth.set_sensitive(true);
        let proof = self.proof(&Method::GET, &url);
        let mut request = self.http.get(url).header(AUTHORIZATION, auth);
        if let Some(proof) = proof {
            request = request.header(PROOF_HEADER, proof);
        }
        Ok(request)
    }
    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &impl Serialize,
    ) -> Result<T, CoreError> {
        self.checked(self.get_request(path, query)?.send().await)
            .await?
            .json()
            .await
            .map_err(|_| CoreError::Decode)
    }
    async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
        key: &str,
    ) -> Result<T, CoreError> {
        self.checked(
            self.request(Method::POST, path)?
                .header(IDEMPOTENCY_KEY, key)
                .json(body)
                .send()
                .await,
        )
        .await?
        .json()
        .await
        .map_err(|_| CoreError::Decode)
    }
    /// The legacy poll: the profile `default`, no owner, a 20 s wait.
    pub async fn commands(
        &self,
        after: Option<&str>,
    ) -> Result<Option<CommandsResponse>, CoreError> {
        self.poll(&Poll {
            after,
            runners: &[],
            owner: None,
            wait: Some("20s"),
        })
        .await
    }
    /// The poll of a control plane that serves `runners` as the incarnation `owner` (OS4b).
    /// `RunnerOwned` when any of them is held by another live owner.
    pub async fn poll(&self, poll: &Poll<'_>) -> Result<Option<CommandsResponse>, CoreError> {
        let query = CommandsQuery {
            runner: (!poll.runners.is_empty()).then(|| poll.runners.join(",")),
            owner: poll.owner.map(str::to_owned),
            wait: poll.wait.map(str::to_owned),
            after: poll.after.map(str::to_owned),
        };
        let r = self
            .checked(self.get_request(paths::COMMANDS, &query)?.send().await)
            .await?;
        if r.status() == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        r.json().await.map(Some).map_err(|_| CoreError::Decode)
    }
    /// Tells the core what backs the profile `name` (kind, capabilities, backend identity).
    /// `owner` keeps the idempotency key of one process incarnation apart from the next.
    pub async fn announce(
        &self,
        name: &str,
        owner: &str,
        body: &RunnerAnnounce,
    ) -> Result<RunnerProfileView, CoreError> {
        let path = format!("{}:announce", runner_path(name));
        let key = body_key("ann", &path, &(owner, body))?;
        self.post(&path, body, &key).await
    }
    /// [`announce`](Self::announce) of the identity the core recorded before a rebind (OV3, plan
    /// D6): its own idempotency key, so it is never mistaken for the announce of the new
    /// identity, whatever either body says.
    pub async fn announce_previous(
        &self,
        name: &str,
        owner: &str,
        body: &RunnerAnnounce,
    ) -> Result<RunnerProfileView, CoreError> {
        let path = format!("{}:announce", runner_path(name));
        let key = body_key("annp", &path, &(owner, body))?;
        self.post(&path, body, &key).await
    }
    /// `POST /sandbox/runners/{name}:rebind` (OV3): moves the managed local runner's recorded
    /// identity to its key identity. Only the lease holder `owner` (the body's `incarnation`)
    /// may; the core answers `409 runner_identity_changed` to everything else.
    pub async fn rebind(
        &self,
        name: &str,
        owner: &str,
        from: &str,
        to: &str,
    ) -> Result<RunnerProfileView, CoreError> {
        let path = format!("{}:rebind", runner_path(name));
        let body = RunnerRebind {
            from: from.to_owned(),
            to: to.to_owned(),
            incarnation: owner.to_owned(),
        };
        let key = body_key("reb", &path, &body)?;
        self.post(&path, &body, &key).await
    }
    /// `POST /sandbox/runners/{name}:release`: asks for the lease of an earlier owner that has
    /// ended (see [`crate::runner::calls`]). A core of before this route answers an error.
    pub async fn release(
        &self,
        name: &str,
        body: &RunnerRelease,
    ) -> Result<RunnerReleased, CoreError> {
        let path = format!("{}:release", runner_path(name));
        // Each request is one of its own: the same one gets another answer when the lease has run out.
        let key = format!("rel-{}", uuid::Uuid::now_v7().simple());
        self.post(&path, body, &key).await
    }
    /// The profile `name` as the core records it, with its lease epoch.
    pub async fn runner(&self, name: &str) -> Result<RunnerProfileView, CoreError> {
        self.get(&runner_path(name), &()).await
    }
    /// The value of the secret `store:{secret}` of the profile `profile` (OS4b-4). `owner` is the
    /// incarnation id the later poll uses, so a restart of the owning process is served; the route
    /// never takes the lease. Errors carry a status only (`NotFound` when the profile does not
    /// reference it, `RunnerOwned` while another live owner holds it, `Http(403)` for a refused
    /// account); the body is never read into an error or a log.
    pub async fn runner_secret(
        &self,
        profile: &str,
        secret: &str,
        owner: Option<&str>,
    ) -> Result<SecretString, CoreError> {
        let delivery: RunnerSecretDelivery = self
            .get(
                &paths::runner_secret(profile, secret),
                &RunnerSecretQuery {
                    owner: owner.map(str::to_owned),
                },
            )
            .await?;
        Ok(SecretString::from(delivery.value.expose().to_owned()))
    }
    pub async fn sandbox(&self, id: &str) -> Result<SandboxCommand, CoreError> {
        self.get(&paths::sandbox(id), &()).await
    }
    pub async fn binding(&self, id: &str) -> Result<ThreadBinding, CoreError> {
        self.get(&paths::binding(id), &()).await
    }
    /// Forward bindings verbatim, including fields added by newer cores.
    pub async fn raw_binding(&self, id: &str) -> Result<serde_json::Value, CoreError> {
        self.get(&paths::binding(id), &()).await
    }
    pub async fn report_state(&self, id: &str, r: &StateReport) -> Result<StateAck, CoreError> {
        self.post(
            &paths::state(id),
            r,
            &format!(
                "{id}{}-g{}-{}-a{}-{}",
                r.epoch.map(|e| format!("-e{e}")).unwrap_or_default(),
                r.generation,
                r.transition.as_str(),
                r.attempt,
                r.state.as_str()
            ),
        )
        .await
    }
    pub async fn report_steps(&self, id: &str, r: &StepReport) -> Result<StepAck, CoreError> {
        let path = paths::steps(id);
        self.post(&path, r, &body_key("steps", &path, r)?).await
    }
    pub async fn repo_config(&self, id: &str, r: &RepoConfig) -> Result<RepoConfigAck, CoreError> {
        let path = paths::repo_config(id);
        self.post(&path, r, &body_key("repo", &path, r)?).await
    }
    pub async fn seat(&self, id: &str, q: &SeatQuery) -> Result<SeatDelivery, CoreError> {
        self.get(&paths::seat(id), q).await
    }
    pub async fn credentials(
        &self,
        id: &str,
        generation: u64,
    ) -> Result<SandboxCredentials, CoreError> {
        self.get(&paths::credentials(id), &CredentialsQuery { generation })
            .await
    }
    /// The files of one pinned library skill version (ADR-0094). Never log the answer.
    pub async fn skill(
        &self,
        id: &str,
        name: &str,
        version: i32,
        generation: u64,
    ) -> Result<SandboxSkill, CoreError> {
        self.get(
            &paths::skill(id, name, version),
            &SkillQuery {
                generation,
                plugin: None,
                plugin_version: None,
            },
        )
        .await
    }
    /// The files of one skill of a plugin harness the thread pinned (PL6). Never log the answer.
    pub async fn harness_skill(
        &self,
        id: &str,
        plugin: &str,
        plugin_version: &str,
        name: &str,
        generation: u64,
    ) -> Result<SandboxHarnessSkill, CoreError> {
        self.get(
            &paths::harness_skill(id, plugin, plugin_version, name),
            &SkillQuery {
                generation,
                plugin: None,
                plugin_version: None,
            },
        )
        .await
    }
    /// The caller retains the source generation/fence and supplies the relay write-back id.
    pub async fn write_back(
        &self,
        credential: &str,
        r: &WriteBack,
        key: &str,
    ) -> Result<WriteBackAck, CoreError> {
        self.post(&paths::write_back(credential), r, key).await
    }
    pub async fn driver_commands(
        &self,
        id: &str,
        generation: u64,
        after: u64,
    ) -> Result<Option<DriverCommandsResponse>, CoreError> {
        let r = self
            .checked(
                self.get_request(
                    &paths::driver_commands(id),
                    &DriverCommandsQuery {
                        generation,
                        after,
                        wait: Some("20s".into()),
                    },
                )?
                .send()
                .await,
            )
            .await?;
        if r.status() == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        r.json().await.map(Some).map_err(|_| CoreError::Decode)
    }
    pub async fn ack_driver_command(
        &self,
        id: &str,
        seq: u64,
        r: &DriverCommandAck,
    ) -> Result<(), CoreError> {
        self.checked(
            self.request(Method::POST, &paths::driver_command_ack(id, seq))?
                .header(
                    IDEMPOTENCY_KEY,
                    format!("{id}-g{}-cmd-{seq}-ack", r.generation),
                )
                .json(r)
                .send()
                .await,
        )
        .await?;
        Ok(())
    }
    pub async fn events(&self, id: &str, r: &EventBatch) -> Result<EventBatchAck, CoreError> {
        let path = paths::events(id);
        self.post(&path, r, &body_key("ev", &path, r)?).await
    }
    pub async fn limits(&self, id: &str, r: &LimitReport) -> Result<LimitAck, CoreError> {
        let path = paths::limits(id);
        self.post(&path, r, &body_key("limit", &path, r)?).await
    }
    pub async fn archive_part(
        &self,
        id: &str,
        part: &SessionArchivePart,
    ) -> Result<SessionArchivePartAck, CoreError> {
        self.post(
            &paths::session_archive(id),
            part,
            &format!("ar-{}-{}", part.archive_id, part.part),
        )
        .await
    }
    pub async fn session_archive(
        &self,
        id: &str,
        session_id: &str,
    ) -> Result<SessionArchive, CoreError> {
        self.get(
            &paths::session_archive(id),
            &SessionArchiveQuery {
                session_id: session_id.into(),
            },
        )
        .await
    }
    /// The client key and certificate of a sandbox's tunnel, issued by the core's tunnel CA for
    /// `(sandbox, its thread, machine)` (OV4c D9). The response holds a private key, so the core
    /// never lets the idempotency layer keep it; issuing is repeatable, so every attempt carries
    /// a **new random** `Idempotency-Key` (never [`body_key`], which repeats), and a `409
    /// conflict` with a 2xx `completed_status` (the answer of a completed call was lost) is
    /// asked again with another key, never taken for success. At most [`TUNNEL_ATTEMPTS`]
    /// attempts; then the last `Replayed` is the error.
    ///
    /// # Errors
    /// [`CoreError::TunnelUnavailable`] when the core has no tunnel CA; [`CoreError::Replayed`]
    /// when every attempt was a replay; the other core errors as for any call.
    pub async fn tunnel_identity(
        &self,
        sandbox: &str,
        machine: &str,
    ) -> Result<TunnelIdentityResponse, CoreError> {
        let body = TunnelIdentityRequest {
            sandbox: sandbox.to_owned(),
            machine: machine.to_owned(),
        };
        let mut last = CoreError::Transport;
        for _ in 0..TUNNEL_ATTEMPTS {
            let key = format!("tun-{}", uuid::Uuid::now_v7().simple());
            match self
                .post::<TunnelIdentityResponse>(paths::TUNNEL_IDENTITIES, &body, &key)
                .await
            {
                Err(replayed @ CoreError::Replayed { .. }) => last = replayed,
                other => return other,
            }
        }
        Err(last)
    }
    /// Console's public-key response is outside the Threads DTO package. No secret is read.
    pub async fn ssh_ca(&self) -> Result<Option<String>, CoreError> {
        #[derive(serde::Deserialize)]
        struct SshCaResponse {
            public_key: String,
        }
        match self.get::<SshCaResponse>("/console/ssh-ca", &()).await {
            Ok(ca) => Ok(Some(ca.public_key)),
            Err(CoreError::Http(403 | 503)) => {
                tracing::warn!("SSH user CA unavailable; continuing without it");
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}
fn runner_path(name: &str) -> String {
    paths::RUNNER.replace("{name}", name)
}
/// One `GET /sandbox/commands` call (OS4b).
#[derive(Clone, Copy, Debug)]
pub struct Poll<'a> {
    /// The cursor of the previous answer.
    pub after: Option<&'a str>,
    /// The profiles served; empty is the legacy shape (`default`).
    pub runners: &'a [String],
    /// This process incarnation's id; absent is the legacy, unfenced mode.
    pub owner: Option<&'a str>,
    /// How long the core may hold the request, `20s`; absent answers at once.
    pub wait: Option<&'a str>,
}
/// How often [`CoreClient::tunnel_identity`] asks again after a replayed answer.
pub const TUNNEL_ATTEMPTS: u32 = 3;
/// The core accepts an `Idempotency-Key` of 1 to 64 visible ASCII characters (wrapt-http).
const MAX_KEY_LEN: usize = 64;
/// `<prefix>-<SHA-256 of the route and the body, hex>`, with the digest cut so the key fits
/// [`MAX_KEY_LEN`] (at least 128 bits of it remain). The core scopes keys by principal, and every
/// sandbox reports as the control plane's one service account, so the route (which names the
/// sandbox) is part of the digest: identical reports from two sandboxes never share a key.
pub fn body_key(prefix: &str, path: &str, body: &impl Serialize) -> Result<String, CoreError> {
    let bytes = serde_json::to_vec(body).map_err(|_| CoreError::Configuration)?;
    let mut hash = Sha256::new();
    hash.update(path.as_bytes());
    hash.update([0]);
    hash.update(&bytes);
    let digest = format!("{:x}", hash.finalize());
    let keep = MAX_KEY_LEN
        .checked_sub(prefix.len() + 1)
        .filter(|keep| *keep >= 32)
        .ok_or(CoreError::Configuration)?;
    Ok(format!("{prefix}-{}", &digest[..keep.min(digest.len())]))
}
