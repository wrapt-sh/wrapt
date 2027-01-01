//! The checks before a move (OV4f plan D5, D7, D13): the sign-in check with names, the
//! worktree-runner check, the key self-check, the estimate and what will pause. Everything runs
//! on the source while it is still normal (the attempt is a `draft`); nothing here changes
//! anything except the administrator's own decisions, the provider tests and a deactivation.
//!
//! [`ChecksReport::passes`] is the evaluation the start route calls again, server-side, when the
//! administrator presses Start.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_identity::move_check::{MoveSignInCheck, MoveTarget, MoveTargetProvider};
use wrapt_loops_api::{ListLoops, LoopStatus};
use wrapt_relocation::checks::{
    DraftAttempt, NewProviderTest, begin_provider_test, decide_thread, draft_attempt,
    finish_provider_test, pending_provider_test, thread_decisions,
};
use wrapt_relocation::crypto::Sealer;
use wrapt_relocation_api::protocol::TargetFactsV1;
use wrapt_relocation_api::{BucketEntry, ThreadDecision};
use wrapt_threads_api::{HostThreadOpen, ThreadsService};

use crate::Platform;
use crate::relocation::keys::KeysReport;

/// The bytes the move copies per second, for the downtime estimate (plan D13).
const BYTES_PER_SECOND: u64 = 20_000_000;
/// What the move costs besides copying: the freeze, the restore checks and the switch.
const FIXED_SECONDS: u64 = 120;
/// "Connected people" are those with a session seen this recently.
const CONNECTED_WITHIN_SECS: i64 = 15 * 60;

/// Why a check could not run or an action was refused.
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    /// There is no attempt in `draft`: connect a target first.
    #[error("there is no move being prepared")]
    NotDraft,
    /// The draft has no target yet.
    #[error("the new server is not connected")]
    NoTarget,
    /// The provider cannot be tested at the new address.
    #[error("that provider cannot be tested at the new address")]
    NotTestable,
    /// The thread is not one of the open host threads.
    #[error("that thread is not an open thread on a worktree runner")]
    UnknownThread,
    /// The seal key is missing or invalid; the message names the setting.
    #[error("{0}")]
    SealKey(String),
    /// A service refused (not found, forbidden).
    #[error("refused")]
    Refused,
    /// Something failed; the message has no personal data.
    #[error("the checks could not run: {0}")]
    Failed(String),
}

fn failed(error: impl std::fmt::Display) -> CheckError {
    tracing::warn!(%error, "a move check could not run");
    CheckError::Failed("a service did not answer".to_owned())
}

/// The worktree-runner check (plan D13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeCheck {
    /// The open threads on a host runner profile.
    pub threads: Vec<HostThreadOpen>,
    /// The decisions made so far, by thread key.
    pub decisions: BTreeMap<String, ThreadDecision>,
}

impl WorktreeCheck {
    /// The threads that still need a decision.
    #[must_use]
    pub fn undecided(&self) -> Vec<&HostThreadOpen> {
        self.threads
            .iter()
            .filter(|t| !self.decisions.contains_key(&t.key))
            .collect()
    }

    /// Whether every listed thread has a decision.
    #[must_use]
    pub fn passes(&self) -> bool {
        self.undecided().is_empty()
    }
}

/// The size of what moves and how long it takes (a display, never a gate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Estimate {
    /// `pg_database_size` of the database.
    pub database_bytes: u64,
    /// Every registered bucket: objects and bytes.
    pub buckets: Vec<BucketEntry>,
    /// The installed plugin files.
    pub plugin_store_bytes: u64,
    /// The sum of the three.
    pub total_bytes: u64,
    /// About this many minutes of downtime.
    pub downtime_minutes: u64,
}

/// `(bytes ÷ 20 MB/s) + 2 minutes`, rounded up to whole minutes.
#[must_use]
pub fn downtime_minutes(total_bytes: u64) -> u64 {
    (total_bytes / BYTES_PER_SECOND + FIXED_SECONDS).div_ceil(60)
}

/// What will pause while the instance is frozen (plan D13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pauses {
    /// Threads that are not over.
    pub open_threads: u64,
    /// Threads with an agent or a machine at work.
    pub running_threads: u64,
    /// Loops that are active.
    pub active_loops: u64,
    /// Jobs waiting, by queue (queues with nothing waiting are left out).
    pub queued_jobs: Vec<(String, u64)>,
    /// People with a session seen in the last 15 minutes.
    pub connected_people: u64,
}

