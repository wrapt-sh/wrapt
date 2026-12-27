//! Loops' [`EgressDirectory`] (AG7 D11, ADR-0055, module author guide §14).
//!
//! The platform's `internet.fetch` and `internet.search` ask the directory for the policy of the
//! caller's subject. For a live **worker-held** run (`workflow` or `agent` class, status
//! `running`) the answer is computed from the run's pinned version:
//!
//! * `internet` not declared: [`EffectivePolicy::deny_all`];
//! * otherwise [`EffectivePolicy::compute`] with open web requested only by a `fetch`
//!   declaration, then narrowed per operation so search and fetch are enforced independently:
//!   no `fetch` declaration denies every fetch, no `search` declaration denies
//!   search. A loop with `internet` holds no data class (D9), so there is no class rule here.
//!
//! A subject that is not a live worker-held run of this module gets `None`, so the composite asks
//! the next provider. `sandbox` runs (VMs) have no egress policy,
//! so [`sandboxes`](EgressDirectory::sandboxes) is empty. Denials are appended to the run log as
//! `egress.denied` events, once per denial id.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_egress_api::internal::{EgressDenial, SandboxEgress};
use wrapt_egress_api::{
    DirectoryError, EffectivePolicy, EgressDirectory, GlobalLists, PolicyInputs,
};
use wrapt_loops_api::{ReadsDecl, StoredReads};

use crate::SCHEMA;
use crate::engine::append_event;

/// The run event kind of a denial.
pub const EGRESS_DENIED: &str = "egress.denied";

/// The Loops egress directory. The composition root registers it before the platform handles
/// exist and binds them later; unbound, it answers `Unavailable`.
#[derive(Clone, Default)]
pub struct LoopsEgress {
    bound: Arc<OnceLock<Bound>>,
}

struct Bound {
    db: Db,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for LoopsEgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopsEgress")
            .field("bound", &self.bound.get().is_some())
            .finish()
    }
}

impl LoopsEgress {
    /// An unbound directory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the database and the clock; the first binding wins.
    pub fn bind(&self, db: Db, clock: Arc<dyn Clock>) {
        let _ = self.bound.set(Bound { db, clock });
    }

    fn get(&self) -> Result<&Bound, DirectoryError> {
        self.bound
            .get()
            .ok_or_else(|| DirectoryError::Unavailable("the loops store is not ready".to_owned()))
    }

    async fn begin(&self) -> Result<Tx, DirectoryError> {
        let bound = self.get()?;
        let system = Ctx::system("loops", bound.clock.clone());
        Tx::begin(&bound.db, SCHEMA, &system)
            .await
            .map_err(unavailable)
    }
}

fn unavailable(error: impl std::fmt::Display) -> DirectoryError {
    tracing::error!(%error, "loops egress directory error");
    DirectoryError::Unavailable("the loops store is unavailable".to_owned())
}

/// `L-3/run-42` as `(3, 42)`.
pub(crate) fn parse_run_subject(subject: &str) -> Option<(i64, i64)> {
    let (loop_key, run) = subject.split_once('/')?;
    let loop_number = loop_key.strip_prefix("L-")?.parse::<i64>().ok()?;
    let run_number = run.strip_prefix("run-")?.parse::<i64>().ok()?;
    (loop_number > 0 && run_number > 0).then_some((loop_number, run_number))
}

/// The policy a version's declaration gives its runs (pure; see the module documentation).
#[must_use]
pub(crate) fn policy_of(reads: &ReadsDecl) -> EffectivePolicy {
    let (search, fetch) = (reads.internet.search, reads.internet.fetch);
    if !search && !fetch {
        return EffectivePolicy::deny_all();
    }
    let mut policy = EffectivePolicy::compute(
        &GlobalLists::builtin(),
        &PolicyInputs {
            open_web_requested: fetch,
            ..PolicyInputs::default()
        },
    );
    if !fetch {
        policy = policy.without_fetch();
    }
    if !search {
        policy = policy.without_search();
    }
    policy
}

