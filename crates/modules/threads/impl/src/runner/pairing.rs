//! Pairing a machine as a runner (OV4b).
//!
//! A machine is paired in one of two ways, and both end in the same state: a **pending
//! pairing** (`threads.runner_pairing`, state `pending`), a **disabled** runner profile (for a new
//! profile), a control-plane service account named `runner-<pairing id>` bound to that profile,
//! and no live account token. Nothing is delivered to the machine until an admin confirms the key
//! fingerprint with a fresh sign-in (the next task).
//!
//! * by code: an admin types the address and the one-time code the machine shows, and Wrapt dials
//!   the machine ([`super::pairing_api`]);
//! * by token: the machine dials Wrapt's sandbox listener with a one-time token an admin created
//!   ([`claim`], served by `sandbox::pairing_router`).
//!
//! This module holds what both ways share: the settings and the runtime (an injectable HTTP
//! client and network finder), the rows, the checks of what a machine reports, the service
//! account, the transaction that records a pending pairing, the rate limits and the two
//! unauthenticated routes' logic ([`claim`], [`status`]).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_db::{DbError, RetryPolicy, Tx, retry_tx};
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_jobs::RateLimit;
use wrapt_runner_pairing::{
    ClaimError, ClaimRequest, K8sSettings, LinkDirection, Metadata, PairingState, StatusRequest,
    StatusResponse, verify_claim, verify_status,
};
use wrapt_threads_api::internal::{PairingClaimLink, PairingClaimResponse, PairingErrorCode};
use wrapt_threads_api::{
    DiscoveredMachine, RunnerLinkDirection, RunnerLinkState, RunnerLinkStatus, RunnerLinkUpdate,
    RunnerPairing, RunnerPairingMethod, RunnerPairingState, RunnerPairingSummary, ThreadsError,
};

use super::api::{changed, version_of};
use super::link::{LinkHub, WeakLinkHub};
use super::link_key::{LinkKeyError, load_or_create};
use super::repo::{self, Draft};
use super::schema::{cross_thread_of, valid_name};
use super::{binding, local, validate};
use crate::sandbox::system;
use crate::service::{Failure, Service, invalid, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// The address threads on a paired machine use to reach Wrapt: the machine's forward interface
/// (ADR-0092), whatever `core_url` is. Written into the profile's `config.guest_core_url`.
pub const GUEST_CORE_URL: &str = "http://10.209.255.1:8081";

/// How long a pairing token works (plan D3).
pub const TOKEN_TTL: Duration = Duration::from_secs(60 * 60);

/// The installer, embedded so `GET /runner/install.sh` and the cloud-init block need no file.
pub const INSTALLER: &str = include_str!("../../assets/runner/wrapt-install.sh");

/// How many pairings the list shows besides the pending ones.
pub const LIST_RECENT: i64 = 50;

/// `[threads.pairing]` as the threads module sees it, plus the public origin the installer is
/// served from. Built by the composition root from the configuration.
#[derive(Debug, Clone)]
pub struct PairingSettings {
    /// The address a paired runner's control plane dials. `None`: pairing is unavailable.
    pub core_url: Option<String>,
    /// Where the machine's forward sends the threads' core calls.
    pub thread_core_url: Option<String>,
    /// `host:port` of the console gateway's tunnel listener.
    pub thread_console_addr: Option<String>,
    /// The release this server is (`0.1.0`), whose files hold `wrapt-sandbox` for every
    /// processor. `None` for a build from source.
    pub release: Option<String>,
    /// The `wrapt-sandbox` download; it wins over `release`.
    pub runner_binary_url: Option<String>,
    /// Its SHA-256.
    pub runner_binary_sha256: Option<String>,
    /// The digest-pinned thread image.
    pub thread_image: Option<String>,
    /// The origin of the public listener (`https://wrapt.example`), where `/runner/install.sh`
    /// is served.
    pub public_origin: String,
    /// The digest-pinned image that holds `wrapt-sandbox` (OV4d, the Kubernetes runner).
    pub runner_image: Option<String>,
    /// The operator's S3 copy of the runner's CloudFormation template (OV4d, `[threads.cloud]`).
    pub aws_template_url: Option<String>,
    /// The operator's S3 copy of `/runner/install.sh` (OV4d2, `[threads.cloud]`): where an AWS
    /// server downloads the installer when Wrapt has no public address.
    pub aws_installer_url: Option<String>,
    /// The pairing port a server created from a laptop listens on and its firewall opens
    /// (OV4d2). Not a configuration key: the composition root sets the default, tests set an
    /// ephemeral port.
    pub join_port: u16,
    /// The AWS instance types offered in the dialog; empty: the template's own values.
    pub aws_instance_types: Vec<String>,
    /// `[threads.link] direction` (OV4c): who dials the link of a new code pairing.
    pub link_direction: LinkDirectionSetting,
    /// `[threads.link] console_addr`: the console gateway's tunnel listener as Wrapt reaches it.
    /// `None`: [`DEFAULT_LINK_CONSOLE_ADDR`].
    pub link_console_addr: Option<String>,
    /// `[threads.pairing] tunnel_ca_dir`: the gateway's tunnel CA (used by the console tasks).
    pub tunnel_ca_dir: Option<String>,
}

/// The pairing port of a server created from a laptop: the pairing listener's default.
pub const DEFAULT_JOIN_PORT: u16 = wrapt_runner_pairing::DEFAULT_PAIR_PORT;

impl Default for PairingSettings {
    fn default() -> Self {
        Self {
            core_url: None,
            thread_core_url: None,
            thread_console_addr: None,
            release: None,
            runner_binary_url: None,
            runner_binary_sha256: None,
            thread_image: None,
            public_origin: String::new(),
            runner_image: None,
            aws_template_url: None,
            aws_installer_url: None,
            join_port: DEFAULT_JOIN_PORT,
            aws_instance_types: Vec::new(),
            link_direction: LinkDirectionSetting::default(),
            link_console_addr: None,
            tunnel_ca_dir: None,
        }
    }
}

/// The default `[threads.link] console_addr`.
pub const DEFAULT_LINK_CONSOLE_ADDR: &str = "127.0.0.1:8091";

/// `[threads.link] direction` (OV4c D5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LinkDirectionSetting {
    /// `runner_dials` when `core_url` is set, else `wrapt_dials`.
    #[default]
    Auto,
    /// Wrapt dials the runner's port.
    WraptDials,
    /// The runner dials Wrapt.
    RunnerDials,
}

impl PairingSettings {
    /// The direction a new **code** pairing gets: the setting, with `auto` resolved by whether
    /// Wrapt has a stable address (`core_url`). A token claim is always `runner_dials`.
    #[must_use]
    pub fn code_direction(&self) -> LinkDirection {
        match self.link_direction {
            LinkDirectionSetting::WraptDials => LinkDirection::WraptDials,
            LinkDirectionSetting::RunnerDials => LinkDirection::RunnerDials,
            LinkDirectionSetting::Auto if self.core_url.is_some() => LinkDirection::RunnerDials,
            LinkDirectionSetting::Auto => LinkDirection::WraptDials,
        }
    }

    /// `[threads.link] console_addr` with its default.
    #[must_use]
    pub fn link_console_addr(&self) -> &str {
        self.link_console_addr
            .as_deref()
            .unwrap_or(DEFAULT_LINK_CONSOLE_ADDR)
    }
}