/// The paired runners and whether they can follow (OV4g, plan D5): an information card, never a
/// gate. `follow` is false when the new server answered `wrapt_dials` (or nothing) in `hello`
/// while this server has paired runners: they are then told `wrapt_dials` and wait to be dialed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnersCheck {
    /// The confirmed paired runners and the direction each is linked in now.
    pub runners: Vec<wrapt_threads_api::PairedRunnerLink>,
    /// Whether the runners can follow the move.
    pub follow: bool,
    /// Why not (`target_does_not_accept_runners`).
    pub reason: Option<&'static str>,
}

/// The reason code of a target that does not accept runner connections.
pub const RUNNERS_CANNOT_FOLLOW: &str = "target_does_not_accept_runners";

/// The runners card for `runners` against what the target said it accepts. `None` when there
/// are no paired runners: nothing to show.
#[must_use]
pub fn runners_check(
    runners: Vec<wrapt_threads_api::PairedRunnerLink>,
    target: Option<&wrapt_relocation_api::protocol::RunnerLinksV1>,
) -> Option<RunnersCheck> {
    if runners.is_empty() {
        return None;
    }
    let accepts = target.is_some_and(wrapt_relocation_api::protocol::RunnerLinksV1::runners_dial);
    Some(RunnersCheck {
        runners,
        follow: accepts,
        reason: (!accepts).then_some(RUNNERS_CANNOT_FOLLOW),
    })
}

/// Something that stays behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotMoved {
    /// A stable code for the screen.
    pub kind: &'static str,
    /// What to tell the administrator.
    pub detail: String,
}

/// Everything the page shows before Start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksReport {
    /// The attempt (a draft).
    pub attempt: Uuid,
    /// The new server's origin.
    pub target_origin: String,
    /// Who is locked out at the new address.
    pub sign_in: MoveSignInCheck,
    /// The open host threads and the decisions.
    pub worktree: WorktreeCheck,
    /// Whether this server can read its own encrypted data.
    pub keys: KeysReport,
    /// What moves and for how long.
    pub estimate: Estimate,
    /// A server keeps its files in an object store or does not say what it has free: nobody
    /// checks whether the copy fits there.
    pub space_unknown: bool,
    /// The new server does not say how much room its database has.
    pub database_space_unknown: bool,
    /// What pauses.
    pub pauses: Pauses,
    /// What stays behind.
    pub does_not_move: Vec<NotMoved>,
    /// The paired runners and whether they follow; `None` without paired runners.
    pub runners: Option<RunnersCheck>,
    /// What a move to a computer leaves without a public address (OV4g plan D8); `None` for a move
    /// to a server. Information, never a gate.
    pub to_computer: Option<ToComputerCheck>,
}

/// The plugins that take requests from outside, by module namespace, plugin id and what the page
/// shows: they stop receiving on a computer without a public address (ADR-0123 section 1).
const NEED_PUBLIC_ADDRESS: [(&str, &str, &str); 5] = [
    ("revenue", "revenue", "Revenue Analytics (Stripe webhooks)"),
    ("web", "web-analytics", "Web Analytics (the collector)"),
    (
        "product",
        "product-analytics",
        "Product Analytics (the collector)",
    ),
    ("ab", "ab-tests", "A/B Tests (flag delivery)"),
    (
        "tasks",
        "tasks",
        "Tasks (GitHub App events and Google Calendar push)",
    ),
];

/// The reason code of a runner that has no address to dial: it needs the relay.
pub const RUNNER_NEEDS_RELAY: &str = "needs_relay";

/// What a move to a computer leaves behind (plan D8): two information cards.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToComputerCheck {
    /// The enabled plugins that need a public address: plugin id and name.
    pub plugins_need_public_address: Vec<(String, String)>,
    /// The confirmed runners that have no address to dial: name and reason.
    pub runners_cannot_follow: Vec<(String, &'static str)>,
}

/// Whether the move may start as far as the checks go: nobody is blocked and an admin has a way
/// in, every open host thread has a decision, and every store can be read with its key.
#[must_use]
pub fn checks_pass(sign_in: &MoveSignInCheck, worktree: &WorktreeCheck, keys: &KeysReport) -> bool {
    !sign_in.blocks() && worktree.passes() && keys.passes()
}

