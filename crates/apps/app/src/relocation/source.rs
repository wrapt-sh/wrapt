//! The source's side of a move, driven from the app (OV4f Group E, plan D2, D3, D10, D11, D15):
//! connect, start (the freeze, the export, the upload, the restore and its verification, the
//! links), Retry, Cancel and the switch.
//!
//! One background task runs the steps of an attempt in the process that serves; every state
//! change goes through `wrapt_relocation::source::Attempts` (so the transitions are the pure
//! functions of `state.rs`), each running step watches a cancellation token, and an attempt
//! found in a running step when the server starts is `failed{<step>, interrupted}`. The admin
//! routes in `http/admin/move_source.rs` call the functions here.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::migrate::MigrationPlan;
use wrapt_relocation::RelocationError;
use wrapt_relocation::client::{
    ClientError, HelloParams, ProtocolClient, Reply, Retry, connect_checked, is_home_network_host,
    parse_target,
};
use wrapt_relocation::crypto::{Fingerprint, SessionKeys, SetupCode, hex_decode, wrap_dk};
use wrapt_relocation::export::{ByteSource, ExportEnv, bundle_part_key, bundle_prefix};
use wrapt_relocation::freeze::{FreezeOptions, Freezer};
use wrapt_relocation::moved::{CommitOutcome, MovedTuning, send_commit};
use wrapt_relocation::source::{
    AttemptRow, Attempts, CreateError, EventRow, MovedMarker, NewDraft, plus_hours, write_any,
};
use wrapt_relocation::target::{PartStore, ReexecReason};
use wrapt_relocation::wire::{part_path, receive_path};
use wrapt_relocation_api::protocol::{
    BeginBundleRequestV1, BeginBundleResponseV1, DiscardRequestV1, DiscardThen,
    FEATURE_RUNNER_LINKS, FinishBundleRequestV1, LinkV1, ReceiveStatusV1, TargetFactsV1,
};
use wrapt_relocation_api::{AttemptState, BucketEntry, Mode, ReceiveState, Step, Via};

use super::checks::CheckError;
use super::export::AppExportEnv;
use super::storage::move_bucket;
use super::target::ObjectPartStore;
use crate::Platform;

/// The pace of the source's steps: production values by default, shortened by tests.
#[derive(Debug, Clone)]
pub struct SourceTuning {
    /// How often the target is asked how the restore goes (2 s).
    pub restore_poll: Duration,
    /// How a single request to the target is retried before the step resumes.
    pub upload_retry: Retry,
    /// How many times an upload resumes after a transport error (5).
    pub resumes: u32,
    /// The wait between resumes.
    pub resume_wait: Duration,
    /// The hours a link must still be valid at the switch (12).
    pub link_headroom_hours: i64,
    /// The freeze's own options (the timeout comes from `[relocation] freeze_timeout_s`).
    pub freeze: Option<FreezeOptions>,
    /// The pace of the moved server's commit retries and fallback timer.
    pub moved: MovedTuning,
    /// A seam for tests: changes the export's request (a wrong key value) before it runs.
    pub export_adjust: Option<ExportAdjust>,
}

/// A change to the export's request, for fault injection in tests.
#[derive(Clone)]
pub struct ExportAdjust(
    pub Arc<dyn for<'a> Fn(&mut wrapt_relocation::export::ExportRequest<'a>) + Send + Sync>,
);

impl std::fmt::Debug for ExportAdjust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExportAdjust")
    }
}

impl Default for SourceTuning {
    fn default() -> Self {
        Self {
            restore_poll: Duration::from_secs(2),
            upload_retry: Retry::default(),
            resumes: 5,
            resume_wait: Duration::from_secs(1),
            link_headroom_hours: 12,
            freeze: None,
            moved: MovedTuning::default(),
            export_adjust: None,
        }
    }
}

/// What the driver reads from the composed app (set once at the end of the build).
pub struct MoveEnv {
    /// Every schema of the plan: those that exist (but `relocation`) are dumped.
    pub plan_schemas: Vec<String>,
    /// The highest embedded migration version of each schema.
    pub embedded_max: BTreeMap<String, i64>,
    /// The migrator credentials, for `pg_dump`.
    pub migrator_url: Secret,
}

impl std::fmt::Debug for MoveEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MoveEnv")
            .field("schemas", &self.plan_schemas.len())
            .finish_non_exhaustive()
    }
}

impl MoveEnv {
    /// The environment of `plan` and the migrator credentials.
    #[must_use]
    pub fn of(plan: &MigrationPlan, migrator_url: &Secret) -> Self {
        Self {
            plan_schemas: plan
                .specs()
                .iter()
                .map(|s| s.schema().name().to_owned())
                .collect(),
            embedded_max: super::target::embedded_max(plan),
            migrator_url: Secret::new(migrator_url.expose().to_owned()),
        }
    }
}

type Progress = Arc<Mutex<Option<(u64, u64)>>>;

struct Run {
    token: CancellationToken,
    progress: Progress,
    handle: Option<JoinHandle<()>>,
}

/// The steps running in this process: one per attempt, each with its cancellation token and the
/// byte progress the page shows.
#[derive(Clone, Default)]
pub struct Runs(Arc<Mutex<HashMap<Uuid, Run>>>);

impl std::fmt::Debug for Runs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runs").finish_non_exhaustive()
    }
}

impl Runs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Run>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin(&self, id: Uuid) -> (CancellationToken, Progress) {
        let token = CancellationToken::new();
        let progress: Progress = Arc::new(Mutex::new(None));
        if let Some(old) = self.lock().insert(
            id,
            Run {
                token: token.clone(),
                progress: progress.clone(),
                handle: None,
            },
        ) {
            old.token.cancel();
        }
        (token, progress)
    }

    fn attach(&self, id: Uuid, handle: JoinHandle<()>) {
        if let Some(run) = self.lock().get_mut(&id) {
            run.handle = Some(handle);
        }
    }

    fn end(&self, id: Uuid, progress: &Progress) {
        let mut all = self.lock();
        if all
            .get(&id)
            .is_some_and(|run| Arc::ptr_eq(&run.progress, progress))
        {
            all.remove(&id);
        }
    }

    /// The byte progress of the running step of `id`.
    #[must_use]
    pub fn progress(&self, id: Uuid) -> Option<(u64, u64)> {
        let progress = self.lock().get(&id)?.progress.clone();
        *progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a step of `id` runs in this process.
    #[must_use]
    pub fn running(&self, id: Uuid) -> bool {
        self.lock().contains_key(&id)
    }

    /// Stops the step of `id` in this process without touching the database: what a restart does
    /// to a running step (tests use it to simulate one).
    pub async fn stop(&self, id: Uuid) {
        self.cancel(id).await;
    }

    /// Cancels the step of `id` and waits for it to stop.
    async fn cancel(&self, id: Uuid) {
        let (token, handle) = {
            let mut all = self.lock();
            match all.get_mut(&id) {
                Some(run) => (Some(run.token.clone()), run.handle.take()),
                None => (None, None),
            }
        };
        if let Some(token) = token {
            token.cancel();
        }
        if let Some(handle) = handle {
            let _ = tokio::time::timeout(Duration::from_secs(60), handle).await;
        }
        self.lock().remove(&id);
    }
}

/// Why a move action was refused.
#[derive(Debug)]
pub enum MoveError {
    /// The action does not fit the attempt's state (`state` is the state it is in, or `none`).
    WrongState(String),
    /// A 409 with a stable reason.
    Conflict {
        /// The reason code.
        reason: String,
        /// A sentence for the administrator.
        detail: String,
    },
    /// A malformed request (422).
    Invalid(String),
    /// An address that cannot be used for what was asked (422 `move_address_invalid`).
    AddressInvalid(String),
    /// Something failed that the administrator cannot fix by retrying differently (503).
    Unavailable(String),
}

