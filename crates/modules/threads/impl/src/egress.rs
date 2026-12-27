//! The minimal egress directory of Threads (plan D12; reduced, because the
//! VM is a regular dev machine with internet access).
//!
//! Threads keeps a directory for two readers only: the server-side internet tools
//! (`internet.fetch`, `internet.search` ask [`policy_for_subject`](EgressDirectory::policy_for_subject)
//! for a thread's subject) and AG3's `/sandbox/{id}/session` route.
//!
//! * [`ThreadsEgress`] implements [`EgressDirectory`]; the composition root registers it with
//!   `AppBuilder::egress_directory`.
//! * [`policy_inputs`] turns a thread's facts into [`PolicyInputs`]: the global lists plus the
//!   `egress` entries of the thread's repositories. The thread machine has direct internet access
//!   whatever data classes its owner holds (plan threads-ux-v2 D4), so
//!   no restricted class closes the open web. There are no driver hosts and no per-thread
//!   exceptions.
//! * [`record_denials`](EgressDirectory::record_denials) accepts and ignores: Threads records no
//!   egress denials and no denial feeds containment.

use std::collections::HashMap;
use std::net::IpAddr;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClassSet;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_egress_api::internal::{EgressDenial, Integrations, SandboxEgress};
use wrapt_egress_api::{
    DirectoryError, EffectivePolicy, EgressDirectory, GlobalLists, HostPattern, PolicyInputs,
};
use wrapt_threads_api::ThreadsError;

use crate::service::Failure;
use crate::{SCHEMA, ThreadsDeps};

/// The sandbox states in which a machine can send traffic and has an address worth matching:
/// from `booting` on (cloning and repo setup need the global allow-list before `ready`),
/// through resume and the flush of a suspend. Suspended, terminated and failed machines are not
/// listed, nor is one that has no address bound yet (plan D12).
const LIVE_STATES: &[&str] = &["booting", "ready", "resuming", "suspending"];

/// What decides a thread's policy.
#[derive(Debug, Clone)]
pub struct PolicyFacts {
    /// The `egress` entries of the thread's repositories, as reported at provisioning.
    pub repo_entries: Vec<String>,
    /// Whether the machine reaches the open web: always for a thread a person starts
    /// (threads-ux-v2 D4); a loop run's thread keeps what its run decided (AG6d).
    pub open_web: bool,
}

fn patterns<I, S>(items: I) -> Vec<HostPattern>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    items
        .into_iter()
        .filter_map(|text| match HostPattern::parse(text.as_ref().trim()) {
            Ok(pattern) => Some(pattern),
            Err(_) => {
                // A malformed entry never widens the policy and never fails the poll.
                tracing::warn!("an egress entry is not a valid host pattern and is ignored");
                None
            }
        })
        .collect()
}

/// The policy inputs of a thread: repo entries and an open web that no class closes (plan D12;
/// threads-ux-v2 D4; a loop run's thread keeps its run's choice). No driver hosts, no exceptions.
#[must_use]
pub fn policy_inputs(facts: &PolicyFacts) -> PolicyInputs {
    PolicyInputs {
        repo_entries: patterns(&facts.repo_entries),
        driver_entries: Vec::new(),
        exceptions: Vec::new(),
        restricted: DataClassSet::new(),
        open_web_requested: facts.open_web,
    }
}

/// The effective policy of `facts`, from the checked-in lists.
#[must_use]
pub fn effective_policy(facts: &PolicyFacts) -> EffectivePolicy {
    EffectivePolicy::compute(&GlobalLists::builtin(), &policy_inputs(facts))
}

/// The repositories' egress entries of `threads`, by thread.
async fn load(
    tx: &mut wrapt_db::Tx,
    threads: &[Uuid],
) -> Result<HashMap<Uuid, Vec<String>>, sqlx::Error> {
    let mut by: HashMap<Uuid, Vec<String>> = threads.iter().map(|t| (*t, Vec::new())).collect();
    let rows = sqlx::query(
        "SELECT thread_id, egress_entries FROM threads.thread_repo
         WHERE thread_id = ANY($1) ORDER BY repo",
    )
    .bind(threads)
    .fetch_all(&mut **tx)
    .await?;
    for r in rows {
        let id: Uuid = r.try_get("thread_id")?;
        let entries: Vec<String> = r.try_get("egress_entries")?;
        if let Some(l) = by.get_mut(&id) {
            l.extend(entries);
        }
    }
    Ok(by)
}

/// The directory Threads registers with the egress tier.
#[derive(Clone)]
pub struct ThreadsEgress {
    deps: ThreadsDeps,
}

impl std::fmt::Debug for ThreadsEgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadsEgress").finish_non_exhaustive()
    }
}

impl ThreadsEgress {
    /// The directory over `deps`.
    #[must_use]
    pub fn new(deps: ThreadsDeps) -> Self {
        Self { deps }
    }
}