impl ChecksReport {
    /// [`checks_pass`] over this report.
    #[must_use]
    pub fn passes(&self) -> bool {
        checks_pass(&self.sign_in, &self.worktree, &self.keys)
    }
}

/// The sizes of the files under `dir`, summed. A missing directory is empty.
fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                total += entry.metadata().map_or(0, |m| m.len());
            }
        }
    }
    total
}

impl Platform {
    pub(super) fn threads_service(&self) -> Arc<dyn ThreadsService> {
        wrapt_threads::service(crate::modules::threads::deps(self))
    }

    /// The seal key of this server (the provider tests seal their PKCE verifier with it).
    fn move_sealer(&self) -> Result<Sealer, CheckError> {
        self.relocation
            .seal_key_required(&self.env_name)
            .map(Sealer::new)
            .map_err(|e| CheckError::SealKey(e.to_string()))
    }

    /// The draft attempt with its target (`connect` ran), or why there is none.
    async fn draft_with_target(
        &self,
        cx: &Ctx,
    ) -> Result<(DraftAttempt, String, TargetFactsV1), CheckError> {
        let draft = draft_attempt(&self.db, cx)
            .await
            .map_err(failed)?
            .ok_or(CheckError::NotDraft)?;
        let origin = draft.target_origin.clone().ok_or(CheckError::NoTarget)?;
        let facts = draft.target_facts.clone().ok_or(CheckError::NoTarget)?;
        Ok((draft, origin, facts))
    }

    /// The target as identity's check wants it.
    fn move_target(origin: &str, facts: &TargetFactsV1) -> MoveTarget {
        MoveTarget {
            origin: origin.to_owned(),
            password: facts.sign_in.password,
            passkey: facts.sign_in.passkey,
            magic_link: facts.sign_in.magic_link,
            file_providers: facts
                .file_providers
                .iter()
                .map(|p| MoveTargetProvider {
                    kind: p.kind.clone(),
                    slug: p.slug.clone(),
                    issuer: p.issuer.clone(),
                    client_id: p.client_id.clone(),
                })
                .collect(),
        }
    }

    pub(super) async fn sign_in_check(
        &self,
        cx: &Ctx,
        draft: &DraftAttempt,
        origin: &str,
        facts: &TargetFactsV1,
    ) -> Result<MoveSignInCheck, CheckError> {
        let tested = wrapt_relocation::checks::passed_providers(&self.db, cx, draft.id, origin)
            .await
            .map_err(failed)?;
        self.identity
            .move_sign_in_check(cx, &Self::move_target(origin, facts), &tested)
            .await
            .map_err(|e| match e {
                wrapt_identity::IdentityError::NotFound => CheckError::Refused,
                other => failed(other),
            })
    }

    async fn worktree_check(&self, cx: &Ctx, attempt: Uuid) -> Result<WorktreeCheck, CheckError> {
        let threads = match self.threads_service().host_threads_open(cx).await {
            Ok(threads) => threads,
            Err(wrapt_threads_api::ThreadsError::Disabled) => Vec::new(),
            Err(wrapt_threads_api::ThreadsError::Forbidden) => return Err(CheckError::Refused),
            Err(error) => return Err(failed(error)),
        };
        let decisions = thread_decisions(&self.db, cx, attempt)
            .await
            .map_err(failed)?;
        Ok(WorktreeCheck { threads, decisions })
    }

    pub(crate) async fn estimate(&self, cx: &Ctx) -> Result<Estimate, CheckError> {
        let mut tx = wrapt_db::Tx::begin(&self.db, wrapt_relocation::SCHEMA, cx)
            .await
            .map_err(failed)?;
        let size: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
            .fetch_one(&mut *tx)
            .await
            .map_err(failed)?;
        tx.rollback().await.map_err(failed)?;
        let database_bytes = u64::try_from(size).unwrap_or(0);
        let buckets = if self.files.store.is_available() {
            self.files
                .inventory
                .usage(self.files.store.as_ref())
                .await
                .map_err(failed)?
        } else {
            Vec::new()
        };
        let store =
            std::path::PathBuf::from(self.settings.get(&crate::services::plugins::STORE_DIR));
        let plugin_store_bytes = tokio::task::spawn_blocking(move || dir_bytes(&store))
            .await
            .map_err(failed)?;
        let total_bytes =
            database_bytes + plugin_store_bytes + buckets.iter().map(|b| b.bytes).sum::<u64>();
        Ok(Estimate {
            database_bytes,
            buckets,
            plugin_store_bytes,
            total_bytes,
            downtime_minutes: downtime_minutes(total_bytes),
        })
    }