/// Looks for machines on the local network (blocking; run in `spawn_blocking`).
pub type MachineFinder = Arc<dyn Fn() -> Result<Vec<DiscoveredMachine>, String> + Send + Sync>;

/// The settings and the two things a test replaces: the HTTP client Wrapt dials machines with
/// and the network finder.
pub struct PairingRuntime {
    settings: PairingSettings,
    http: OnceLock<reqwest::Client>,
    finder: Option<MachineFinder>,
    /// The link hub of this process, once it started (OV4c); weak, so the hub's own `deps`
    /// do not keep it alive.
    link_hub: std::sync::Mutex<WeakLinkHub>,
}

impl std::fmt::Debug for PairingRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingRuntime")
            .field("configured", &self.settings.core_url.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for PairingRuntime {
    fn default() -> Self {
        Self::new(PairingSettings::default())
    }
}

impl PairingRuntime {
    /// A runtime over `settings`.
    #[must_use]
    pub fn new(settings: PairingSettings) -> Self {
        Self {
            settings,
            http: OnceLock::new(),
            finder: None,
            link_hub: std::sync::Mutex::new(WeakLinkHub::default()),
        }
    }

    /// Records the link hub of this process, unless a live one is already recorded. The hub
    /// does this itself when it starts.
    pub(crate) fn attach_link_hub(&self, hub: &LinkHub) {
        let mut slot = self
            .link_hub
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.upgrade().is_none() {
            *slot = hub.downgrade();
        }
    }

    /// The link hub of this process, if one is running (OV4c): the upgrade route serves runners
    /// through it and the pairing code paths tell it about transitions.
    #[must_use]
    pub fn link_hub(&self) -> Option<LinkHub> {
        self.link_hub
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upgrade()
    }

    /// Replaces the HTTP client Wrapt dials machines with (tests).
    #[must_use]
    pub fn with_http(self, http: reqwest::Client) -> Self {
        let _ = self.http.set(http);
        self
    }

    /// Replaces the network finder (tests).
    #[must_use]
    pub fn with_finder(mut self, finder: MachineFinder) -> Self {
        self.finder = Some(finder);
        self
    }

    /// The settings.
    #[must_use]
    pub fn settings(&self) -> &PairingSettings {
        &self.settings
    }

    /// The client: 5 s to connect, 30 s in all, no redirects, no proxy.
    pub(crate) fn http(&self) -> Result<reqwest::Client, ThreadsError> {
        if let Some(client) = self.http.get() {
            return Ok(client.clone());
        }
        // reqwest is built without a TLS provider; another component may have installed one.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(unavailable)?;
        Ok(self.http.get_or_init(|| client).clone())
    }

    /// Browses the local network for three seconds.
    pub(crate) async fn find(&self) -> Result<Vec<DiscoveredMachine>, ThreadsError> {
        let finder: MachineFinder = self.finder.clone().unwrap_or_else(|| {
            Arc::new(|| {
                wrapt_runner_pairing::discovery::browse(Duration::from_secs(3))
                    .map(|found| {
                        found
                            .into_iter()
                            .map(|m| DiscoveredMachine {
                                hostname: m.hostname,
                                address: m.address.to_string(),
                                port: m.port,
                                fingerprint_hint: m.fingerprint_hint,
                            })
                            .collect()
                    })
                    .map_err(|e| e.to_string())
            })
        });
        match tokio::task::spawn_blocking(move || finder()).await {
            Ok(Ok(machines)) => Ok(machines),
            // Multicast is unavailable (a container, a network without it): nothing was found.
            Ok(Err(reason)) => {
                tracing::info!(%reason, "machine discovery found nothing");
                Ok(Vec::new())
            }
            Err(e) => Err(unavailable(e)),
        }
    }
}

/// The pairing admin service over `deps` (OV4b): what the routes call.
#[must_use]
pub fn service(deps: ThreadsDeps) -> Arc<dyn wrapt_threads_api::ThreadsRunnerPairing> {
    Arc::new(Service::new(deps))
}

/// The instant as the protocol crate takes it (the crate never reads the system clock).
pub(crate) fn system_time(ts: Timestamp) -> SystemTime {
    SystemTime::from(ts.as_jiff())
}

/// `ts` plus `d`.
pub(crate) fn plus(ts: Timestamp, d: Duration) -> Timestamp {
    Timestamp::from_jiff(ts.as_jiff() + jiff::SignedDuration::from_secs(d.as_secs() as i64))
}

// ---------------------------------------------------------------------------------------------
// Rate limits (D7)

/// Takes one token from the shared bucket `key`.
///
/// # Errors
/// `RateLimited` with the seconds to wait; `Unavailable`.
pub(crate) async fn limit(
    deps: &ThreadsDeps,
    key: &str,
    per_minute: u32,
) -> Result<(), ThreadsError> {
    let jobs = deps.jobs.get().ok_or(ThreadsError::Unavailable)?;
    match jobs
        .rate_limit(&deps.db, &system(deps), key, per_minute)
        .await
    {
        Ok(RateLimit::Acquired) => Ok(()),
        Ok(RateLimit::Wait(wait)) => Err(ThreadsError::RateLimited {
            retry_after_secs: wait.as_secs().max(1),
        }),
        Err(e) => Err(unavailable(e)),
    }
}

// ---------------------------------------------------------------------------------------------
// Rows

/// One `threads.runner_pairing` row.
// `wrapt_key_fingerprint`, `link_versions` and `end_told_at` are stored for the machine side and
// the hub's own queries (`link/store.rs`); this row type only carries them.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct PairingRow {
    pub(crate) id: Uuid,
    pub(crate) profile: String,
    pub(crate) adopting: bool,
    pub(crate) method: String,
    pub(crate) state: String,
    pub(crate) public_key: String,
    pub(crate) fingerprint: String,
    pub(crate) hostname: String,
    pub(crate) address: Option<String>,
    pub(crate) kind: String,
    pub(crate) backend_identity: String,
    pub(crate) docker_host: Option<String>,
    pub(crate) account_id: Uuid,
    pub(crate) account_name: String,
    pub(crate) created_at: Timestamp,
    pub(crate) created_by: Option<Uuid>,
    pub(crate) confirmed_at: Option<Timestamp>,
    pub(crate) confirmed_by: Option<Uuid>,
    /// OV4c: who dials. `None`: an OV4b pairing in direct mode.
    pub(crate) link_direction: Option<String>,
    /// `wrapt_dials`: the `host[:port]` the administrator typed.
    pub(crate) link_address: Option<String>,
    /// The fingerprint of Wrapt's link key given to the machine.
    pub(crate) wrapt_key_fingerprint: Option<String>,
    /// The link versions the machine reported at pairing.
    pub(crate) link_versions: Option<Vec<i16>>,
    /// The last known state of the link (`waiting` at pairing).
    pub(crate) link_state: Option<String>,
    pub(crate) link_changed_at: Option<Timestamp>,
    /// When an ended pairing's machine was told.
    pub(crate) end_told_at: Option<Timestamp>,
    pub(crate) link_detail: Option<String>,
}

const COLUMNS: &str = "id, profile, adopting, method, state, public_key, fingerprint, hostname, \
    address, kind, backend_identity, docker_host, account_id, account_name, created_at, \
    created_by, confirmed_at, confirmed_by, link_direction, link_address, wrapt_key_fingerprint, \
    link_versions, link_state, link_changed_at, end_told_at, link_detail";