#[async_trait]
impl EgressDirectory for LoopsEgress {
    async fn sandboxes(&self, _cx: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError> {
        // Sandbox VMs are regular development machines with internet access: no egress policy.
        Ok(Vec::new())
    }

    async fn policy_for_subject(
        &self,
        _cx: &Ctx,
        subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError> {
        let Some((loop_number, run_number)) = parse_run_subject(subject) else {
            return Ok(None);
        };
        let mut tx = self.begin().await?;
        let row = sqlx::query(
            "SELECT v.reads
             FROM loops.run r
             JOIN loops.loop l ON l.id = r.loop_id
             JOIN loops.loop_version v ON v.id = r.loop_version_id
             WHERE l.number = $1 AND r.number = $2
               AND r.status = 'running' AND v.class IN ('workflow', 'agent')",
        )
        .bind(loop_number)
        .bind(run_number)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some(row) = row else { return Ok(None) };
        let reads: serde_json::Value = row.try_get("reads").map_err(unavailable)?;
        // A declaration that cannot be read allows nothing.
        let policy = serde_json::from_value::<StoredReads>(reads).map_or_else(
            |_| EffectivePolicy::deny_all(),
            |reads| policy_of(&reads.into()),
        );
        Ok(Some(policy))
    }

    async fn record_denials(
        &self,
        _cx: &Ctx,
        denials: &[EgressDenial],
    ) -> Result<(), DirectoryError> {
        let bound = self.get()?;
        for denial in denials {
            let Some((loop_number, run_number)) = parse_run_subject(&denial.subject) else {
                continue;
            };
            let mut tx = self.begin().await?;
            // One delivery at a time per denial id, so a re-delivery cannot add a second event.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(&denial.id)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            let run: Option<Uuid> = sqlx::query_scalar(
                "SELECT r.id FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
                 WHERE l.number = $1 AND r.number = $2",
            )
            .bind(loop_number)
            .bind(run_number)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(run) = run else { continue };
            let seen: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM loops.run_event
                                WHERE run_id = $1 AND kind = $2 AND payload ->> 'denial_id' = $3)",
            )
            .bind(run)
            .bind(EGRESS_DENIED)
            .bind(&denial.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
            if seen {
                continue;
            }
            append_event(
                &mut tx,
                run,
                bound.clock.now(),
                EGRESS_DENIED,
                json!({
                    "denial_id": denial.id,
                    "channel": denial.channel,
                    "host": denial.host,
                    "port": denial.port,
                    "reason": denial.reason,
                    "at": denial.at,
                }),
            )
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use wrapt_egress_api::{Decision, DenyReason, Scheme};
    use wrapt_loops_api::InternetDecl;

    use super::*;

    fn reads(search: bool, fetch: bool) -> ReadsDecl {
        ReadsDecl {
            internet: InternetDecl { search, fetch },
            ..ReadsDecl::default()
        }
    }

    #[test]
    fn subjects_parse_exactly() {
        assert_eq!(parse_run_subject("L-3/run-42"), Some((3, 42)));
        for bad in [
            "TH-1",
            "L-3",
            "L-3/run-",
            "L-0/run-1",
            "L-3/run-0",
            "l-3/run-1",
            "L-3/run-1/x",
            "L-x/run-1",
            "",
        ] {
            assert_eq!(parse_run_subject(bad), None, "{bad}");
        }
    }

    #[test]
    fn undeclared_internet_denies_everything() {
        let p = policy_of(&reads(false, false));
        assert_eq!(p, EffectivePolicy::deny_all());
        assert!(
            p.fetch("docs.rs", Scheme::Https, 443)
                .deny_reason()
                .is_some()
        );
        assert!(p.search().deny_reason().is_some());
    }

    #[test]
    fn search_only_and_fetch_only_each_deny_the_other_operation() {
        let search_only = policy_of(&reads(true, false));
        assert!(search_only.search().is_allow());
        for host in ["github.com", "docs.rs", "anywhere.example.org"] {
            assert_eq!(
                search_only.fetch(host, Scheme::Https, 443),
                Decision::Deny(DenyReason::NotAllowed),
                "{host}"
            );
        }
        let fetch_only = policy_of(&reads(false, true));
        assert_eq!(
            fetch_only.search(),
            Decision::Deny(DenyReason::SearchRestricted)
        );
        assert!(
            fetch_only
                .fetch("anywhere.example.org", Scheme::Https, 443)
                .is_allow()
        );
        let both = policy_of(&reads(true, true));
        assert!(both.search().is_allow());
        assert!(
            both.fetch("anywhere.example.org", Scheme::Https, 443)
                .is_allow()
        );
    }
}