    async fn pauses(&self, cx: &Ctx) -> Result<Pauses, CheckError> {
        let counts = match self
            .threads_service()
            .counts(cx, wrapt_threads_api::CountThreads::default())
            .await
        {
            Ok(counts) => Some(counts),
            Err(wrapt_threads_api::ThreadsError::Disabled) => None,
            Err(error) => return Err(failed(error)),
        };
        let mut active_loops = 0_u64;
        if let Some(loops) = self.loops_link.service() {
            let mut cursor = None;
            loop {
                let page = match loops
                    .list(
                        cx,
                        ListLoops {
                            status: Some(LoopStatus::Active),
                            project: Some("all".to_owned()),
                            limit: Some(100),
                            cursor: cursor.take(),
                            ..ListLoops::default()
                        },
                    )
                    .await
                {
                    Ok(page) => page,
                    Err(wrapt_loops_api::LoopsError::Disabled) => break,
                    Err(error) => return Err(failed(error)),
                };
                active_loops += page.items.len() as u64;
                match page.next_cursor {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
        }
        let queued_jobs = match self.late_jobs.get() {
            Some(jobs) => jobs
                .queue_statuses(&self.db, cx)
                .await
                .map_err(failed)?
                .into_iter()
                .filter_map(|q| {
                    let waiting = u64::try_from(q.available + q.retryable).unwrap_or(0);
                    (waiting > 0).then_some((q.name, waiting))
                })
                .collect(),
            None => Vec::new(),
        };
        let since = wrapt_core::Timestamp::from_jiff(
            cx.now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(CONNECTED_WITHIN_SECS))
                .unwrap_or_else(|_| cx.now().as_jiff()),
        );
        let connected_people = self
            .identity
            .people_seen_since(cx, since)
            .await
            .map_err(failed)?;
        Ok(Pauses {
            open_threads: counts
                .as_ref()
                .map_or(0, |c| u64::try_from(c.open).unwrap_or(0)),
            running_threads: counts
                .as_ref()
                .map_or(0, |c| u64::try_from(c.running).unwrap_or(0)),
            active_loops,
            queued_jobs,
            connected_people,
        })
    }

    async fn does_not_move(&self) -> Vec<NotMoved> {
        let mut out = Vec::new();
        if self.clickhouse.is_some() {
            out.push(NotMoved {
                kind: "clickhouse",
                detail: "Analytics data in ClickHouse is not moved. Point the new server at the same ClickHouse, or move it yourself.".to_owned(),
            });
        }
        let names: Vec<String> = self
            .identity
            .effective_providers()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|p| {
                p.enabled && p.credential_source == wrapt_identity::CredentialSource::Config
            })
            .map(|p| p.display_name)
            .collect();
        if !names.is_empty() {
            out.push(NotMoved {
                kind: "file_providers",
                detail: format!(
                    "{} sign-in is set in this server's configuration file. The new server uses its own file.",
                    names.join(", ")
                ),
            });
        }
        out.push(NotMoved {
            kind: "file_settings",
            detail: "Settings that come from the configuration file, such as the mail transport, stay on each server. The new server uses its own.".to_owned(),
        });
        out.push(NotMoved {
            kind: "browser_sessions",
            detail: "Everyone signs in again at the new address.".to_owned(),
        });
        out
    }

    /// Runs every check of the move for the admin `cx` (plan D5, D7, D13).
    ///
    /// # Errors
    /// [`CheckError`].
    pub async fn move_checks(&self, cx: &Ctx) -> Result<ChecksReport, CheckError> {
        let (draft, origin, facts) = self.draft_with_target(cx).await?;
        let sign_in = self.sign_in_check(cx, &draft, &origin, &facts).await?;
        let worktree = self.worktree_check(cx, draft.id).await?;
        let keys = self.key_report().await.map_err(failed)?;
        let estimate = self.estimate(cx).await?;
        let pauses = self.pauses(cx).await?;
        let runners = self.runners_check(cx, &facts).await?;
        let to_computer = self.to_computer_check(cx, draft.id).await?;
        Ok(ChecksReport {
            attempt: draft.id,
            target_origin: origin,
            sign_in,
            worktree,
            keys,
            estimate,
            space_unknown: self.space_is_unknown(&facts),
            database_space_unknown: facts.computer.and_then(|c| c.database).is_none(),
            pauses,
            does_not_move: self.does_not_move().await,
            runners,
            to_computer,
        })
    }