impl PairingRow {
    fn from_row(r: &sqlx::postgres::PgRow) -> Result<Self, Failure> {
        Ok(Self {
            id: r.try_get("id")?,
            profile: r.try_get("profile")?,
            adopting: r.try_get("adopting")?,
            method: r.try_get("method")?,
            state: r.try_get("state")?,
            public_key: r.try_get("public_key")?,
            fingerprint: r.try_get("fingerprint")?,
            hostname: r.try_get("hostname")?,
            address: r.try_get("address")?,
            kind: r.try_get("kind")?,
            backend_identity: r.try_get("backend_identity")?,
            docker_host: r.try_get("docker_host")?,
            account_id: r.try_get("account_id")?,
            account_name: r.try_get("account_name")?,
            created_at: r.try_get("created_at")?,
            created_by: r.try_get("created_by")?,
            confirmed_at: r.try_get("confirmed_at")?,
            confirmed_by: r.try_get("confirmed_by")?,
            link_direction: r.try_get("link_direction")?,
            link_address: r.try_get("link_address")?,
            wrapt_key_fingerprint: r.try_get("wrapt_key_fingerprint")?,
            link_versions: r.try_get("link_versions")?,
            link_state: r.try_get("link_state")?,
            link_changed_at: r.try_get("link_changed_at")?,
            end_told_at: r.try_get("end_told_at")?,
            link_detail: r.try_get("link_detail")?,
        })
    }

    pub(crate) fn state(&self) -> Result<RunnerPairingState, ThreadsError> {
        RunnerPairingState::parse(&self.state).ok_or_else(|| unavailable("pairing state"))
    }

    /// The API view. No key line, no account: the fingerprint is the identity shown.
    pub(crate) fn dto(&self) -> Result<RunnerPairing, ThreadsError> {
        Ok(RunnerPairing {
            id: self.id,
            state: self.state()?,
            method: RunnerPairingMethod::parse(&self.method)
                .ok_or_else(|| unavailable("pairing method"))?,
            profile: self.profile.clone(),
            adopting: self.adopting,
            fingerprint: self.fingerprint.clone(),
            hostname: self.hostname.clone(),
            address: self.address.clone(),
            kind: self.kind.clone(),
            backend_identity: self.backend_identity.clone(),
            created_at: self.created_at,
            created_by: self.created_by.map(UserId::from_uuid),
            confirmed_at: self.confirmed_at,
            confirmed_by: self.confirmed_by.map(UserId::from_uuid),
            link: self.link(),
        })
    }

    /// The link object (OV4c): only for a pairing that has a link direction.
    fn link(&self) -> Option<RunnerLinkStatus> {
        let direction = match self.link_direction.as_deref()? {
            "wrapt_dials" => RunnerLinkDirection::WraptDials,
            "runner_dials" => RunnerLinkDirection::RunnerDials,
            _ => return None,
        };
        let state = match self.link_state.as_deref() {
            Some("connected") => RunnerLinkState::Connected,
            Some("version_refused") => RunnerLinkState::VersionRefused,
            Some("key_refused") => RunnerLinkState::KeyRefused,
            Some("unreachable") => RunnerLinkState::Unreachable,
            Some("unknown_to_machine") => RunnerLinkState::UnknownToMachine,
            _ => RunnerLinkState::Waiting,
        };
        let update = match (state, self.link_detail.as_deref()) {
            (RunnerLinkState::VersionRefused, Some("runner")) => Some(RunnerLinkUpdate::Runner),
            (RunnerLinkState::VersionRefused, Some("wrapt")) => Some(RunnerLinkUpdate::Wrapt),
            _ => None,
        };
        Some(RunnerLinkStatus {
            direction,
            state,
            changed_at: self.link_changed_at.unwrap_or(self.created_at),
            address: (direction == RunnerLinkDirection::WraptDials)
                .then(|| self.link_address.clone())
                .flatten(),
            update,
        })
    }

    fn summary(&self) -> Result<RunnerPairingSummary, ThreadsError> {
        Ok(RunnerPairingSummary {
            id: self.id,
            state: self.state()?,
            fingerprint: self.fingerprint.clone(),
            hostname: self.hostname.clone(),
            confirmed_at: self.confirmed_at,
            link: self.link(),
        })
    }
}

/// The pairing `id`, locked when `lock`.
pub(crate) async fn get(tx: &mut Tx, id: Uuid, lock: bool) -> Result<Option<PairingRow>, Failure> {
    let q = format!(
        "SELECT {COLUMNS} FROM threads.runner_pairing WHERE id = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(q))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    row.as_ref().map(PairingRow::from_row).transpose()
}

/// The confirmed pairings, oldest first.
pub(crate) async fn confirmed(tx: &mut Tx) -> Result<Vec<PairingRow>, Failure> {
    let q = format!(
        "SELECT {COLUMNS} FROM threads.runner_pairing WHERE state = 'confirmed'
         ORDER BY created_at, profile"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(q))
        .fetch_all(&mut **tx)
        .await?;
    rows.iter().map(PairingRow::from_row).collect()
}

/// Whether `profile` was made for a pairing that is still pending (not an adoption): such a
/// profile may not be enabled before an administrator confirms the machine's fingerprint.
pub(crate) async fn unconfirmed_new_profile(tx: &mut Tx, profile: &str) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.runner_pairing
         WHERE profile = $1 AND state = 'pending' AND NOT adopting)",
    )
    .bind(profile)
    .fetch_one(&mut **tx)
    .await?)
}

/// The pairing of a service account, for the route guard.
pub(crate) async fn of_account(
    deps: &ThreadsDeps,
    account_id: Uuid,
) -> Result<Option<PairingRow>, ThreadsError> {
    let cx = system(deps);
    let row = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let q = format!("SELECT {COLUMNS} FROM threads.runner_pairing WHERE account_id = $1");
            let row = sqlx::query(sqlx::AssertSqlSafe(q))
                .bind(account_id)
                .fetch_optional(&mut **tx)
                .await?;
            row.as_ref().map(PairingRow::from_row).transpose()
        })
    })
    .await?;
    Ok(row)
}

/// Pending pairings first, then the most recent others.
pub(crate) async fn list(tx: &mut Tx) -> Result<Vec<PairingRow>, Failure> {
    let q = format!(
        "(SELECT {COLUMNS} FROM threads.runner_pairing WHERE state = 'pending'
          ORDER BY created_at DESC, id DESC)
         UNION ALL
         (SELECT {COLUMNS} FROM threads.runner_pairing WHERE state <> 'pending'
          ORDER BY created_at DESC, id DESC LIMIT {LIST_RECENT})"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(q))
        .fetch_all(&mut **tx)
        .await?;
    rows.iter().map(PairingRow::from_row).collect()
}

/// The latest pending or confirmed pairing of every profile that has one.
pub(crate) async fn summaries(
    tx: &mut Tx,
) -> Result<HashMap<String, RunnerPairingSummary>, Failure> {
    let q = format!(
        "SELECT DISTINCT ON (profile) {COLUMNS} FROM threads.runner_pairing
         WHERE state IN ('pending', 'confirmed') ORDER BY profile, created_at DESC, id DESC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(q))
        .fetch_all(&mut **tx)
        .await?;
    let mut out = HashMap::new();
    for row in &rows {
        let row = PairingRow::from_row(row)?;
        out.insert(row.profile.clone(), row.summary()?);
    }
    Ok(out)
}