fn directory_error(error: impl std::fmt::Display) -> DirectoryError {
    tracing::error!(%error, "the threads egress directory failed");
    DirectoryError::Unavailable("the threads store is unavailable".to_owned())
}

#[async_trait]
impl EgressDirectory for ThreadsEgress {
    async fn sandboxes(&self, cx: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError> {
        let found = retry_tx(&self.deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            Box::pin(async move {
                let rows = sqlx::query(
                    "SELECT s.id, t.id AS thread_id, t.number, t.open_web, t.kind, t.loop_run_ref,
                            host(s.address) AS address
                     FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
                     WHERE s.address IS NOT NULL AND s.state = ANY($1) AND t.deleted_at IS NULL
                     ORDER BY t.number",
                )
                .bind(LIVE_STATES)
                .fetch_all(&mut **tx)
                .await?;
                let ids: Vec<Uuid> = rows
                    .iter()
                    .map(|r| r.try_get("thread_id"))
                    .collect::<Result<_, _>>()?;
                let mut loaded = load(tx, &ids).await?;
                let mut out = Vec::with_capacity(rows.len());
                for r in rows {
                    let thread_id: Uuid = r.try_get("thread_id")?;
                    let number: i64 = r.try_get("number")?;
                    let address: String = r.try_get("address")?;
                    let Ok(address) = address.parse::<IpAddr>() else {
                        continue;
                    };
                    let repo_entries = loaded.remove(&thread_id).unwrap_or_default();
                    let kind: String = r.try_get("kind")?;
                    let policy = effective_policy(&PolicyFacts {
                        repo_entries,
                        open_web: kind != "loop_run" || r.try_get::<bool, _>("open_web")?,
                    });
                    // A loop run's machine acts for the run (its grant's subject), not for a key.
                    let run: Option<String> = r.try_get("loop_run_ref")?;
                    let subject = match run {
                        Some(run) if kind == "loop_run" => run,
                        _ => format!("TH-{number}"),
                    };
                    out.push(SandboxEgress {
                        sandbox: r.try_get("id")?,
                        subject,
                        addresses: vec![address],
                        policy,
                        integrations: Integrations::default(),
                    });
                }
                Ok::<_, Failure>(out)
            })
        })
        .await
        .map_err(|e| directory_error(ThreadsError::from(e)))?;
        Ok(found)
    }

    async fn policy_for_subject(
        &self,
        cx: &Ctx,
        subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError> {
        // `TH-12` and a loop run's `L-3/run-42` both name a thread (plan D5).
        if crate::grants::parse_subject(subject).is_none() {
            return Ok(None);
        }
        let subject = subject.to_owned();
        retry_tx(&self.deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let subject = subject.clone();
            Box::pin(async move {
                let Some((id, _)) = crate::grants::thread_for_subject(tx, &subject).await? else {
                    return Ok::<_, Failure>(None);
                };
                let open_web: bool = sqlx::query_scalar(
                    "SELECT kind <> 'loop_run' OR open_web FROM threads.thread WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
                let mut loaded = load(tx, &[id]).await?;
                let repo_entries = loaded.remove(&id).unwrap_or_default();
                Ok(Some(effective_policy(&PolicyFacts {
                    repo_entries,
                    open_web,
                })))
            })
        })
        .await
        .map_err(|e| directory_error(ThreadsError::from(e)))
    }

    async fn record_denials(
        &self,
        cx: &Ctx,
        denials: &[EgressDenial],
    ) -> Result<(), DirectoryError> {
        // Accept and ignore: nothing is recorded, nothing contains.
        let _ = (cx, denials);
        Ok(())
    }
}

/// `TH-12` to `12`; anything else (a loop run's reference, a malformed key) is not a thread key.
/// [`crate::grants::parse_subject`] also reads run references.
pub(crate) fn thread_number(subject: &str) -> Option<i64> {
    let digits = subject.strip_prefix("TH-")?;
    if digits.is_empty() || digits.len() > 18 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n > 0)
}

/// The directory before the module's dependencies exist (registration happens first).
pub(crate) struct LateEgress {
    pub(crate) late: crate::LateThreads,
}

impl LateEgress {
    fn inner(&self) -> Result<ThreadsEgress, DirectoryError> {
        self.late
            .get()
            .map(|d| ThreadsEgress::new(d.clone()))
            .ok_or_else(|| DirectoryError::Unavailable("threads are not wired yet".to_owned()))
    }
}

#[async_trait]
impl EgressDirectory for LateEgress {
    async fn sandboxes(&self, cx: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError> {
        self.inner()?.sandboxes(cx).await
    }
    async fn policy_for_subject(
        &self,
        cx: &Ctx,
        subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError> {
        self.inner()?.policy_for_subject(cx, subject).await
    }
    async fn record_denials(
        &self,
        cx: &Ctx,
        denials: &[EgressDenial],
    ) -> Result<(), DirectoryError> {
        self.inner()?.record_denials(cx, denials).await
    }
}