impl MoveError {
    fn conflict(reason: &str, detail: &str) -> Self {
        Self::Conflict {
            reason: reason.to_owned(),
            detail: detail.to_owned(),
        }
    }
}

impl From<RelocationError> for MoveError {
    fn from(error: RelocationError) -> Self {
        match error {
            RelocationError::Refused(refusal) => Self::WrongState(refusal.from.to_owned()),
            other => {
                tracing::warn!(error = %other, "a move action failed");
                Self::Unavailable("the move could not be recorded".to_owned())
            }
        }
    }
}

impl From<CheckError> for MoveError {
    fn from(error: CheckError) -> Self {
        match error {
            CheckError::NotDraft => Self::WrongState("none".to_owned()),
            CheckError::NoTarget => Self::conflict("no_target", "The new server is not connected."),
            CheckError::SealKey(message) => Self::conflict("seal_key_missing", &message),
            other => {
                tracing::warn!(error = %other, "a move check failed");
                Self::Unavailable("a check could not run".to_owned())
            }
        }
    }
}

/// An attempt with everything the page shows.
#[derive(Debug, Clone)]
pub struct AttemptData {
    /// The row.
    pub row: AttemptRow,
    /// The step log.
    pub events: Vec<EventRow>,
    /// The byte progress of the running step.
    pub progress: Option<(u64, u64)>,
    /// The earliest expiry of the issued links.
    pub links_valid_until: Option<wrapt_core::time::Timestamp>,
    /// The administrator who started it, with their name.
    pub started_by: Option<(Uuid, String)>,
    /// The server Wrapt created for its target (OV4g), when it did.
    pub server: Option<wrapt_relocation::servers::store::ServerRow>,
}

/// What `GET /admin/move` answers.
#[derive(Debug, Clone)]
pub struct MoveData {
    /// The instance mode.
    pub mode: Mode,
    /// The attempt, if one is shown.
    pub attempt: Option<AttemptData>,
    /// The marker of the move, once moved.
    pub moved: Option<MovedMarker>,
    /// This computer's release.
    pub source_release: String,
    /// The wait for a computer to dial, while one is worth showing (OV4g, the way back).
    pub awaiting: Option<super::reverse::AwaitData>,
}

/// A link with the person's name.
#[derive(Debug, Clone)]
pub struct NamedLink {
    /// The person.
    pub user_id: Uuid,
    /// Their name.
    pub name: String,
    /// Their email.
    pub email: String,
    /// The link.
    pub url: String,
    /// When it stops working.
    pub valid_until: wrapt_core::time::Timestamp,
}

/// The host (and port) of an origin: the audit log's content gate refuses a URL, and the host is
/// what says where Wrapt moved.
fn origin_host(origin: &str) -> String {
    url::Url::parse(origin)
        .ok()
        .and_then(|url| {
            url.host_str().map(|host| match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            })
        })
        .unwrap_or_default()
}

fn set_progress(progress: &Progress, done: u64, total: u64) {
    *progress.lock().unwrap_or_else(PoisonError::into_inner) = Some((done.min(total), total));
}

impl Platform {
    /// The attempt repository of this process.
    #[must_use]
    pub fn move_attempts(&self) -> Attempts {
        let sealer = self
            .relocation
            .seal_key_required(&self.env_name)
            .map(wrapt_relocation::crypto::Sealer::new)
            .map_err(|e| e.to_string());
        Attempts::new(self.db.clone(), self.clock.clone(), sealer)
    }

    fn move_env_ref(&self) -> Result<&MoveEnv, MoveError> {
        self.move_env
            .get()
            .ok_or_else(|| MoveError::Unavailable("the move is not available here".to_owned()))
    }

    /// The freezer of this process.
    ///
    /// # Errors
    /// [`MoveError::Unavailable`] when the jobs are not bound.
    pub fn move_freezer(&self) -> Result<Freezer, MoveError> {
        let jobs = self
            .late_jobs
            .get()
            .ok_or_else(|| MoveError::Unavailable("the jobs are not available".to_owned()))?;
        let hooks = Arc::new(super::AppFreezeHooks::new(self, jobs));
        let options = self.move_hooks.tuning.freeze.clone().unwrap_or_else(|| {
            FreezeOptions::new(Duration::from_secs(self.relocation.freeze_timeout_s))
        });
        Ok(Freezer::new(
            self.db.clone(),
            self.clock.clone(),
            self.mode.clone(),
            hooks,
            options,
        ))
    }

    /// Writes an audit row (ids and codes only); a failure is logged, never returned.
    pub async fn move_audit_public(&self, action: &str, details: serde_json::Value) {
        self.move_audit(action, details).await;
    }