/// The latest pending or confirmed pairing of one profile.
pub(crate) async fn summary_of(
    tx: &mut Tx,
    profile: &str,
) -> Result<Option<RunnerPairingSummary>, Failure> {
    let q = format!(
        "SELECT {COLUMNS} FROM threads.runner_pairing
         WHERE profile = $1 AND state IN ('pending', 'confirmed')
         ORDER BY created_at DESC, id DESC LIMIT 1"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(q))
        .bind(profile)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(match row {
        Some(row) => Some(PairingRow::from_row(&row)?.summary()?),
        None => None,
    })
}

// ---------------------------------------------------------------------------------------------
// What a machine reports

/// Refuses what a machine found by its code may not be: a `host` runner (ADR-0057: a paired
/// machine runs threads in Docker or Lima, never on the host), any other kind (a cluster agent
/// pairs only by a token claim, [`check_claim_metadata`]), and a machine that reports no Docker
/// endpoint or backend.
///
/// # Errors
/// `PairedHostRefused`, `PairedKindRefused`, `Invalid`.
pub(crate) fn check_metadata(metadata: &Metadata) -> Result<(), ThreadsError> {
    check(metadata, false)
}

/// [`check_metadata`] for a token claim: the kinds are `docker` and `k8s`. A `k8s` claim (a
/// cluster agent, OV4d D6) must carry its cluster settings and an identity of the form its
/// profile announces (`k8s:` and the namespace UID, or the endpoint fallback).
///
/// # Errors
/// `PairedHostRefused`, `PairedKindRefused`, `Invalid`.
pub(crate) fn check_claim_metadata(metadata: &Metadata) -> Result<(), ThreadsError> {
    check(metadata, true)
}

fn check(metadata: &Metadata, claim: bool) -> Result<(), ThreadsError> {
    let text = |value: &str| !value.trim().is_empty() && value.len() <= 512;
    match metadata.kind.as_str() {
        "docker" => {
            if !text(&metadata.backend_identity) || !text(&metadata.docker_host) {
                return Err(invalid(
                    "/metadata",
                    "The machine reported no Docker backend identity or endpoint.",
                ));
            }
            if metadata.k8s.is_some() {
                return Err(invalid(
                    "/metadata/k8s",
                    "A Docker machine has no cluster settings.",
                ));
            }
        }
        "k8s" if claim => check_k8s(metadata)?,
        "host" => return Err(ThreadsError::PairedHostRefused),
        _ => return Err(ThreadsError::PairedKindRefused),
    }
    if metadata.hostname.trim().is_empty() || metadata.hostname.len() > 253 {
        return Err(invalid(
            "/metadata/hostname",
            "The machine reported no host name.",
        ));
    }
    if !metadata.capabilities.is_object() {
        return Err(invalid(
            "/metadata/capabilities",
            "The machine reported no capabilities.",
        ));
    }
    Ok(())
}

/// A Kubernetes name: lowercase letters, digits and dashes, starting and ending with an
/// alphanumeric character, at most 63 characters.
fn dns_label(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// The `config` of the profile a cluster agent's claim creates (D6).
fn k8s_config(settings: &K8sSettings) -> Value {
    let mut config = json!({
        "namespace": settings.namespace,
        "image_stable": settings.image_stable,
        "guest_core_url": settings.guest_core_url,
    });
    for (key, value) in [
        ("runtime", &settings.runtime),
        ("storage_class", &settings.storage_class),
        ("snapshot_class", &settings.snapshot_class),
    ] {
        if let Some(value) = value {
            config[key] = Value::String(value.clone());
        }
    }
    config
}

fn check_k8s(metadata: &Metadata) -> Result<(), ThreadsError> {
    let Some(settings) = &metadata.k8s else {
        return Err(invalid(
            "/metadata/k8s",
            "The cluster agent reported no cluster settings.",
        ));
    };
    let identity = metadata.backend_identity.as_str();
    if identity.len() > 512
        || identity
            .strip_prefix("k8s:")
            .is_none_or(|rest| rest.trim().is_empty())
    {
        return Err(invalid(
            "/metadata/backend_identity",
            "The cluster agent reported no cluster identity.",
        ));
    }
    if !dns_label(&settings.namespace) {
        return Err(invalid(
            "/metadata/k8s/namespace",
            "The cluster agent reported a namespace that is not a Kubernetes name.",
        ));
    }
    // The same rules a profile's own settings follow: a thread image, an http(s) address for the
    // guests without credentials, a known runtime.
    validate::validate("k8s", &k8s_config(settings), &json!({}), true)?;
    let url = settings.guest_core_url.as_str();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(invalid(
            "/metadata/k8s/guest_core_url",
            "The cluster agent reported a guest address that is not an http(s) URL.",
        ));
    }
    Ok(())
}

/// A profile name derived from a host name: the first label, lowercase letters, digits and
/// dashes, starting with a letter, at most 34 characters (room for a numeric suffix).
fn derive_name(hostname: &str) -> String {
    let label = hostname.split('.').next().unwrap_or_default();
    let mut name: String = label
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '-'
            }
        })
        .collect();
    name = name.trim_matches('-').to_owned();
    if name.is_empty() {
        name = "machine".to_owned();
    } else if !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        name = format!("m-{name}");
    }
    name.truncate(34);
    let name = name.trim_end_matches('-').to_owned();
    if valid_name(&name) {
        name
    } else {
        "machine".to_owned()
    }
}

/// Whether a profile or a pending pairing already uses `name`.
async fn name_taken(tx: &mut Tx, name: &str, own_token: Option<Uuid>) -> Result<bool, Failure> {
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.runner_profile WHERE name = $1)
             OR EXISTS (SELECT 1 FROM threads.runner_pairing WHERE profile = $1 AND state = 'pending')",
    )
    .bind(name)
    .fetch_one(&mut **tx)
    .await?;
    // A live cloud server reserves its name for the claim of its own token (OV4d).
    Ok(used || super::cloud::repo::reserved(tx, name, own_token).await?)
}

/// The name of a new profile: `wanted` when it is free, else a free name derived from the host
/// name.
async fn free_name(
    tx: &mut Tx,
    wanted: Option<&str>,
    hostname: &str,
    own_token: Option<Uuid>,
) -> Result<String, Failure> {
    if let Some(name) = wanted {
        if !valid_name(name) {
            return Err(invalid(
                "/name",
                "Use lowercase letters, digits and dashes, starting with a letter, up to 40 characters.",
            )
            .into());
        }
        if name_taken(tx, name, own_token).await? {
            return Err(ThreadsError::Conflict(
                "A runner profile or a pairing with this name exists.".to_owned(),
            )
            .into());
        }
        return Ok(name.to_owned());
    }
    let base = derive_name(hostname);
    for n in 1..=50u32 {
        let candidate = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        if !name_taken(tx, &candidate, own_token).await? {
            return Ok(candidate);
        }
    }
    Err(ThreadsError::Conflict("No free runner profile name was found.".to_owned()).into())
}

/// Whether `name` can be adopted: an existing `docker` profile that is not the managed local
/// runner's and was not unpaired (`RunnerRetired`, OV4e). Returns the profile.
pub(crate) fn adoptable(row: Option<repo::ProfileRow>) -> Result<repo::ProfileRow, ThreadsError> {
    let row = row.ok_or_else(|| invalid("/adopt", "No such runner profile."))?;
    if row.retired_at.is_some() {
        return Err(ThreadsError::RunnerRetired);
    }
    if row.kind != "docker" || row.name == local::MANAGED_PROFILE {
        return Err(invalid(
            "/adopt",
            "Only a Docker runner profile can be taken over by a paired machine.",
        ));
    }
    Ok(row)
}