    /// The cards of a move to a computer; `None` when the attempt reaches its target another way.
    async fn to_computer_check(
        &self,
        cx: &Ctx,
        attempt: Uuid,
    ) -> Result<Option<ToComputerCheck>, CheckError> {
        let row = self.move_attempts().get(attempt).await.map_err(failed)?;
        if row.is_none_or(|row| row.via_or_https() != wrapt_relocation_api::Via::Reverse) {
            return Ok(None);
        }
        let plugins_need_public_address = NEED_PUBLIC_ADDRESS
            .iter()
            .filter(|(module, _, _)| self.plugin_gate.module_enabled(module))
            .map(|(_, plugin, name)| ((*plugin).to_owned(), (*name).to_owned()))
            .collect();
        let runners = match self.threads_service().runners_without_address(cx).await {
            Ok(runners) => runners,
            Err(wrapt_threads_api::ThreadsError::Disabled) => Vec::new(),
            Err(wrapt_threads_api::ThreadsError::Forbidden) => return Err(CheckError::Refused),
            Err(error) => return Err(failed(error)),
        };
        Ok(Some(ToComputerCheck {
            plugins_need_public_address,
            runners_cannot_follow: runners
                .into_iter()
                .map(|r| (r.name, RUNNER_NEEDS_RELAY))
                .collect(),
        }))
    }

    async fn runners_check(
        &self,
        cx: &Ctx,
        facts: &TargetFactsV1,
    ) -> Result<Option<RunnersCheck>, CheckError> {
        let runners = match self.threads_service().paired_runner_links(cx).await {
            Ok(runners) => runners,
            Err(wrapt_threads_api::ThreadsError::Disabled) => Vec::new(),
            Err(wrapt_threads_api::ThreadsError::Forbidden) => return Err(CheckError::Refused),
            Err(error) => return Err(failed(error)),
        };
        Ok(runners_check(runners, facts.runner_links.as_ref()))
    }

    /// Whether the checks that gate the start pass now: the start route calls it on the server
    /// whatever the page showed (plan D13).
    ///
    /// # Errors
    /// [`CheckError`].
    pub async fn move_checks_pass(&self, cx: &Ctx) -> Result<bool, CheckError> {
        let (draft, origin, facts) = self.draft_with_target(cx).await?;
        let sign_in = self.sign_in_check(cx, &draft, &origin, &facts).await?;
        let worktree = self.worktree_check(cx, draft.id).await?;
        let keys = self.key_report().await.map_err(failed)?;
        Ok(checks_pass(&sign_in, &worktree, &keys))
    }

    /// What the start route needs besides the checks passing: whether `admin` has a sign-in
    /// method the move gate keeps open (every sign-in, sign-out and step-up flow stays allowed
    /// while moving, so any current method counts), so Cancel, Retry and Switch stay reachable
    /// when the step-up expires.
    ///
    /// # Errors
    /// [`CheckError`].
    pub async fn move_start_guard(
        &self,
        cx: &Ctx,
        admin: wrapt_core::id::UserId,
    ) -> Result<(bool, bool), CheckError> {
        let (draft, origin, facts) = self.draft_with_target(cx).await?;
        let sign_in = self.sign_in_check(cx, &draft, &origin, &facts).await?;
        let worktree = self.worktree_check(cx, draft.id).await?;
        let keys = self.key_report().await.map_err(failed)?;
        let has_method = sign_in
            .people
            .iter()
            .any(|p| p.user_id == admin && !p.current.is_empty());
        Ok((checks_pass(&sign_in, &worktree, &keys), has_method))
    }