    pub(crate) async fn move_audit(&self, action: &str, details: serde_json::Value) {
        let cx = Ctx::system("relocation.source", self.clock.clone());
        let result = async {
            let mut tx = wrapt_db::Tx::begin(&self.db, wrapt_events::AUDIT_SCHEMA, &cx).await?;
            let mut draft = wrapt_events::AuditDraft::new(
                wrapt_events::AuditCategory::Security,
                action,
                wrapt_events::AuditOutcome::Success,
            )
            .details(details);
            draft.request_id = Some(cx.request_id());
            wrapt_events::audit::record(&mut tx, draft).await?;
            tx.commit().await?;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, action, "move: the audit row could not be written");
        }
    }

    // ------------------------------------------------------------------ the view

    /// What `GET /admin/move` shows; `attempt` names one to show even when it is over.
    ///
    /// # Errors
    /// [`MoveError::Unavailable`].
    pub async fn move_data(&self, attempt: Option<Uuid>) -> Result<MoveData, MoveError> {
        let attempts = self.move_attempts();
        let _ = self.mode.refresh().await;
        let row = match attempt {
            Some(id) => attempts.get(id).await?,
            None => attempts.current().await?,
        };
        let marker = attempts.marker().await?;
        let attempt = match row {
            Some(row) => {
                let events = attempts.events(row.id).await?;
                let links_valid_until = if matches!(row.state, AttemptState::Ready) {
                    attempts
                        .link_expiries(row.id)
                        .await?
                        .into_iter()
                        .map(|(_, at)| at)
                        .min()
                } else {
                    None
                };
                let started_by = match row.started_by {
                    Some(id) => self
                        .identity
                        .user(UserId::from_uuid(id))
                        .await
                        .ok()
                        .flatten()
                        .map(|u| (id, u.display_name)),
                    None => None,
                };
                let server = match row.server_id {
                    Some(id) => self.move_servers().get(id).await?,
                    None => None,
                };
                Some(AttemptData {
                    progress: self.move_runs.progress(row.id),
                    links_valid_until,
                    started_by,
                    row,
                    events,
                    server,
                })
            }
            None => None,
        };
        let awaiting = self.move_await_view().await.ok().flatten().filter(|a| {
            use wrapt_relocation::reverse::WaitState;
            match a.state {
                WaitState::Waiting | WaitState::Connecting => attempt.is_none(),
                WaitState::Expired | WaitState::Failed => attempt.is_none(),
                WaitState::Connected | WaitState::Closed => false,
            }
        });
        Ok(MoveData {
            mode: self.mode.mode(),
            attempt,
            moved: marker,
            source_release: self.release.version.clone(),
            awaiting,
        })
    }

    // ------------------------------------------------------------------ connect

    /// Connects a target: parses the link, says `hello` and `claim`, seals the session keys and
    /// keeps the draft attempt.
    ///
    /// # Errors
    /// [`MoveError::Invalid`] for a link that cannot be read; [`MoveError::Conflict`] with the
    /// reasons of the contract.
    pub async fn move_connect(
        &self,
        cx: &Ctx,
        setup_link: Option<String>,
        address: Option<String>,
        code: Option<String>,
        home_network: bool,
    ) -> Result<Uuid, MoveError> {
        let parsed = match (setup_link, address) {
            (Some(link), _) => parse_target(&link, None),
            (None, Some(address)) => parse_target(&address, code.as_deref()),
            (None, None) => {
                Err("Paste the whole setup link, or the address and the setup code.".to_owned())
            }
        };
        let (target, code) = parsed.map_err(MoveError::Invalid)?;
        // The tick "This server is on my home network" (OV4g plan D4): only for an https address
        // that is private, so a public server never gets the unverified certificate.
        let via = if home_network {
            let private = url::Url::parse(&target)
                .ok()
                .is_some_and(|u| u.scheme() == "https" && is_home_network_host(&u));
            if !private {
                return Err(MoveError::AddressInvalid(
                    "A home network server needs an https address on your own network, such as https://192.168.1.20 or https://wrapt.local.".to_owned(),
                ));
            }
            Via::HomeNetwork
        } else {
            Via::Https
        };
        self.move_connect_target(cx.principal().user_id.as_uuid(), target, code, via, None)
            .await
    }

    /// Connects the target at `target` (an origin) with its setup `code`: `hello`, `claim`, the
    /// session keys sealed and the `draft` attempt kept. The pasted link (above) and the server a
    /// move created (the reconcile job) both end here; `by` is the administrator it is for.
    pub(crate) async fn move_connect_target(
        &self,
        by: Uuid,
        target: String,
        code: String,
        via: Via,
        server_id: Option<Uuid>,
    ) -> Result<Uuid, MoveError> {
        self.move_connect_code(by, target, &SetupCode::parse(&code), via, server_id, None)
            .await
    }

    /// [`move_connect_target`](Self::move_connect_target) with the code already parsed: the way
    /// back keeps the pasted code sealed while it waits for the computer to dial (OV4g plan D8).
    /// The claim proves the code (a copied code shown inside the session, or a move key's
    /// signature), so the published hash alone never connects.
    ///
    /// A server on the home network that a move created is connected only with `expect`, the
    /// fingerprint the admin typed (ADR-0125 R1): the target must sign the transcript with the
    /// key of that fingerprint before anything of the claim is sent. A `server_id` row moves to
    /// `connected` in the draft's own transaction; when it changed meanwhile, the claimed target
    /// is told to release and nothing is kept.
    pub(crate) async fn move_connect_code(
        &self,
        by: Uuid,
        target: String,
        code: &SetupCode,
        via: Via,
        server_id: Option<Uuid>,
        expect: Option<Fingerprint>,
    ) -> Result<Uuid, MoveError> {
        // Decided from this server's own row, never from what the target answers.
        if via == Via::HomeNetwork && server_id.is_some() && expect.is_none() {
            return Err(MoveError::conflict(
                "fingerprint_needed",
                "Type the fingerprint the new server printed: Wrapt connects to a server on your home network only with it.",
            ));
        }
        let attempts = self.move_attempts();
        attempts.sealer().map_err(|_| {
            MoveError::conflict("seal_key_missing", "Run `wrapt server upgrade` first.")
        })?;
        if self.mode.mode() != Mode::Normal
            || attempts
                .current()
                .await?
                .is_some_and(|a| !a.state.is_terminal())
        {
            return Err(MoveError::conflict(
                "attempt_exists",
                "A move is already being prepared.",
            ));
        }
        let env = self.move_env_ref()?;
        let params = HelloParams {
            source_origin: self
                .identity
                .config()
                .public_origin
                .as_str()
                .trim_end_matches('/')
                .to_owned(),
            source_release: self.release.version.clone(),
            migrations_max: env.embedded_max.clone(),
            bucket_prefix: self.files.config.bucket_prefix.clone(),
        };
        let transport = self
            .move_hooks
            .transports
            .transport_via(&target, via)
            .map_err(connect_refusal)?;
        let connected = connect_checked(
            transport.as_ref(),
            code,
            &params,
            &[FEATURE_RUNNER_LINKS],
            expect.as_ref(),
        )
        .await
        .map_err(connect_refusal)?;
        let fingerprint = connected.target_fingerprint.map(|f| f.to_string());
        let facts = serde_json::to_value(&connected.facts)
            .map_err(|_| MoveError::Unavailable("the target's facts are unreadable".to_owned()))?;
        let id = attempts
            .create_draft(NewDraft {
                started_by: by,
                // The way back has no address to connect to: the page shows the computer's own.
                target_address: if via == Via::Reverse {
                    &connected.target_origin
                } else {
                    &target
                },
                target_origin: &connected.target_origin,
                target_release: &connected.target_release,
                receive_id: connected.receive_id,
                keys: &connected.keys,
                facts,
                via: (via != Via::Https).then_some(via),
                server_id,
                fingerprint: fingerprint.as_deref(),
            })
            .await;
        let id = match id {
            Ok(id) => id,
            Err(error) => {
                // The target is claimed and nothing here keeps the session: let it go.
                release_claimed(transport, &connected).await;
                return Err(match error {
                    CreateError::Exists => {
                        MoveError::conflict("attempt_exists", "A move is already being prepared.")
                    }
                    CreateError::ServerChanged => MoveError::conflict(
                        "server_changed",
                        "The server changed while Wrapt connected to it. Nothing was sent.",
                    ),
                    CreateError::Other(error) => error.into(),
                });
            }
        };
        let mut details = serde_json::json!({
            "attempt_id": id.to_string(),
            "target_host": origin_host(&connected.target_origin),
        });
        if let (Some(fingerprint), Some(map)) = (&fingerprint, details.as_object_mut()) {
            map.insert("fingerprint".to_owned(), fingerprint.clone().into());
        }
        self.move_audit("move.target_connected", details).await;
        Ok(id)
    }

    /// Whether `row` is an own home-network move connected before the source checked the new
    /// server's fingerprint: `via` home network, a
    /// server row, and no fingerprint on it. Such a session may be an impostor's; nothing more
    /// is sent on it, and only Cancel is left.
    async fn unchecked_home(&self, row: &AttemptRow) -> Result<bool, MoveError> {
        let (Some(Via::HomeNetwork), Some(server)) = (row.via, row.server_id) else {
            return Ok(false);
        };
        let found = self
            .move_servers()
            .get(server)
            .await
            .map_err(|e| MoveError::Unavailable(e.to_string()))?;
        Ok(found.is_none_or(|r| r.fingerprint.is_none()))
    }

    async fn refuse_unchecked(&self, row: &AttemptRow) -> Result<(), MoveError> {
        if self.unchecked_home(row).await? {
            return Err(MoveError::conflict("fingerprint_unchecked", UNCHECKED));
        }
        Ok(())
    }

    // ------------------------------------------------------------------ start

    /// Starts the move: the freeze, then the rest in a task (plan D2).
    ///
    /// # Errors
    /// [`MoveError::WrongState`] outside `draft`; `checks_failed` when a check no longer passes;
    /// `no_sign_in_method` when the administrator has none the gate keeps open.
    pub async fn move_start(&self, cx: &Ctx) -> Result<Uuid, MoveError> {
        let attempts = self.move_attempts();
        let current = attempts.current().await?;
        let Some(row) = current.filter(|a| a.state == AttemptState::Draft) else {
            return Err(MoveError::WrongState(self.state_name(&attempts).await));
        };
        self.refuse_unchecked(&row).await?;
        let admin = cx.principal().user_id;
        let (passes, has_method) = self.move_start_guard(cx, admin).await?;
        if !passes {
            return Err(MoveError::conflict(
                "checks_failed",
                "A check no longer passes. Open the checks and resolve what is listed.",
            ));
        }
        if !has_method {
            return Err(MoveError::conflict(
                "no_sign_in_method",
                "You need a way to sign in on this computer while it moves, so you can reach Cancel and Switch.",
            ));
        }
        attempts.begin_start(row.id, admin.as_uuid()).await?;
        self.move_audit(
            "move.started",
            serde_json::json!({"attempt_id": row.id.to_string()}),
        )
        .await;
        Ok(row.id)
    }

    async fn state_name(&self, attempts: &Attempts) -> String {
        attempts
            .current()
            .await
            .ok()
            .flatten()
            .map_or_else(|| "none".to_owned(), |a| a.state.as_str().to_owned())
    }

    /// Runs the steps of `attempt` from `from` in the background. The routes call it after they
    /// read the view they answer with, so the answer shows the state the action ended in.
    pub fn move_drive(&self, attempt: Uuid, from: Step) {
        let (token, progress) = self.move_runs.begin(attempt);
        let platform = self.clone();
        let own = progress.clone();
        let handle = tokio::spawn(async move {
            platform.drive(attempt, from, token, progress).await;
            platform.move_runs.end(attempt, &own);
        });
        self.move_runs.attach(attempt, handle);
    }

    /// Records that `step` of `attempt` failed (a no-op when the attempt was cancelled).
    async fn step_failed(
        &self,
        attempts: &Attempts,
        attempt: Uuid,
        step: Step,
        reason: &str,
        detail: &str,
    ) {
        match attempts.fail(attempt, step, reason, detail).await {
            Ok(()) => {
                self.move_audit(
                    "move.failed",
                    serde_json::json!({
                        "attempt_id": attempt.to_string(),
                        "step": step.as_str(),
                        "reason": reason,
                    }),
                )
                .await;
            }
            Err(error) => tracing::info!(%error, "move: a failure was not recorded"),
        }
    }

    async fn drive(&self, attempt: Uuid, from: Step, token: CancellationToken, progress: Progress) {
        let attempts = self.move_attempts();
        if from == Step::Freezing {
            let freezer = match self.move_freezer() {
                Ok(freezer) => freezer,
                Err(error) => {
                    self.step_failed(
                        &attempts,
                        attempt,
                        Step::Freezing,
                        "freeze_failed",
                        &format!("{error:?}"),
                    )
                    .await;
                    return;
                }
            };
            let outcome = tokio::select! {
                () = token.cancelled() => return,
                outcome = freezer.freeze(attempt) => outcome,
            };
            if outcome.is_err() {
                if let Ok(Some(row)) = attempts.get(attempt).await
                    && row.state == AttemptState::Failed
                {
                    self.move_audit(
                        "move.failed",
                        serde_json::json!({
                            "attempt_id": attempt.to_string(),
                            "step": "freezing",
                            "reason": row.failure_reason.unwrap_or_default(),
                        }),
                    )
                    .await;
                }
                return;
            }
        } else if !self.reset_target(&attempts, attempt, &token).await {
            return;
        }
        if !self
            .step_export(&attempts, attempt, &token, &progress)
            .await
        {
            return;
        }
        if !self
            .step_upload(&attempts, attempt, &token, &progress)
            .await
        {
            return;
        }
        self.step_restore(&attempts, attempt, &token).await;
    }

    /// The start of a retry: the target drops what it holds of the last try. It empties its
    /// database and files and runs its migrations again, which takes as long as it takes. Asked for
    /// at every retry from the export on, whatever failed last: a target that holds nothing
    /// answers soon, and one whose reset was cut short is reset again.
    async fn reset_target(
        &self,
        attempts: &Attempts,
        attempt: Uuid,
        token: &CancellationToken,
    ) -> bool {
        let reset = async {
            let row = attempts
                .get(attempt)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("no such attempt")?;
            self.discard_target(attempts, &row, DiscardThen::Retry)
                .await
        };
        let reset = tokio::select! {
            () = token.cancelled() => return false,
            reset = reset => reset,
        };
        let Err(reason) = reset else { return true };
        self.step_failed(
            attempts,
            attempt,
            Step::Exporting,
            "target_unreachable",
            &format!(
                "The new server could not be reset ({reason}). Try again, or cancel the move."
            ),
        )
        .await;
        false
    }

    // ------------------------------------------------------------------ export

    async fn step_export(
        &self,
        attempts: &Attempts,
        attempt: Uuid,
        token: &CancellationToken,
        progress: &Progress,
    ) -> bool {
        let _ = attempts
            .log(attempt, "exporting", "started", serde_json::json!({}))
            .await;
        let Ok(env) = self.move_env_ref() else {
            self.step_failed(
                attempts,
                attempt,
                Step::Exporting,
                "export_failed",
                "the move is not available here",
            )
            .await;
            return false;
        };
        let counted = Arc::new(AtomicU64::new(0));
        let shared = progress.clone();
        let wrap = move |inner: AppExportEnv| -> Box<dyn ExportEnv> {
            Box::new(Counting {
                inner: Box::new(inner),
                done: counted.clone(),
                total: Arc::new(AtomicU64::new(0)),
                progress: shared.clone(),
            })
        };
        let adjust: Arc<
            dyn for<'a> Fn(&mut wrapt_relocation::export::ExportRequest<'a>) + Send + Sync,
        > = self.move_hooks.tuning.export_adjust.as_ref().map_or_else(
            || Arc::new(|_: &mut wrapt_relocation::export::ExportRequest<'_>| {}) as Arc<_>,
            |a| a.0.clone(),
        );
        let exported = tokio::select! {
            () = token.cancelled() => return false,
            exported = self.export_bundle(env, attempt, &*adjust, &wrap) => exported,
        };
        match exported {
            Ok(bundle) => {
                if let Err(error) = attempts
                    .exported(
                        attempt,
                        &bundle.bundle_id,
                        bundle.part_count,
                        &bundle.manifest_hash,
                        &bundle.dk,
                        bundle.plaintext_bytes,
                    )
                    .await
                {
                    tracing::warn!(%error, "move: the export could not be recorded");
                    self.step_failed(
                        attempts,
                        attempt,
                        Step::Exporting,
                        "export_unrecorded",
                        "the bundle could not be recorded",
                    )
                    .await;
                    return false;
                }
                true
            }
            Err(error) => {
                self.step_failed(
                    attempts,
                    attempt,
                    Step::Exporting,
                    error.reason(),
                    &error.to_string(),
                )
                .await;
                false
            }
        }
    }

    // ------------------------------------------------------------------ upload

    async fn step_upload(
        &self,
        attempts: &Attempts,
        attempt: Uuid,
        token: &CancellationToken,
        progress: &Progress,
    ) -> bool {
        let _ = attempts
            .log(attempt, "uploading", "started", serde_json::json!({}))
            .await;
        let tuning = &self.move_hooks.tuning;
        let mut resumes = 0;
        let sent = loop {
            let step = tokio::select! {
                () = token.cancelled() => return false,
                step = self.upload_once(attempts, attempt, progress) => step,
            };
            match step {
                Ok(bytes) => break bytes,
                Err(UploadEnd::Transport(message)) if resumes < tuning.resumes => {
                    resumes += 1;
                    let _ = attempts
                        .log(
                            attempt,
                            "uploading",
                            "resumed",
                            serde_json::json!({"resumes": resumes}),
                        )
                        .await;
                    tracing::info!(%message, resumes, "move: the upload resumes");
                    tokio::select! {
                        () = token.cancelled() => return false,
                        () = tokio::time::sleep(tuning.resume_wait) => {}
                    }
                }
                Err(UploadEnd::Transport(message)) => {
                    self.step_failed(
                        attempts,
                        attempt,
                        Step::Uploading,
                        "target_unreachable",
                        &message,
                    )
                    .await;
                    return false;
                }
                Err(UploadEnd::Refused(reason, detail)) => {
                    self.step_failed(attempts, attempt, Step::Uploading, &reason, &detail)
                        .await;
                    return false;
                }
            }
        };
        attempts.uploaded(attempt, sent).await.is_ok()
    }

    async fn upload_once(
        &self,
        attempts: &Attempts,
        attempt: Uuid,
        progress: &Progress,
    ) -> Result<u64, UploadEnd> {
        let tuning = &self.move_hooks.tuning;
        let row = attempts
            .get(attempt)
            .await
            .map_err(UploadEnd::from)?
            .ok_or_else(|| UploadEnd::refused("attempt_missing", "no such attempt"))?;
        let (Some(address), Some(receive)) = (row.target_address.clone(), row.target_receive_id)
        else {
            return Err(UploadEnd::refused("no_target", "no target is connected"));
        };
        // The last guard before any part leaves (D7): a session nobody checked sends nothing.
        if self
            .unchecked_home(&row)
            .await
            .map_err(|_| UploadEnd::refused("fingerprint_unchecked", UNCHECKED))?
        {
            return Err(UploadEnd::refused("fingerprint_unchecked", UNCHECKED));
        }
        let stored = attempts.bundle(attempt).await.map_err(UploadEnd::from)?;
        let keys = attempts
            .session_keys(attempt)
            .await
            .map_err(UploadEnd::from)?;
        let transport = self
            .move_hooks
            .transports
            .transport_via(&address, row.via_or_https())
            .map_err(UploadEnd::from_client)?;
        let (client, store) = attempts
            .client(attempt, transport, tuning.upload_retry)
            .await
            .map_err(UploadEnd::from)?;
        let id = receive.to_string();
        let wrapped = wrap_dk(&keys.k_wrap, &stored.bundle_id, &stored.dk).map_err(|_| {
            UploadEnd::refused("wrap_failed", "the bundle key could not be wrapped")
        })?;
        let begin = serde_json::to_vec(&BeginBundleRequestV1 {
            bundle_id: stored.bundle_id.clone(),
            part_count: stored.part_count,
            wrapped_dk: wrapt_relocation::crypto::b64_encode(&wrapped),
        })
        .map_err(|_| UploadEnd::refused("begin_failed", "the bundle could not be announced"))?;
        let begun = write_any(
            &client,
            &store,
            "POST",
            &receive_path(&id, "/bundles"),
            Bytes::from(begin),
        )
        .await
        .map_err(UploadEnd::from_client)?;
        if !begun.is_ok() {
            return self
                .after_refusal(&client, &id, &stored.bundle_id, &begun)
                .await;
        }
        let have = begun
            .json::<BeginBundleResponseV1>()
            .map_err(UploadEnd::from_client)?
            .have;
        let parts =
            ObjectPartStore::new(self.files.store.clone(), &self.files.config.bucket_prefix);
        let bucket = move_bucket(&self.files.config.bucket_prefix);
        let sizes = self
            .files
            .store
            .list_objects(&bucket, &bundle_prefix(&stored.bundle_id))
            .await
            .map(|list| list.iter().map(|o| o.size).sum::<u64>())
            .unwrap_or(0);
        let mut done = 0u64;
        set_progress(progress, 0, sizes);
        for index in 0..stored.part_count {
            let key = bundle_part_key(&stored.bundle_id, u64::from(index));
            let bytes = parts
                .get(&key)
                .await
                .map_err(|e| UploadEnd::refused("part_unreadable", &e))?
                .ok_or_else(|| {
                    UploadEnd::refused("part_missing", "a part of the bundle is gone")
                })?;
            let len = bytes.len() as u64;
            if !have.contains(&index) {
                let put = write_resuming(
                    &client,
                    "PUT",
                    &part_path(&id, &stored.bundle_id, index),
                    bytes,
                )
                .await
                .map_err(UploadEnd::from_client)?;
                if !put.is_ok() {
                    return Err(UploadEnd::refused(
                        &put.error_code()
                            .unwrap_or_else(|| "part_refused".to_owned()),
                        "the new server refused a part",
                    ));
                }
            }
            done += len;
            set_progress(progress, done, sizes.max(done));
        }
        let finish = write_resuming(
            &client,
            "POST",
            &receive_path(&id, &format!("/bundles/{}:finish", stored.bundle_id)),
            Bytes::from(
                serde_json::to_vec(&FinishBundleRequestV1 {
                    part_count: stored.part_count,
                })
                .unwrap_or_default(),
            ),
        )
        .await
        .map_err(UploadEnd::from_client)?;
        if !finish.is_ok() {
            return self
                .after_refusal(&client, &id, &stored.bundle_id, &finish)
                .await;
        }
        Ok(done)
    }

    /// A refusal of `begin` or `finish`: when the target already restores this bundle (the
    /// finish went through and its answer was lost), the upload is over; otherwise it is refused.
    async fn after_refusal(
        &self,
        client: &ProtocolClient,
        id: &str,
        bundle_id: &str,
        refusal: &Reply,
    ) -> Result<u64, UploadEnd> {
        let status = client
            .read(&receive_path(id, ""))
            .await
            .map_err(UploadEnd::from_client)?;
        if let Ok(status) = status.json::<ReceiveStatusV1>()
            && status.bundle_id.as_deref() == Some(bundle_id)
            && matches!(
                status.state,
                ReceiveState::Restoring | ReceiveState::Verifying | ReceiveState::Ready
            )
        {
            return Ok(0);
        }
        Err(UploadEnd::refused(
            &refusal.error_code().unwrap_or_else(|| "refused".to_owned()),
            "the new server refused the bundle",
        ))
    }

    // ------------------------------------------------------------------ restore and verify

    async fn step_restore(&self, attempts: &Attempts, attempt: Uuid, token: &CancellationToken) {
        let tuning = self.move_hooks.tuning.clone();
        let _ = attempts
            .log(attempt, "restoring", "started", serde_json::json!({}))
            .await;
        let Some((client, keys, stored)) = self.restore_session(attempts, attempt).await else {
            self.step_failed(
                attempts,
                attempt,
                Step::Restoring,
                "target_unreachable",
                "the session with the new server is gone",
            )
            .await;
            return;
        };
        let receive = client.receive_id().to_string();
        let status_path = receive_path(&receive, "");
        let mut failures = 0u32;
        let mut verifying = false;
        let ready_mac = loop {
            let reply = tokio::select! {
                () = token.cancelled() => return,
                reply = client.read(&status_path) => reply,
            };
            let status = match reply {
                Ok(reply) => reply.json::<ReceiveStatusV1>(),
                Err(error) => Err(error),
            };
            let status = match status {
                Ok(status) => {
                    failures = 0;
                    status
                }
                Err(ClientError::Transport(message)) => {
                    failures += 1;
                    if failures > tuning.resumes {
                        self.step_failed(
                            attempts,
                            attempt,
                            Step::Restoring,
                            "target_unreachable",
                            &message,
                        )
                        .await;
                        return;
                    }
                    tokio::select! {
                        () = token.cancelled() => return,
                        () = tokio::time::sleep(tuning.restore_poll) => {}
                    }
                    continue;
                }
                Err(ClientError::BadAnswerMac) => {
                    self.step_failed(
                        attempts,
                        attempt,
                        Step::Restoring,
                        "bad_mac",
                        "an answer from the new server was not authentic",
                    )
                    .await;
                    return;
                }
                Err(error) => {
                    self.step_failed(
                        attempts,
                        attempt,
                        Step::Restoring,
                        "target_refused",
                        &error.to_string(),
                    )
                    .await;
                    return;
                }
            };
            match status.state {
                ReceiveState::Ready => {
                    let mac = status.ready_mac.as_deref().and_then(|m| hex_decode(m).ok());
                    let valid = mac.as_ref().is_some_and(|mac| {
                        keys.verify_ready_mac(&stored.bundle_id, &stored.manifest_hash, mac)
                            .is_ok()
                    });
                    let Some(mac) = mac.filter(|_| valid) else {
                        self.step_failed(
                            attempts,
                            attempt,
                            Step::Verifying,
                            "ready_mac_invalid",
                            "the new server's ready proof does not match this bundle",
                        )
                        .await;
                        return;
                    };
                    break mac;
                }
                ReceiveState::Verifying => {
                    if !verifying {
                        verifying = true;
                        let _ = attempts
                            .log(attempt, "restoring", "finished", serde_json::json!({}))
                            .await;
                        let _ = attempts
                            .log(attempt, "verifying", "started", serde_json::json!({}))
                            .await;
                    }
                }
                ReceiveState::Restoring => {}
                ReceiveState::Failed => {
                    let failure = status.failure;
                    let (step, reason, detail) = failure.map_or(
                        (Step::Restoring, "restore_failed".to_owned(), String::new()),
                        |f| (f.step, f.reason, f.detail),
                    );
                    let step = if step == Step::Verifying {
                        Step::Verifying
                    } else {
                        Step::Restoring
                    };
                    self.step_failed(attempts, attempt, step, &reason, &detail)
                        .await;
                    return;
                }
                other => {
                    self.step_failed(
                        attempts,
                        attempt,
                        Step::Restoring,
                        "target_state",
                        other.as_str(),
                    )
                    .await;
                    return;
                }
            }
            tokio::select! {
                () = token.cancelled() => return,
                () = tokio::time::sleep(tuning.restore_poll) => {}
            }
        };
        if !verifying {
            let _ = attempts
                .log(attempt, "restoring", "finished", serde_json::json!({}))
                .await;
        }
        let _ = attempts
            .log(attempt, "verifying", "finished", serde_json::json!({}))
            .await;
        let links = tokio::select! {
            () = token.cancelled() => return,
            links = client.issue_links(false) => links,
        };
        let links = match links {
            Ok(links) => links,
            Err(error) => {
                self.step_failed(
                    attempts,
                    attempt,
                    Step::Verifying,
                    "links_failed",
                    &error.to_string(),
                )
                .await;
                return;
            }
        };
        if attempts.store_links(attempt, &links).await.is_err()
            || attempts.ready(attempt, &ready_mac).await.is_err()
        {
            return;
        }
        self.move_audit(
            "move.ready",
            serde_json::json!({"attempt_id": attempt.to_string(), "links": links.len()}),
        )
        .await;
    }

    async fn restore_session(
        &self,
        attempts: &Attempts,
        attempt: Uuid,
    ) -> Option<(
        ProtocolClient,
        SessionKeys,
        wrapt_relocation::source::StoredBundle,
    )> {
        let row = attempts.get(attempt).await.ok()??;
        let via = row.via_or_https();
        let transport = self
            .move_hooks
            .transports
            .transport_via(&row.target_address?, via)
            .ok()?;
        let (client, _) = attempts
            .client(attempt, transport, self.move_hooks.tuning.upload_retry)
            .await
            .ok()?;
        let keys = attempts.session_keys(attempt).await.ok()?;
        let stored = attempts.bundle(attempt).await.ok()?;
        Some((client, keys, stored))
    }

    // ------------------------------------------------------------------ release, cancel, retry

    /// Tells the target to discard what it holds. A target that already is over (`discarded`,
    /// `aborted`) counts as done.
    async fn discard_target(
        &self,
        attempts: &Attempts,
        row: &AttemptRow,
        then: DiscardThen,
    ) -> Result<(), String> {
        let (Some(address), Some(receive)) = (row.target_address.clone(), row.target_receive_id)
        else {
            return Ok(());
        };
        let transport = self
            .move_hooks
            .transports
            .transport_via(&address, row.via_or_https())
            .map_err(|e| e.to_string())?;
        let (client, store) = attempts
            .client(row.id, transport, self.move_hooks.tuning.upload_retry)
            .await
            .map_err(|e| e.to_string())?;
        let body = serde_json::to_vec(&DiscardRequestV1 { then }).map_err(|e| e.to_string())?;
        let reply = write_any(
            &client,
            &store,
            "POST",
            &receive_path(&receive.to_string(), ":discard"),
            Bytes::from(body),
        )
        .await
        .map_err(|e| e.to_string())?;
        if reply.is_ok() {
            return Ok(());
        }
        match reply.error_code().as_deref() {
            Some("discarded" | "aborted") => Ok(()),
            other => Err(other.unwrap_or("refused").to_owned()),
        }
    }

    async fn delete_local_bundle(&self, attempts: &Attempts, id: Uuid) {
        let parts =
            ObjectPartStore::new(self.files.store.clone(), &self.files.config.bucket_prefix);
        if let Err(error) = parts.delete_prefix("bundles/").await {
            tracing::warn!(%error, "move: the exported parts could not be deleted");
        }
        let _ = attempts.forget_bundle(id).await;
    }

    /// Cancel, and release of a `draft` (`only_draft`): the local parts and data key are deleted,
    /// the freeze is undone and the attempt is `cancelled`. The target is told to release in the
    /// background ([`tell_release`](Self::tell_release)): it empties itself first, or does not
    /// answer at all, and this computer must not stay frozen for that. Until it has heard, it
    /// stays fenced: only this computer's commit opens it, and a cancelled attempt sends none.
    ///
    /// The work is a task of its own, so a request that runs into its time limit does not stop it
    /// half way.
    ///
    /// # Errors
    /// [`MoveError::WrongState`] when there is nothing to cancel (or, for `only_draft`, the
    /// attempt is not a draft).
    pub async fn move_cancel(&self, only_draft: bool) -> Result<Uuid, MoveError> {
        let platform = self.clone();
        tokio::spawn(async move { platform.cancel_here(only_draft).await })
            .await
            .map_err(|_| MoveError::Unavailable("the cancel stopped".to_owned()))?
    }

    async fn cancel_here(&self, only_draft: bool) -> Result<Uuid, MoveError> {
        let attempts = self.move_attempts();
        let Some(row) = attempts
            .current()
            .await?
            .filter(|a| !a.state.is_terminal() && (!only_draft || a.state == AttemptState::Draft))
        else {
            return Err(MoveError::WrongState(self.state_name(&attempts).await));
        };
        let id = row.id;
        if row.state != AttemptState::Draft {
            // Reserve the attempt before any side effect: when the switch committed first the
            // attempt is `moved` and the cancel must not touch the target or the bundle.
            if !attempts.set_cancel_requested(id, true).await? {
                return Err(MoveError::WrongState(self.state_name(&attempts).await));
            }
            self.move_runs.cancel(id).await;
        }
        self.delete_local_bundle(&attempts, id).await;
        let was_draft = attempts
            .get(id)
            .await?
            .is_some_and(|a| a.state == AttemptState::Draft);
        if was_draft {
            attempts.cancelled(id).await?;
        } else {
            self.move_freezer()?.unfreeze(id).await?;
        }
        let _ = self.mode.refresh().await;
        self.move_audit(
            "move.cancelled",
            serde_json::json!({"attempt_id": id.to_string()}),
        )
        .await;
        self.tell_release(id);
        Ok(id)
    }

    /// Tells the target of the cancelled `attempt` to release, in the background: at once, then
    /// with a growing pause, until it confirms or there is nobody to tell any more
    /// ([`Attempts::releases_pending`]). The attempt's row says that it is still to be done, so
    /// the next start goes on with it. The pause stays short: until the target has heard, it
    /// refuses another move.
    fn tell_release(&self, attempt: Uuid) {
        let platform = self.clone();
        tokio::spawn(async move {
            let attempts = platform.move_attempts();
            let pace = platform.move_hooks.tuning.moved;
            let mut pause = pace.commit_base;
            loop {
                match platform.release_once(&attempts, attempt).await {
                    Ok(()) => return,
                    Err(reason) => {
                        tracing::info!(%reason, "move: the new server has not confirmed the release yet");
                    }
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(pace.commit_base * 4).min(pace.commit_max);
            }
        });
    }

    /// One try of [`tell_release`](Self::tell_release). `Ok` when nothing is left to do.
    async fn release_once(&self, attempts: &Attempts, attempt: Uuid) -> Result<(), String> {
        let pending = attempts
            .releases_pending()
            .await
            .map_err(|e| e.to_string())?;
        let Some(row) = pending.iter().find(|row| row.id == attempt) else {
            return Ok(());
        };
        match self
            .discard_target(attempts, row, DiscardThen::Release)
            .await
        {
            Ok(()) => {}
            // Its operator accepted the copy (`move accept --source-gone`): it will not empty
            // itself any more, however often it is asked.
            Err(reason) if reason == "committed" => {
                tracing::warn!("move: the server of the cancelled move was opened by its operator");
            }
            Err(reason) => return Err(reason),
        }
        attempts
            .set_target_release_pending(attempt, false)
            .await
            .map_err(|e| e.to_string())
    }

    /// Retry from `failed`: the local bundle and data key go, and the steps run again from the
    /// freeze when the freeze failed, otherwise from a fresh export. The target is reset first,
    /// in the background ([`reset_target`](Self::reset_target)).
    ///
    /// # Errors
    /// [`MoveError::WrongState`] outside `failed`; `fingerprint_unchecked` for a session nobody
    /// checked.
    pub async fn move_retry(&self) -> Result<(Uuid, Step), MoveError> {
        let attempts = self.move_attempts();
        let Some(row) = attempts
            .current()
            .await?
            .filter(|a| a.state == AttemptState::Failed)
        else {
            return Err(MoveError::WrongState(self.state_name(&attempts).await));
        };
        self.refuse_unchecked(&row).await?;
        let failed = row.failed_step.unwrap_or(Step::Exporting);
        self.delete_local_bundle(&attempts, row.id).await;
        let next = attempts.retry(row.id).await?;
        let _ = self.mode.refresh().await;
        self.move_audit(
            "move.retried",
            serde_json::json!({"attempt_id": row.id.to_string(), "from": failed.as_str()}),
        )
        .await;
        let from = if next == AttemptState::Freezing {
            Step::Freezing
        } else {
            Step::Exporting
        };
        Ok((row.id, from))
    }

    // ------------------------------------------------------------------ links

    /// The links of the ready attempt, named; `refresh` revokes and issues them again on the
    /// target (their 24 hours start over).
    ///
    /// # Errors
    /// [`MoveError::WrongState`] outside `ready`.
    pub async fn move_links(&self, refresh: bool) -> Result<Vec<NamedLink>, MoveError> {
        let attempts = self.move_attempts();
        let Some(row) = attempts
            .current()
            .await?
            .filter(|a| a.state == AttemptState::Ready)
        else {
            return Err(MoveError::WrongState(self.state_name(&attempts).await));
        };
        if refresh {
            let address = row.target_address.clone().unwrap_or_default();
            let transport = self
                .move_hooks
                .transports
                .transport_via(&address, row.via_or_https())
                .map_err(|e| MoveError::Unavailable(e.to_string()))?;
            let (client, store) = attempts
                .client(row.id, transport, self.move_hooks.tuning.upload_retry)
                .await?;
            // A one-off write: a pending one of another request is reconciled first.
            let _ = store.clear_pending().await;
            let links = client.issue_links(true).await.map_err(|e| match e {
                ClientError::Transport(_) => MoveError::conflict(
                    "target_unreachable",
                    "The new server did not answer. Try again.",
                ),
                other => {
                    tracing::warn!(error = %other, "move: the links could not be refreshed");
                    MoveError::Unavailable("the links could not be refreshed".to_owned())
                }
            })?;
            attempts.store_links(row.id, &links).await?;
            self.move_audit(
                "move.links_refreshed",
                serde_json::json!({"attempt_id": row.id.to_string(), "links": links.len()}),
            )
            .await;
        }
        let mut out = Vec::new();
        for link in attempts.links(row.id).await? {
            out.push(self.named(&link).await);
        }
        Ok(out)
    }

    async fn named(&self, link: &LinkV1) -> NamedLink {
        let user_id = Uuid::parse_str(&link.user_id).unwrap_or_default();
        let (name, email) = match self.identity.user(UserId::from_uuid(user_id)).await {
            Ok(Some(user)) => (user.display_name, user.email),
            _ => (String::new(), String::new()),
        };
        NamedLink {
            user_id,
            name,
            email,
            url: link.url.clone(),
            valid_until: link.expires_at.parse().unwrap_or_else(|_| self.clock.now()),
        }
    }

    // ------------------------------------------------------------------ the switch

    /// The cutover (plan D10).
    ///
    /// # Errors
    /// [`MoveError::WrongState`] outside `ready`; `links_expiring`; `checks_failed` when the new
    /// server's sign-in configuration changed so that someone would be locked out.
    pub async fn move_switch(&self, cx: &Ctx, keep_fallback: bool) -> Result<Uuid, MoveError> {
        let attempts = self.move_attempts();
        let Some(row) = attempts
            .current()
            .await?
            .filter(|a| a.state == AttemptState::Ready)
        else {
            return Err(MoveError::WrongState(self.state_name(&attempts).await));
        };
        self.refuse_unchecked(&row).await?;
        let id = row.id;
        let unreachable = || {
            MoveError::conflict(
                "target_unreachable",
                "The new server did not answer. Try again in a moment.",
            )
        };
        let (Some(address), Some(origin), Some(stored_mac)) = (
            row.target_address.clone(),
            row.target_origin.clone(),
            row.ready_mac.clone(),
        ) else {
            return Err(MoveError::conflict("target_not_ready", "No verified copy."));
        };
        let transport = self
            .move_hooks
            .transports
            .transport_via(&address, row.via_or_https())
            .map_err(|_| unreachable())?;
        let (client, _) = attempts
            .client(id, transport, self.move_hooks.tuning.upload_retry)
            .await?;
        // The new server as it is now: ready with the proof we verified, and its sign-in
        // configuration as it is today.
        let status = client
            .read(&receive_path(&client.receive_id().to_string(), ""))
            .await
            .map_err(|_| unreachable())?
            .json::<ReceiveStatusV1>()
            .map_err(|_| unreachable())?;
        let proof_ok = status
            .ready_mac
            .as_deref()
            .and_then(|m| hex_decode(m).ok())
            .is_some_and(|m| m == stored_mac);
        if status.state != ReceiveState::Ready || !proof_ok {
            return Err(MoveError::conflict(
                "target_not_ready",
                "The new server no longer holds the verified copy. Retry the move.",
            ));
        }
        let facts: TargetFactsV1 = match status.target_facts {
            Some(facts) => facts,
            None => attempts
                .facts(id)
                .await?
                .ok_or_else(|| MoveError::conflict("no_target", "No target facts."))?,
        };
        let draft = wrapt_relocation::checks::DraftAttempt {
            id,
            target_origin: Some(origin.clone()),
            target_facts: Some(facts.clone()),
        };
        let check = self
            .sign_in_check(cx, &draft, &origin, &facts)
            .await
            .map_err(MoveError::from)?;
        if check.blocks() {
            return Err(MoveError::conflict(
                "checks_failed",
                "The new server's sign-in settings changed: someone would be locked out. Open the checks.",
            ));
        }
        let need = check.link_users();
        let expiries = attempts.link_expiries(id).await?;
        let floor = plus_hours(self.clock.now(), self.move_hooks.tuning.link_headroom_hours);
        let short = need.iter().any(|user| {
            !expiries
                .iter()
                .any(|(who, at)| *who == user.as_uuid() && *at >= floor)
        });
        if short {
            return Err(MoveError::conflict(
                "links_expiring",
                "A one-time link will expire within 12 hours. Refresh the links first.",
            ));
        }
        let mut tx = attempts.begin_tx(cx).await?;
        attempts
            .cutover_in(&mut tx, id, keep_fallback, &origin)
            .await?;
        let mut audit = wrapt_events::AuditDraft::new(
            wrapt_events::AuditCategory::Security,
            "move.switched",
            wrapt_events::AuditOutcome::Success,
        )
        .details(serde_json::json!({
            "attempt_id": id.to_string(),
            "moved_to_host": origin_host(&origin),
            "keep_fallback": keep_fallback,
        }));
        audit.request_id = Some(cx.request_id());
        wrapt_events::audit::record(&mut tx, audit)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "move: the switch audit row could not be written");
                MoveError::Unavailable("the switch could not be recorded".to_owned())
            })?;
        tx.commit()
            .await
            .map_err(|_| MoveError::Unavailable("the switch could not be recorded".to_owned()))?;
        let _ = self.mode.refresh().await;
        // Where the plugin files are, for the deletion of the copy: the settings go with it.
        let plugins = self.settings.get(&crate::services::plugins::STORE_DIR);
        let _ = attempts
            .log(
                id,
                "switch",
                "plugins_dir",
                serde_json::json!({"path": plugins}),
            )
            .await;
        // The commit, once here; the moved server retries it until the new server answers.
        let outcome = send_commit(&attempts, self.move_hooks.transports.as_ref(), id).await;
        if let CommitOutcome::Retry(reason) | CommitOutcome::Stopped(reason) = &outcome {
            tracing::info!(%reason, "move: the new server has not confirmed yet");
        }
        self.move_hooks.reexec.request(ReexecReason::Moved);
        Ok(id)
    }

    /// Marks attempts found in a running step as interrupted (server start, plan failure matrix),
    /// and goes on telling the targets of cancelled ones to release.
    ///
    /// # Errors
    /// [`MoveError::Unavailable`].
    pub async fn recover_move_attempts(&self) -> Result<usize, MoveError> {
        let attempts = self.move_attempts();
        let ids = attempts.mark_interrupted().await?;
        for id in &ids {
            self.move_audit(
                "move.failed",
                serde_json::json!({"attempt_id": id.to_string(), "reason": "interrupted"}),
            )
            .await;
        }
        let _ = self.mode.refresh().await;
        for row in attempts.releases_pending().await? {
            self.tell_release(row.id);
        }
        Ok(ids.len())
    }
}