// ---------------------------------------------------------------------------------------------
// The service account

/// The account of a pairing: `runner-<the pairing id's 32 hex digits>`, the single scope
/// `sandbox:admin`, its first token revoked at once so that no token exists until confirmation.
///
/// # Errors
/// `Unavailable`.
pub(crate) async fn create_account(
    deps: &ThreadsDeps,
    pairing_id: Uuid,
) -> Result<(Uuid, String), ThreadsError> {
    let cx = system(deps);
    let accounts = deps.identity.service_accounts();
    let name = format!("runner-{}", pairing_id.simple());
    let scope = "sandbox:admin".parse().map_err(unavailable)?;
    let created = accounts
        .create(
            &cx,
            wrapt_identity::CreateServiceAccount {
                name: name.clone(),
                scopes: vec![scope],
                expires_in_days: None,
            },
        )
        .await
        .map_err(unavailable)?;
    if let Err(e) = accounts.revoke_tokens(&cx, created.id).await {
        revoke_account(deps, created.id).await;
        return Err(unavailable(e));
    }
    Ok((created.id, name))
}

/// Revokes the account of a pairing that was not recorded (compensation). A failure is logged:
/// the account holds no token, so it can do nothing.
pub(crate) async fn revoke_account(deps: &ThreadsDeps, account: Uuid) {
    if let Err(error) = deps
        .identity
        .service_accounts()
        .revoke(&system(deps), account)
        .await
    {
        tracing::warn!(%error, "revoking the service account of an unrecorded pairing failed");
    }
}

// ---------------------------------------------------------------------------------------------
// Recording a pending pairing

/// What a pending pairing is made from (both methods).
#[derive(Debug, Clone)]
pub(crate) struct NewPairing {
    pub(crate) id: Uuid,
    pub(crate) method: RunnerPairingMethod,
    /// The name of a new profile; `None` derives one from the host name.
    pub(crate) name: Option<String>,
    /// The name of the profile to adopt.
    pub(crate) adopt: Option<String>,
    pub(crate) public_key: String,
    pub(crate) fingerprint: String,
    pub(crate) metadata: Metadata,
    pub(crate) address: Option<String>,
    /// The person who typed the code or created the token.
    pub(crate) by: Uuid,
    pub(crate) account_id: Uuid,
    pub(crate) account_name: String,
    /// For a claim: the token's id, so the claim of a cloud server's own token may take the name
    /// the server reserves.
    pub(crate) server_token: Option<Uuid>,
    /// OV4c: the link this pairing records. `None`: an OV4b pairing in direct mode.
    pub(crate) link: Option<NewLink>,
}

/// What a pairing records about its link (OV4c D5, D10).
#[derive(Debug, Clone)]
pub(crate) struct NewLink {
    pub(crate) direction: LinkDirection,
    /// `wrapt_dials`: the `host[:port]` the administrator typed.
    pub(crate) address: Option<String>,
    /// The fingerprint of Wrapt's link key given to the machine.
    pub(crate) wrapt_key_fingerprint: String,
    /// The link versions the machine reported.
    pub(crate) versions: Option<Vec<u16>>,
}

/// Records the pending pairing in the caller's transaction: for a new profile the profile
/// (**disabled**, explicit, from the machine's metadata) and the binding of the pairing's
/// account; for an adoption nothing yet (the old controller keeps the profile). Then the pairing
/// row, the audit row `threads.runner_paired` and the event `threads.runner.changed`.
///
/// # Errors
/// `Conflict` (name taken), `RunnerIdentityChanged` (adoption of another backend), `Invalid`.
pub(crate) async fn record_pending(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    n: &NewPairing,
) -> Result<PairingRow, Failure> {
    let now = cx.now();
    // A pairing that matches a cloud server by key or backend locks the server in the destroy
    // path's order and is refused once the server is being destroyed (OV4d).
    let servers = super::cloud::members::enter(
        tx,
        &n.fingerprint,
        &n.metadata.backend_identity,
        n.server_token,
    )
    .await?;
    let (profile, version): (String, Option<Version>) = match &n.adopt {
        Some(name) => {
            let row = adoptable(repo::get(tx, name, true).await?)?;
            if row.backend_identity.as_deref() != Some(n.metadata.backend_identity.as_str()) {
                return Err(ThreadsError::RunnerIdentityChanged.into());
            }
            (row.name, None)
        }
        None => {
            let name =
                free_name(tx, n.name.as_deref(), &n.metadata.hostname, n.server_token).await?;
            let (kind, config) = match (&n.metadata.kind[..], &n.metadata.k8s) {
                ("k8s", Some(settings)) => ("k8s", k8s_config(settings)),
                _ => (
                    "docker",
                    json!({
                        "host": n.metadata.docker_host,
                        "guest_core_url": GUEST_CORE_URL,
                    }),
                ),
            };
            validate::validate(kind, &config, &json!({}), true)?;
            let cross = cross_thread_of(kind, &n.metadata.capabilities);
            let row = repo::create_explicit(
                tx,
                &Draft {
                    name: name.clone(),
                    kind: kind.to_owned(),
                    config,
                    secret_refs: json!({}),
                    capabilities: n.metadata.capabilities.clone(),
                    backend_identity: Some(n.metadata.backend_identity.clone()),
                    allowed_for: wrapt_threads_api::AllowedFor::default(),
                    cross_thread: cross.to_owned(),
                    // Enabling is a separate step after confirmation; a Docker machine keeps
                    // the shared-daemon acknowledgement of ADR-0117 section 6.
                    enabled: false,
                    by: Some(n.by),
                    server_token: n.server_token,
                },
                now,
            )
            .await?;
            binding::bind(tx, &name, &n.account_name, now).await?;
            let version = version_of(&row)?;
            (name, Some(version))
        }
    };
    super::cloud::members::add(
        tx,
        &servers,
        &profile,
        &n.fingerprint,
        &n.metadata.backend_identity,
        now,
    )
    .await?;
    // The claim of an AWS server's own token is the only sign Wrapt gets that the stack exists.
    for server in &servers {
        if n.server_token.is_some() && server.token_id == n.server_token {
            super::cloud::aws::claimed(service, tx, server, now).await?;
        }
    }
    sqlx::query(
        "INSERT INTO threads.runner_pairing
            (id, profile, adopting, method, state, public_key, fingerprint, hostname, address,
             kind, backend_identity, docker_host, account_id, account_name, created_at, created_by,
             link_direction, link_address, wrapt_key_fingerprint, link_versions, link_state,
             link_changed_at)
         VALUES ($1, $2, $3, $4, 'pending', $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15,
                 $16, $17, $18, $19, $20, $21)",
    )
    .bind(n.id)
    .bind(&profile)
    .bind(n.adopt.is_some())
    .bind(n.method.as_str())
    .bind(&n.public_key)
    .bind(&n.fingerprint)
    .bind(&n.metadata.hostname)
    .bind(&n.address)
    .bind(&n.metadata.kind)
    .bind(&n.metadata.backend_identity)
    .bind(Some(&n.metadata.docker_host).filter(|host| !host.is_empty()))
    .bind(n.account_id)
    .bind(&n.account_name)
    .bind(now)
    .bind(n.by)
    .bind(n.link.as_ref().map(|l| l.direction.as_str()))
    .bind(n.link.as_ref().and_then(|l| l.address.as_deref()))
    .bind(n.link.as_ref().map(|l| l.wrapt_key_fingerprint.as_str()))
    .bind(n.link.as_ref().and_then(|l| l.versions.as_ref()).map(|v| {
        v.iter()
            .filter_map(|&n| i16::try_from(n).ok())
            .collect::<Vec<i16>>()
    }))
    .bind(n.link.as_ref().map(|_| "waiting"))
    .bind(n.link.as_ref().map(|_| now))
    .execute(&mut **tx)
    .await?;
    service
        .record_runner(
            tx,
            &profile,
            version,
            json!({
                "runner": profile,
                "pairing": n.id.to_string(),
                "method": n.method.as_str(),
                "adopting": n.adopt.is_some(),
                "fingerprint": n.fingerprint,
                "hostname": n.metadata.hostname,
            }),
            &changed("paired", Some(&profile), version, n.by),
        )
        .await?;
    get(tx, n.id, false)
        .await?
        .ok_or_else(|| unavailable("pairing row").into())
}