    /// Records the administrator's decision about an open host thread.
    ///
    /// # Errors
    /// [`CheckError::UnknownThread`] when `key` is not one of the open host threads.
    pub async fn decide_move_thread(
        &self,
        cx: &Ctx,
        key: &str,
        decision: ThreadDecision,
    ) -> Result<(), CheckError> {
        let draft = draft_attempt(&self.db, cx)
            .await
            .map_err(failed)?
            .ok_or(CheckError::NotDraft)?;
        let open = self
            .threads_service()
            .host_threads_open(cx)
            .await
            .map_err(|e| match e {
                wrapt_threads_api::ThreadsError::Forbidden => CheckError::Refused,
                other => failed(other),
            })?;
        if !open.iter().any(|t| t.key == key) {
            return Err(CheckError::UnknownThread);
        }
        decide_thread(&self.db, cx, draft.id, key, decision)
            .await
            .map_err(failed)
    }

    /// Deactivates a person from the sign-in check (admin and step-up; identity refuses the last
    /// admin and the system user).
    ///
    /// # Errors
    /// [`CheckError::Refused`] when identity refuses; the draft must exist.
    pub async fn deactivate_for_move(
        &self,
        cx: &Ctx,
        user: wrapt_core::id::UserId,
    ) -> Result<(), CheckError> {
        draft_attempt(&self.db, cx)
            .await
            .map_err(failed)?
            .ok_or(CheckError::NotDraft)?;
        self.identity
            .set_status(cx, user, wrapt_identity::UserStatus::Deactivated)
            .await
            .map(|_| ())
            .map_err(|e| match e {
                wrapt_identity::IdentityError::Conflict(_)
                | wrapt_identity::IdentityError::NotFound => CheckError::Refused,
                other => failed(other),
            })
    }
}

/// What the source hands to the target for a provider test the target finishes with its own file
/// credentials (plan D7): the state and the PKCE verifier, which only travels sealed.
#[derive(Clone, PartialEq, Eq)]
pub struct TargetTestSecrets {
    /// The provider's slug on the target.
    pub provider_slug: String,
    /// The OIDC `state` of the test.
    pub state: String,
    verifier: String,
}

impl std::fmt::Debug for TargetTestSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TargetTestSecrets")
            .field("provider_slug", &self.provider_slug)
            .finish_non_exhaustive()
    }
}

impl TargetTestSecrets {
    /// The `POST receives/{id}/provider-tests` body: the verifier encrypted under the session's
    /// `k_wrap`, bound to the state.
    ///
    /// # Errors
    /// A crypto failure.
    pub fn request(
        &self,
        k_wrap: &wrapt_relocation::crypto::Key32,
    ) -> Result<wrapt_relocation_api::protocol::ProviderTestRequestV1, CheckError> {
        wrapt_relocation::checks::provider_test_request(
            k_wrap,
            &self.provider_slug,
            &self.state,
            &self.verifier,
        )
        .map_err(failed)
    }
}

/// What a started provider test gives the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTestStart {
    /// Where the browser goes to approve the test at the provider.
    pub authorize_url: String,
    /// The address the provider will send the browser to (at the new server).
    pub redirect_uri: String,
    /// Which side exchanges the code: `source` (the credentials move with the bundle) or
    /// `target` (the new server's own file credentials).
    pub finishes_on: &'static str,
    /// For `target`: what the connection to the new server sends it (Groups D and E).
    pub target_request: Option<TargetTestSecrets>,
}

/// How a provider test callback ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderTestOutcome {
    /// The state is unknown, expired or used: nothing was recorded.
    Refused,
    /// The provider accepted the new address and the credentials.
    Passed,
    /// The provider did not; the reason is recorded and shown.
    Failed(&'static str),
}

impl Platform {
    /// Starts the test of provider `provider` at the new address (plan D7).
    ///
    /// # Errors
    /// [`CheckError::NotTestable`] when the sign-in check does not list the provider as testable
    /// there; [`CheckError::NotDraft`], [`CheckError::NoTarget`], [`CheckError::SealKey`].
    pub async fn start_move_provider_test(
        &self,
        cx: &Ctx,
        provider: Uuid,
    ) -> Result<ProviderTestStart, CheckError> {
        let (draft, origin, facts) = self.draft_with_target(cx).await?;
        let sealer = self.move_sealer()?;
        let check = self.sign_in_check(cx, &draft, &origin, &facts).await?;
        let known = check
            .providers
            .iter()
            .find(|p| p.id == provider && p.testable)
            .ok_or(CheckError::NotTestable)?;
        let start = self
            .identity
            .move_test_authorize(cx, provider, &origin)
            .await
            .map_err(|e| match e {
                wrapt_identity::IdentityError::NotFound => CheckError::Refused,
                other => failed(other),
            })?;
        begin_provider_test(
            &self.db,
            cx,
            &sealer,
            &NewProviderTest {
                attempt: draft.id,
                provider,
                origin: &origin,
                state: &start.state,
                verifier: &start.verifier,
            },
        )
        .await
        .map_err(failed)?;
        let on_target = known.file_configured;
        Ok(ProviderTestStart {
            authorize_url: start.authorize_url,
            redirect_uri: start.redirect_uri,
            finishes_on: if on_target { "target" } else { "source" },
            target_request: on_target.then(|| TargetTestSecrets {
                provider_slug: known.slug.clone(),
                state: start.state,
                verifier: start.verifier,
            }),
        })
    }