/// Why one pass of the upload ended without finishing.
enum UploadEnd {
    /// No answer: the upload resumes.
    Transport(String),
    /// A refusal: the step fails with this reason and detail.
    Refused(String, String),
}

impl UploadEnd {
    fn refused(reason: &str, detail: &str) -> Self {
        Self::Refused(reason.to_owned(), detail.to_owned())
    }

    fn from_client(error: ClientError) -> Self {
        match error {
            ClientError::Transport(message) => Self::Transport(message),
            ClientError::BadAnswerMac => {
                Self::refused("bad_mac", "an answer from the new server was not authentic")
            }
            other => Self::refused("upload_refused", &other.to_string()),
        }
    }
}

impl From<RelocationError> for UploadEnd {
    fn from(error: RelocationError) -> Self {
        Self::refused("upload_failed", &error.to_string())
    }
}

/// A sequenced write that reconciles a conflict that proves an earlier write took effect, then
/// sends again: the part uploads and the finish.
async fn write_resuming(
    client: &ProtocolClient,
    method: &str,
    path: &str,
    body: Bytes,
) -> Result<Reply, ClientError> {
    for _ in 0..3 {
        match client.write(method, path, body.clone(), &[]).await {
            Err(ClientError::Conflict { last, .. }) => client.adopt_last(last).await?,
            other => return other,
        }
    }
    client.write(method, path, body, &[]).await
}