/// A unique violation in the pairing transaction is a name that was taken meanwhile.
pub(crate) fn name_conflict(error: Failure) -> ThreadsError {
    match error {
        Failure::Db(DbError::Conflict { .. }) => ThreadsError::Conflict(
            "A runner profile or a pairing with this name exists.".to_owned(),
        ),
        other => other.into(),
    }
}

/// Writes the audit row `threads.runner_pairing_refused` (outcome failed) in its own transaction.
/// It carries the method, the reason, the profile the caller named and the address, never a
/// code, a token or a key. A failure to write it is logged.
pub(crate) async fn audit_refused(
    deps: &ThreadsDeps,
    cx: &Ctx,
    method: &str,
    reason: &str,
    profile: Option<&str>,
    address: Option<&str>,
) {
    let subject = profile
        .filter(|p| valid_name(p))
        .unwrap_or("pairing")
        .to_owned();
    let details =
        json!({"method": method, "reason": reason, "runner": profile, "address": address});
    let result = retry_tx(&deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
        let (subject, details) = (subject.clone(), details.clone());
        Box::pin(async move {
            audit::record(
                tx,
                AuditDraft::new(
                    AuditCategory::Security,
                    "threads.runner_pairing_refused",
                    AuditOutcome::Failed,
                )
                .subject(
                    super::api::subject_ref(&subject)?,
                    super::api::subject_id(&subject),
                )
                .details(details),
            )
            .await?;
            Ok::<_, Failure>(())
        })
    })
    .await;
    if let Err(error) = result {
        tracing::warn!(?error, "auditing a refused pairing failed");
    }
}

/// Writes a guard audit row (`threads.runner_key_mismatch`, `threads.runner_proof_invalid`,
/// outcome failed) in its own transaction. A failure to write it is logged.
pub(crate) async fn audit_guard(deps: &ThreadsDeps, action: &str, profile: &str, details: Value) {
    let cx = system(deps);
    let subject = if valid_name(profile) {
        profile.to_owned()
    } else {
        "pairing".to_owned()
    };
    let action = action.to_owned();
    let result = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (subject, details, action) = (subject.clone(), details.clone(), action.clone());
        Box::pin(async move {
            audit::record(
                tx,
                AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Failed)
                    .subject(
                        super::api::subject_ref(&subject)?,
                        super::api::subject_id(&subject),
                    )
                    .details(details),
            )
            .await?;
            Ok::<_, Failure>(())
        })
    })
    .await;
    if let Err(error) = result {
        tracing::warn!(?error, "auditing a refused runner request failed");
    }
}

// ---------------------------------------------------------------------------------------------
// The unauthenticated routes (D3, D4)

/// A refusal of a pairing route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingFailure {
    /// The stable code (and with it the status).
    pub code: PairingErrorCode,
    /// What was wrong; never quotes a token, a code or a key.
    pub detail: String,
    /// For `rate_limited`: seconds until another attempt.
    pub retry_after: Option<u64>,
}

impl PairingFailure {
    fn new(code: PairingErrorCode, detail: &str) -> Self {
        Self {
            code,
            detail: detail.to_owned(),
            retry_after: None,
        }
    }
}

impl From<ThreadsError> for PairingFailure {
    fn from(e: ThreadsError) -> Self {
        use PairingErrorCode as C;
        let detail = e.to_string();
        let (code, retry_after) = match &e {
            ThreadsError::PairingTokenInvalid => (C::PairingTokenInvalid, None),
            ThreadsError::PairedHostRefused => (C::PairedHostRefused, None),
            ThreadsError::PairedKindRefused => (C::PairedKindRefused, None),
            ThreadsError::RunnerIdentityChanged => (C::RunnerIdentityChanged, None),
            // A token naming a runner to adopt that was unpaired since (OV4e).
            ThreadsError::Conflict(_) | ThreadsError::RunnerRetired | ThreadsError::ServerState => {
                (C::Conflict, None)
            }
            ThreadsError::Invalid(_) => (C::InvalidRequest, None),
            ThreadsError::NotFound => (C::UnknownPairing, None),
            ThreadsError::RunnerUnconfirmed => (C::RunnerUnconfirmed, None),
            ThreadsError::RateLimited { retry_after_secs } => {
                (C::RateLimited, Some(*retry_after_secs))
            }
            _ => (C::Unavailable, None),
        };
        Self {
            code,
            detail,
            retry_after,
        }
    }
}

impl From<Failure> for PairingFailure {
    fn from(e: Failure) -> Self {
        ThreadsError::from(e).into()
    }
}

fn source_key(source: Option<IpAddr>) -> String {
    source.map_or_else(|| "unknown".to_owned(), limit_key)
}

/// The key a client's address gets in a runner rate limit. IPv4 (and an IPv4-mapped IPv6
/// address) keeps its address; any other IPv6 address gives its `/64`, written
/// `<network>/64`. A `/64` is the smallest prefix an end site's network gets and is controlled
/// by one host or home, and privacy addresses rotate inside it, so a client cannot get a fresh
/// bucket per address; separate customers almost never share one (RS2 D9). Audit rows keep the
/// full address.
pub(crate) fn limit_key(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let mut octets = v6.octets();
            octets[8..].fill(0);
            format!("{}/64", std::net::Ipv6Addr::from(octets))
        }
    }
}

/// Where a status call's per-source limit is keyed: the caller's address, or the pairing whose
/// link carried the call (every link shares the loopback address, RS2 D7).
#[derive(Debug, Clone, Copy)]
pub enum StatusSource {
    /// The source address of the connection; `None` when the server was not given one.
    Addr(Option<IpAddr>),
    /// The pairing whose link the call arrived on.
    Link(Uuid),
}

/// A token row.
pub(crate) struct TokenRow {
    pub(crate) id: Uuid,
    pub(crate) profile: Option<String>,
    pub(crate) adopt: bool,
    pub(crate) created_by: Uuid,
    pub(crate) expires_at: Timestamp,
    pub(crate) used_at: Option<Timestamp>,
    pub(crate) pairing_id: Option<Uuid>,
    pub(crate) key_fingerprint: Option<String>,
}

const TOKEN_COLUMNS: &str =
    "id, profile, adopt, created_by, expires_at, used_at, pairing_id, key_fingerprint";