    /// The callback of a provider test on the source (a database provider): validates the
    /// `state`, exchanges the `code` with the redirect at the new address and records the result.
    ///
    /// # Errors
    /// [`CheckError::SealKey`] or a failed service; an unknown state is
    /// [`ProviderTestOutcome::Refused`], not an error.
    pub async fn finish_move_provider_test(
        &self,
        code: Option<&str>,
        state: &str,
        provider_error: bool,
    ) -> Result<ProviderTestOutcome, CheckError> {
        let cx = Ctx::system("relocation.provider_test", Arc::clone(&self.clock));
        let sealer = self.move_sealer()?;
        let Some(pending) = pending_provider_test(&self.db, &cx, &sealer, state)
            .await
            .map_err(failed)?
        else {
            return Ok(ProviderTestOutcome::Refused);
        };
        let (passed, detail): (bool, &'static str) = match (provider_error, code) {
            (true, _) | (false, None) => (false, "The provider did not approve the test."),
            (false, Some(code)) => match self
                .identity
                .move_test_exchange(
                    pending.provider_id,
                    &pending.origin,
                    code,
                    &pending.verifier,
                )
                .await
            {
                Ok(()) => (true, ""),
                Err(failure) => (false, failure.detail()),
            },
        };
        finish_provider_test(
            &self.db,
            &cx,
            pending.id,
            passed,
            (!passed).then_some(detail),
        )
        .await
        .map_err(failed)?;
        Ok(if passed {
            ProviderTestOutcome::Passed
        } else {
            ProviderTestOutcome::Failed(detail)
        })
    }

    /// Records the result the target reported for a provider test it finished with its own
    /// credentials (Groups D and E carry it over the authenticated channel). A result for a test
    /// that is not pending is ignored.
    ///
    /// # Errors
    /// [`CheckError::SealKey`] or a failed service.
    pub async fn record_target_provider_result(
        &self,
        state: &str,
        passed: bool,
        detail: Option<&str>,
    ) -> Result<bool, CheckError> {
        let cx = Ctx::system("relocation.provider_test", Arc::clone(&self.clock));
        let sealer = self.move_sealer()?;
        let Some(pending) = pending_provider_test(&self.db, &cx, &sealer, state)
            .await
            .map_err(failed)?
        else {
            return Ok(false);
        };
        finish_provider_test(&self.db, &cx, pending.id, passed, detail)
            .await
            .map_err(failed)
    }
}

impl Platform {
    /// The inputs of a bundle's manifest that live on the attempt (OV4f D4): the queues the
    /// freeze paused, and the people whose way in at the new address is a one-time link, from
    /// the sign-in check over the target's reported state. Works in any state of the attempt.
    pub(crate) async fn export_facts(
        &self,
        cx: &Ctx,
        attempt: Uuid,
    ) -> Result<(Vec<String>, Vec<String>), CheckError> {
        let inputs = wrapt_relocation::checks::attempt_export_inputs(&self.db, cx, attempt)
            .await
            .map_err(failed)?;
        let (Some(origin), Some(facts)) = (inputs.target_origin, inputs.target_facts) else {
            return Ok((inputs.queues_paused_by_move, Vec::new()));
        };
        let draft = DraftAttempt {
            id: attempt,
            target_origin: Some(origin.clone()),
            target_facts: Some(facts.clone()),
        };
        let check = self.sign_in_check(cx, &draft, &origin, &facts).await?;
        let users = check
            .link_users()
            .iter()
            .map(|u| u.as_uuid().to_string())
            .collect();
        Ok((inputs.queues_paused_by_move, users))
    }
}