/// Why an own home-network move connected before the fingerprint check goes no further.
const UNCHECKED: &str = "This move was connected before Wrapt checked the new server's fingerprint. Cancel it, then create the server again.";

/// Tells a target this source claimed, and keeps no session with, to release (best effort): the
/// claim's answer came back but the draft could not be kept.
async fn release_claimed(
    transport: std::sync::Arc<dyn wrapt_relocation::client::Transport>,
    connected: &wrapt_relocation::client::Connected,
) {
    let client = ProtocolClient::new(
        transport,
        connected.receive_id,
        connected.keys.clone(),
        std::sync::Arc::new(wrapt_relocation::client::MemorySeqStore::default()),
    );
    let Ok(body) = serde_json::to_vec(&DiscardRequestV1 {
        then: DiscardThen::Release,
    }) else {
        return;
    };
    let path = receive_path(&connected.receive_id.to_string(), ":discard");
    if let Err(error) = client.write("POST", &path, Bytes::from(body), &[]).await {
        tracing::warn!(%error, "move: a claimed server could not be told to release");
    }
}

fn connect_refusal(error: ClientError) -> MoveError {
    const KNOWN: [&str; 8] = [
        "target_not_fresh",
        "unknown_code",
        "target_older",
        "source_older",
        "bucket_prefix_mismatch",
        "seal_key_missing",
        "bad_mac",
        "bad_proof",
    ];
    match error {
        ClientError::Refused { error, detail, .. } if KNOWN.contains(&error.as_str()) => {
            MoveError::Conflict {
                detail: detail.unwrap_or_else(|| "The new server refused the move.".to_owned()),
                reason: error,
            }
        }
        ClientError::NotTheTarget => MoveError::conflict(
            "unknown_code",
            "The server at that address does not hold this setup code.",
        ),
        ClientError::BadAnswerMac => {
            MoveError::conflict("bad_mac", "An answer from that server was not authentic.")
        }
        ClientError::FingerprintMismatch => MoveError::conflict(
            "fingerprint_mismatch",
            "The server that answered at this address does not have that fingerprint. Nothing was sent. Check what you typed against what the new server printed. If it is the same, another machine is answering at this address: stop and check your network.",
        ),
        ClientError::NoTargetKey => MoveError::conflict(
            "fingerprint_unavailable",
            "The server that answered did not show a fingerprint. Nothing was sent. If it runs an earlier Wrapt, update it; otherwise another machine is answering at this address.",
        ),
        other => {
            tracing::info!(error = %other, "move: the target could not be connected");
            MoveError::conflict(
                "target_unreachable",
                "That server did not answer. Check the address and that it is running.",
            )
        }
    }
}