fn token_row(r: &sqlx::postgres::PgRow) -> Result<TokenRow, sqlx::Error> {
    Ok(TokenRow {
        id: r.try_get("id")?,
        profile: r.try_get("profile")?,
        adopt: r.try_get("adopt")?,
        created_by: r.try_get("created_by")?,
        expires_at: r.try_get("expires_at")?,
        used_at: r.try_get("used_at")?,
        pairing_id: r.try_get("pairing_id")?,
        key_fingerprint: r.try_get("key_fingerprint")?,
    })
}

async fn token_by_hash(tx: &mut Tx, hash: &[u8], lock: bool) -> Result<Option<TokenRow>, Failure> {
    let q = format!(
        "SELECT {TOKEN_COLUMNS} FROM threads.runner_pairing_token WHERE token_hash = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(q))
        .bind(hash)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.as_ref().map(token_row).transpose()?)
}

/// A token row by id (the joiner knows the token by id, not by hash).
pub(crate) async fn token_by_id(
    tx: &mut Tx,
    id: Uuid,
    lock: bool,
) -> Result<Option<TokenRow>, Failure> {
    let q = format!(
        "SELECT {TOKEN_COLUMNS} FROM threads.runner_pairing_token WHERE id = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(q))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.as_ref().map(token_row).transpose()?)
}

/// What the token's current state means for a claim under `fingerprint`.
pub(crate) enum TokenState {
    /// Unknown, expired, or used with another key.
    Refused,
    /// Used with this very key: the same pairing is returned.
    Repeat(Uuid),
    /// Unused and live.
    Fresh(TokenRow),
}

pub(crate) fn judge(row: Option<TokenRow>, fingerprint: &str, now: Timestamp) -> TokenState {
    let Some(row) = row else {
        return TokenState::Refused;
    };
    if row.used_at.is_some() {
        return match (row.pairing_id, row.key_fingerprint.as_deref()) {
            (Some(id), Some(fp)) if fp == fingerprint => TokenState::Repeat(id),
            _ => TokenState::Refused,
        };
    }
    if now.as_jiff() >= row.expires_at.as_jiff() {
        return TokenState::Refused;
    }
    TokenState::Fresh(row)
}

async fn pairing_state(deps: &ThreadsDeps, id: Uuid) -> Result<String, PairingFailure> {
    let cx = system(deps);
    let state = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move { Ok::<_, Failure>(get(tx, id, false).await?.map(|r| r.state)) })
    })
    .await?;
    state.ok_or_else(|| ThreadsError::NotFound.into())
}

/// The link a claim gets (OV4c D5): present only when the machine's signed metadata reports link
/// versions. Wrapt's link key must then be available: a link-capable machine never silently
/// falls into direct mode, so an unavailable key is `service_unavailable` naming the setting.
///
/// One exception (OV4d2 D8): a `k8s` claim whose link key is not available (no `seat_key`, or one
/// that does not open the key) is answered **without** a link and pairs in direct mode, as before
/// the cluster agent reported link versions. Merging that change must alter nothing on an
/// installation without `seat_key`. Docker claims keep the rule above.
async fn claim_link(
    deps: &ThreadsDeps,
    metadata: &Metadata,
) -> Result<Option<(PairingClaimLink, NewLink)>, PairingFailure> {
    let Some(versions) = metadata.link.clone() else {
        return Ok(None);
    };
    let key = match load_or_create(deps).await {
        Ok(key) => key,
        Err(LinkKeyError::NotConfigured | LinkKeyError::DoesNotOpen) if metadata.kind == "k8s" => {
            return Ok(None);
        }
        Err(error) => return Err(ThreadsError::from(error).into()),
    };
    Ok(Some((
        PairingClaimLink {
            direction: LinkDirection::RunnerDials.as_str().to_owned(),
            wrapt_key: key.public_line().to_owned(),
        },
        NewLink {
            direction: LinkDirection::RunnerDials,
            address: None,
            wrapt_key_fingerprint: key.fingerprint().to_owned(),
            versions: Some(versions),
        },
    )))
}

fn token_refused() -> PairingFailure {
    ThreadsError::PairingTokenInvalid.into()
}

/// `POST /runner-pairing/v1/claim`: a machine with a one-time token records a pending pairing.
/// Rate limits come first (per source 10 a minute, instance-wide 60), before any database read;
/// then the signature and the metadata are verified; a repeated claim with the same key returns
/// the same pairing and creates nothing.
///
/// # Errors
/// [`PairingFailure`]: `pairing_token_invalid` (401), `rate_limited` (429), `paired_host_refused`
/// and `paired_kind_refused` (422), `validation_failed`, `conflict`, `runner_identity_changed`
/// (409), `service_unavailable` (503).
pub async fn claim(
    deps: &ThreadsDeps,
    request: &ClaimRequest,
    source: Option<IpAddr>,
) -> Result<PairingClaimResponse, PairingFailure> {
    let cx = system(deps);
    limit(
        deps,
        &format!("threads.runner_pairing:claim:{}", source_key(source)),
        10,
    )
    .await?;
    limit(deps, "threads.runner_pairing:claim:instance", 60).await?;
    let now = cx.now();
    let source_text = source.map(|ip| ip.to_string());
    let verified = match verify_claim(request, system_time(now)) {
        Ok(v) => v,
        Err(ClaimError::Protocol | ClaimError::Encoding | ClaimError::Metadata(_)) => {
            return Err(PairingFailure::new(
                PairingErrorCode::InvalidRequest,
                "the claim is not a valid pair.v1 claim",
            ));
        }
        Err(ClaimError::Expired | ClaimError::Signature) => {
            audit_refused(
                deps,
                &cx,
                "token",
                "claim_invalid",
                None,
                source_text.as_deref(),
            )
            .await;
            return Err(token_refused());
        }
    };
    if let Err(e) = check_claim_metadata(&verified.metadata) {
        let reason = e.reason().unwrap_or("metadata_invalid");
        audit_refused(deps, &cx, "token", reason, None, source_text.as_deref()).await;
        return Err(e.into());
    }
    let fingerprint = verified.public_key.fingerprint();
    let hash = verified.token_hash;

    // Look at the token without a lock first: an unknown token creates no account.
    let first = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move { token_by_hash(tx, &hash, false).await })
    })
    .await?;
    let token = match judge(first, &fingerprint, now) {
        TokenState::Refused => {
            audit_refused(
                deps,
                &cx,
                "token",
                "token_invalid",
                None,
                source_text.as_deref(),
            )
            .await;
            return Err(token_refused());
        }
        TokenState::Repeat(id) => {
            let link = claim_link(deps, &verified.metadata).await?.map(|(a, _)| a);
            return Ok(PairingClaimResponse {
                pairing_id: id.to_string(),
                state: pairing_state(deps, id).await?,
                link,
            });
        }
        TokenState::Fresh(token) => token,
    };
    // Before any account is made: a link-capable machine whose link key is unavailable is told
    // so, and the token stays unused.
    let (answer_link, new_link) = match claim_link(deps, &verified.metadata).await? {
        Some((answer, new)) => (Some(answer), Some(new)),
        None => (None, None),
    };

    let pairing_id = Uuid::now_v7();
    let (account_id, account_name) = create_account(deps, pairing_id).await?;
    let service = Service::new(deps.clone());
    let new = NewPairing {
        id: pairing_id,
        method: RunnerPairingMethod::Token,
        name: token.profile.clone().filter(|_| !token.adopt),
        adopt: token.profile.clone().filter(|_| token.adopt),
        public_key: verified.public_key.line().to_owned(),
        fingerprint: fingerprint.clone(),
        metadata: verified.metadata.clone(),
        address: source_text.clone(),
        by: token.created_by,
        account_id,
        account_name,
        server_token: Some(token.id),
        link: new_link,
    };
    let token_id = token.id;
    let outcome = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (service, cx, new, fingerprint) = (
            service.clone(),
            cx.clone(),
            new.clone(),
            fingerprint.clone(),
        );
        Box::pin(async move {
            // The server this token belongs to (and any server of the same machine) is locked
            // before the token row, in the order a destroy takes them (OV4d); a closed
            // server refuses the claim like an unknown token.
            super::cloud::members::enter(
                tx,
                &fingerprint,
                &new.metadata.backend_identity,
                Some(token_id),
            )
            .await?;
            // The row lock makes two claims of one token race to a single winner.
            let current = token_by_hash(tx, &hash, true).await?;
            match judge(current, &fingerprint, cx.now()) {
                TokenState::Refused => Ok::<_, Failure>(None),
                TokenState::Repeat(id) => Ok(Some(Err(id))),
                TokenState::Fresh(_) => {
                    let row = record_pending(&service, tx, &cx, &new).await?;
                    sqlx::query(
                        "UPDATE threads.runner_pairing_token
                         SET used_at = $2, pairing_id = $3, key_fingerprint = $4 WHERE id = $1",
                    )
                    .bind(token_id)
                    .bind(cx.now())
                    .bind(row.id)
                    .bind(&fingerprint)
                    .execute(&mut **tx)
                    .await?;
                    Ok(Some(Ok(row)))
                }
            }
        })
    })
    .await;
    match outcome {
        Ok(Some(Ok(row))) => Ok(PairingClaimResponse {
            pairing_id: row.id.to_string(),
            state: row.state,
            link: answer_link,
        }),
        Ok(Some(Err(existing))) => {
            // Another claim with this key won the race: ours made an account nobody needs.
            revoke_account(deps, account_id).await;
            Ok(PairingClaimResponse {
                pairing_id: existing.to_string(),
                state: pairing_state(deps, existing).await?,
                link: answer_link,
            })
        }
        Ok(None) => {
            revoke_account(deps, account_id).await;
            audit_refused(
                deps,
                &cx,
                "token",
                "token_invalid",
                None,
                source_text.as_deref(),
            )
            .await;
            Err(token_refused())
        }
        Err(error) => {
            revoke_account(deps, account_id).await;
            let error = name_conflict(error);
            let reason = error.reason().unwrap_or("claim_failed");
            audit_refused(
                deps,
                &cx,
                "token",
                reason,
                token.profile.as_deref(),
                source_text.as_deref(),
            )
            .await;
            Err(error.into())
        }
    }
}

