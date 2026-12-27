use super::{
    super::{
        core_client::{CoreClient, CoreError},
        worker::backoff,
    },
    runtime::Output,
};
use serde_json::json;
use std::{future::Future, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, sleep, timeout_at},
};
use uuid::Uuid;
use wrapt_threads_api::{CommandOutcome, internal::*};

#[derive(Clone)]
pub(super) struct Requests {
    pub core: CoreClient,
    pub sandbox: String,
    pub output: mpsc::Sender<Output>,
}

/// Every retry reuses the same immutable DTO (and therefore the same idempotency key).
pub(super) async fn retry<T, F, Fut>(mut call: F) -> Result<T, CoreError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, CoreError>>,
{
    for attempt in 1..=5 {
        match call().await {
            Err(error) if error.retryable() && error != CoreError::ScrubPending && attempt < 5 => {
                sleep(backoff(attempt)).await;
            }
            result => return result,
        }
    }
    Err(CoreError::Transport)
}

pub(super) fn completed<T>(result: &Result<T, CoreError>) -> bool {
    result.is_ok() || matches!(result, Err(CoreError::Replayed { .. }))
}

impl Requests {
    pub async fn push(&self, message: Output) {
        let _ = self.output.send(message).await;
    }
    pub async fn refresh(&self, force: bool) {
        if let Ok(binding) = retry(|| self.core.raw_binding(&self.sandbox)).await {
            self.push(Output::Binding { binding, force }).await;
        }
    }
    pub async fn stale(&self, generation: u64) {
        if let Ok(view) = retry(|| self.core.sandbox(&self.sandbox)).await
            && view.generation != generation
        {
            self.refresh(true).await;
        }
    }
    pub async fn refresh_periodically(self) {
        loop {
            sleep(Duration::from_secs(30)).await;
            self.refresh(false).await;
        }
    }
    pub async fn poll_commands(self, mut generation: watch::Receiver<u64>) {
        let mut after = 0;
        let mut last_generation = *generation.borrow();
        loop {
            let current = *generation.borrow_and_update();
            if current != last_generation {
                after = 0;
                last_generation = current;
            }
            let result = tokio::select! {biased;
                changed=generation.changed()=>{if changed.is_err(){return;}continue;}
                result=retry(||self.core.driver_commands(&self.sandbox,current,after))=>result,
            };
            match result {
                Ok(Some(response)) if !response.commands.is_empty() => {
                    after = response
                        .commands
                        .iter()
                        .map(|c| c.seq)
                        .max()
                        .unwrap_or(after)
                        .max(after);
                    let refresh = response.commands.iter().any(|c| {
                        matches!(
                            c.body,
                            DriverCommandBody::RestartDriver { .. }
                                | DriverCommandBody::SwitchDriver { .. }
                                | DriverCommandBody::SetPermissionMode { .. }
                                | DriverCommandBody::SetModel { .. }
                        )
                    });
                    self.push(Output::Commands {
                        generation: current,
                        commands: response.commands,
                    })
                    .await;
                    if refresh {
                        self.refresh(true).await;
                    }
                    continue;
                }
                Err(CoreError::StaleGeneration) => self.stale(current).await,
                _ => {}
            }
            // Real core calls wait 20s. Also yield for a core that immediately
            // answers empty/error, without creating a busy poll loop.
            tokio::select! {
                changed=generation.changed()=>if changed.is_err(){return;},
                ()=sleep(Duration::from_millis(250))=>{},
            }
        }
    }
    pub async fn ack(
        &self,
        seq: u64,
        generation: u64,
        outcome: CommandOutcome,
        detail: Option<String>,
    ) {
        let report = DriverCommandAck {
            generation,
            outcome,
            detail,
        };
        if retry(|| self.core.ack_driver_command(&self.sandbox, seq, &report)).await
            == Err(CoreError::StaleGeneration)
        {
            self.stale(generation).await;
        }
    }
    pub async fn steps(&self, mut report: StepReport) {
        // The guest knows nothing of leases: the controller's epoch goes on what it forwards.
        report.epoch = self.core.epoch();
        if matches!(
            retry(|| self.core.report_steps(&self.sandbox, &report)).await,
            Err(CoreError::StaleGeneration | CoreError::StaleEpoch)
        ) {
            self.stale(report.generation).await;
        }
    }
    pub async fn repo_config(&self, report: RepoConfig) {
        let _ = retry(|| self.core.repo_config(&self.sandbox, &report)).await;
    }
    pub async fn limits(&self, report: LimitReport) {
        // In particular, lease_moved is terminal: it must never cool a new seat.
        let _ = retry(|| self.core.limits(&self.sandbox, &report)).await;
    }
    pub async fn seat(&self, generation: u64, fence: u64) {
        let query = SeatQuery { generation, fence };
        let deadline = Instant::now() + Duration::from_secs(120);
        let error = loop {
            let result =
                timeout_at(deadline, retry(|| self.core.seat(&self.sandbox, &query))).await;
            match result {
                Ok(Ok(delivery)) => {
                    self.push(Output::Message(json!({"t":"seat","delivery":delivery})))
                        .await;
                    return;
                }
                Ok(Err(CoreError::ScrubPending))
                    if Instant::now() + Duration::from_secs(5) < deadline =>
                {
                    sleep(Duration::from_secs(5)).await;
                }
                Ok(Err(CoreError::ScrubPending)) => {
                    sleep(deadline.saturating_duration_since(Instant::now())).await;
                    break CoreError::ScrubPending;
                }
                Ok(Err(error)) => break error,
                Err(_) => break CoreError::ScrubPending,
            }
        };
        let reason = match error {
            CoreError::ScrubPending => "scrub_pending",
            CoreError::LeaseMoved | CoreError::Http(410) => "lease_moved",
            _ => "none",
        };
        self.push(Output::Message(
            json!({"t":"seat_unavailable","reason":reason}),
        ))
        .await;
        if reason == "lease_moved" {
            self.refresh(true).await;
        }
    }
    pub async fn credentials(&self, generation: u64, request: Option<u64>) {
        let mut message = match retry(|| self.core.credentials(&self.sandbox, generation)).await {
            Ok(delivery) => {
                let mut message = json!({
                    "t":"credentials",
                    "agent":delivery.agent,
                    "github":delivery.github,
                    "github_denied":delivery.github_denied,
                });
                // What the thread's harnesses declare (ADR-0121 P6): the guest fills the variables.
                if !delivery.credentials.is_empty() {
                    message["credentials"] = json!(delivery.credentials);
                }
                // D3: forwarded only when listed, so the message is unchanged otherwise.
                if !delivery.github_public_read_only.is_empty() {
                    message["github_public_read_only"] = json!(delivery.github_public_read_only);
                }
                message
            }
            Err(error) => {
                let reason = match error {
                    CoreError::StaleGeneration => "stale_generation",
                    CoreError::GrantRevoked => "grant_revoked",
                    CoreError::NotFound => "unknown",
                    _ => "unavailable",
                };
                json!({"t":"credentials_unavailable","reason":reason})
            }
        };
        // The guest tells replies apart by this number; an older guest never sends one.
        if let Some(request) = request {
            message["request"] = json!(request);
        }
        self.push(Output::Credentials {
            generation,
            message,
        })
        .await;
    }
    pub async fn skill(
        &self,
        generation: u64,
        name: String,
        version: i32,
        plugin: Option<String>,
        plugin_version: Option<String>,
    ) {
        match (plugin, plugin_version) {
            (None, None) => self.library_skill(generation, name, version).await,
            (Some(plugin), Some(plugin_version)) => {
                self.harness_skill(generation, name, plugin, plugin_version)
                    .await;
            }
            // A plugin without a version, or a version without a plugin, is not a request.
            (plugin, plugin_version) => {
                let message = json!({
                    "t":"skill_unavailable","name":name,"version":version,
                    "plugin":plugin,"plugin_version":plugin_version,"reason":"unknown"
                });
                self.push(Output::Skill {
                    generation,
                    message,
                })
                .await;
            }
        }
    }
    async fn library_skill(&self, generation: u64, name: String, version: i32) {
        let result = if valid_skill_name(&name) {
            retry(|| self.core.skill(&self.sandbox, &name, version, generation)).await
        } else {
            // The name is guest-supplied: never let it shape a control-plane URL.
            Err(CoreError::NotFound)
        };
        let message = match result {
            Ok(skill) => json!({
                "t":"skill",
                "name":skill.name,
                "version":skill.version,
                "digest":skill.digest,
                "files":skill.files,
            }),
            Err(error) => {
                let reason = match error {
                    CoreError::StaleGeneration => "stale_generation",
                    CoreError::NotFound => "unknown",
                    _ => "unavailable",
                };
                json!({"t":"skill_unavailable","name":name,"version":version,"reason":reason})
            }
        };
        self.push(Output::Skill {
            generation,
            message,
        })
        .await;
    }
    async fn harness_skill(
        &self,
        generation: u64,
        name: String,
        plugin: String,
        plugin_version: String,
    ) {
        let result = if valid_skill_name(&name)
            && valid_skill_name(&plugin)
            && valid_plugin_version(&plugin_version)
        {
            retry(|| {
                self.core
                    .harness_skill(&self.sandbox, &plugin, &plugin_version, &name, generation)
            })
            .await
        } else {
            // All three are guest-supplied: never let them shape a control-plane URL.
            Err(CoreError::NotFound)
        };
        let message = match result {
            Ok(skill) => json!({
                "t":"skill",
                "plugin":skill.plugin,
                "plugin_version":skill.plugin_version,
                "name":skill.name,
                "digest":skill.digest,
                "files":skill.files,
            }),
            Err(error) => {
                let reason = match error {
                    CoreError::StaleGeneration => "stale_generation",
                    CoreError::NotFound => "unknown",
                    CoreError::HarnessContentGone => "harness_content_gone",
                    _ => "unavailable",
                };
                json!({
                    "t":"skill_unavailable","name":name,"plugin":plugin,
                    "plugin_version":plugin_version,"reason":reason
                })
            }
        };
        self.push(Output::Skill {
            generation,
            message,
        })
        .await;
    }
    pub async fn write_back(
        &self,
        id: Uuid,
        credential: String,
        generation: u64,
        fence: u64,
        content: SeatSecret,
        login_revision: Option<u64>,
    ) {
        let report = WriteBack {
            sandbox: self.sandbox.clone(),
            generation,
            fence,
            content,
            login_revision,
        };
        let key = format!("wb-{id}");
        let result = match retry(|| self.core.write_back(&credential, &report, &key)).await {
            Ok(ack) if !ack.stored => "unchanged",
            Ok(_) | Err(CoreError::Replayed { .. }) => "stored",
            Err(CoreError::LeaseMoved | CoreError::Http(410)) => "lease_moved",
            Err(_) => "failed",
        };
        self.push(Output::Message(
            json!({"t":"write_back_ack","id":id,"result":result}),
        ))
        .await;
    }
}

/// A plugin version: semver characters, 1 to 64, no `..`.
fn valid_plugin_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && !version.contains("..")
        && version.as_bytes()[0].is_ascii_alphanumeric()
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
}

/// The library's skill name rule `^[a-z0-9]+(-[a-z0-9]+)*$`, at most 64 characters.
fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}