/// Counts the bytes the export reads from objects and plugin files, for the page's progress bar.
struct Counting {
    inner: Box<dyn ExportEnv>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    progress: Progress,
}

struct CountingSource {
    inner: Box<dyn ByteSource>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    progress: Progress,
}

#[async_trait]
impl ByteSource for CountingSource {
    async fn next(&mut self) -> Result<Option<Bytes>, String> {
        let chunk = self.inner.next().await?;
        if let Some(bytes) = &chunk {
            let done =
                self.done.fetch_add(bytes.len() as u64, Ordering::SeqCst) + bytes.len() as u64;
            let total = self.total.load(Ordering::SeqCst);
            if total > 0 {
                set_progress(&self.progress, done, total);
            }
        }
        Ok(chunk)
    }
}

#[async_trait]
impl ExportEnv for Counting {
    async fn buckets(&self) -> Result<Vec<BucketEntry>, String> {
        let buckets = self.inner.buckets().await?;
        let total: u64 = buckets.iter().map(|b| b.bytes).sum();
        self.total.store(total, Ordering::SeqCst);
        if total > 0 {
            set_progress(&self.progress, 0, total);
        }
        Ok(buckets)
    }

    async fn objects(&self, bucket: &str) -> Result<Vec<String>, String> {
        self.inner.objects(bucket).await
    }

    async fn open_object(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<Option<(String, Box<dyn ByteSource>)>, String> {
        Ok(self
            .inner
            .open_object(bucket, key)
            .await?
            .map(|(kind, source)| {
                (
                    kind,
                    Box::new(CountingSource {
                        inner: source,
                        done: self.done.clone(),
                        total: self.total.clone(),
                        progress: self.progress.clone(),
                    }) as Box<dyn ByteSource>,
                )
            }))
    }

    async fn plugin_files(&self) -> Result<Vec<String>, String> {
        self.inner.plugin_files().await
    }

    async fn open_plugin_file(&self, path: &str) -> Result<Box<dyn ByteSource>, String> {
        let source = self.inner.open_plugin_file(path).await?;
        Ok(Box::new(CountingSource {
            inner: source,
            done: self.done.clone(),
            total: self.total.clone(),
            progress: self.progress.clone(),
        }))
    }
}