/// `POST /runner-pairing/v1/status`: the state of a pairing, for the machine that holds its key.
/// Rate limited per source (120 a minute) and per pairing (30 a minute) before any database
/// read. A signature that does not verify against the recorded key is `401`.
///
/// A **confirmed** pairing gets a fresh account token (the earlier ones are revoked), the profile
/// and the addresses the machine needs; a pending one never gets a token.
///
/// # Errors
/// [`PairingFailure`]: `unknown_pairing` (404), `pairing_signature_invalid` (401),
/// `rate_limited` (429), `service_unavailable` (503).
pub async fn status(
    deps: &ThreadsDeps,
    request: &StatusRequest,
    source: StatusSource,
) -> Result<StatusResponse, PairingFailure> {
    let key = match source {
        StatusSource::Addr(addr) => format!("threads.runner_pairing:status:{}", source_key(addr)),
        StatusSource::Link(pairing) => format!("threads.runner_pairing:status:link:{pairing}"),
    };
    limit(deps, &key, 120).await?;
    let unknown = || PairingFailure::new(PairingErrorCode::UnknownPairing, "no such pairing");
    let id: Uuid = request.pairing_id.parse().map_err(|_| unknown())?;
    // Over a link, only the pairing that link serves may be asked about: another id is what an
    // unknown one is, before the per-pairing limit and the row read (RS3 D1).
    if let StatusSource::Link(link) = source
        && link != id
    {
        if crate::sandbox::link_mismatch_due(link, system(deps).now().as_jiff().as_second()) {
            tracing::warn!(link = %link, pairing = %id, "a status call named another pairing than its link's");
        }
        return Err(unknown());
    }
    limit(
        deps,
        &format!("threads.runner_pairing:status-pairing:{id}"),
        30,
    )
    .await?;
    let cx = system(deps);
    let row = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move { get(tx, id, false).await })
    })
    .await?
    .ok_or_else(unknown)?;
    verify_status(request, &row.public_key, system_time(cx.now())).map_err(|_| {
        PairingFailure::new(
            PairingErrorCode::PairingSignatureInvalid,
            "the signature does not verify for this pairing",
        )
    })?;
    let answer = |state| StatusResponse {
        state,
        profile: None,
        token: None,
        core_url: None,
        thread_core_url: None,
        thread_console_addr: None,
    };
    match row.state()? {
        RunnerPairingState::Pending => Ok(answer(PairingState::Pending)),
        RunnerPairingState::Cancelled => Ok(answer(PairingState::Cancelled)),
        RunnerPairingState::Replaced => Ok(answer(PairingState::Replaced)),
        RunnerPairingState::Confirmed => {
            // The account's earlier tokens stop working: exactly the new one authenticates. Only
            // the holder of the key gets here (the signature was verified above).
            let issued = deps
                .identity
                .service_accounts()
                .issue_replacing(&cx, row.account_id)
                .await
                .map_err(|e| {
                    tracing::error!(error = %e, "issuing a paired runner's token failed");
                    PairingFailure::from(ThreadsError::Unavailable)
                })?;
            let settings = deps.pairing.settings();
            Ok(StatusResponse {
                state: PairingState::Confirmed,
                profile: Some(row.profile.clone()),
                token: Some(issued.token),
                core_url: settings.core_url.clone(),
                thread_core_url: settings.thread_core_url.clone(),
                thread_console_addr: settings.thread_console_addr.clone(),
            })
        }
    }
}

#[cfg(test)]
mod limit_key_tests {
    use std::net::IpAddr;

    use super::limit_key;

    fn key(text: &str) -> String {
        limit_key(text.parse::<IpAddr>().unwrap())
    }

    #[test]
    fn two_ipv6_addresses_in_one_slash_64_share_a_key() {
        assert_eq!(
            key("2001:db8:1:2::1"),
            key("2001:db8:1:2:aaaa:bbbb:cccc:dddd")
        );
        assert_eq!(key("2001:db8:1:2::1"), "2001:db8:1:2::/64");
    }

    #[test]
    fn two_slash_64s_have_two_keys() {
        assert_ne!(key("2001:db8:1:2::1"), key("2001:db8:1:3::1"));
    }

    #[test]
    fn an_ipv4_mapped_address_keys_as_its_ipv4_address() {
        assert_eq!(key("::ffff:192.0.2.1"), "192.0.2.1");
    }

    #[test]
    fn ipv4_is_the_address() {
        assert_eq!(key("192.0.2.7"), "192.0.2.7");
    }
}
