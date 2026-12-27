//! An agent's access grant as a proposal (plan CM5b, decisions D1 to D4, amendments A3 and A4).
//!
//! Granting access is always a `campaigns.access_grant` proposal that a person approves; nothing
//! is recorded until then. A partner has at most one open proposal at a time, shown by the pending
//! marker on the partner. Filing is recoverable (amendment A3):
//!
//! 1. a transaction takes `pg_advisory_xact_lock` on the partner, reads the marker, and keeps the
//!    lock until the end;
//! 2. under that lock the proposal is filed through the gate with the request's stable key, so a
//!    retry finds the proposal the first attempt filed;
//! 3. the marker and a claim row (which request owns the marker) are written and committed.
//!
//! A crash after the gate and before the commit leaves a pending proposal without a marker: the
//! retry files nothing new (same key) and marks it; a person can approve it meanwhile, the apply
//! is version-checked. This is a known gap. A different source that files in that window files
//! its own proposal, and the later marker wins.

use std::collections::BTreeSet;

use uuid::Uuid;
use wrapt_campaigns_api::{AccessInput, CampaignsError, ProposalRef};
use wrapt_core::refs::HumanKey;
use wrapt_core::{Ctx, Version};
use wrapt_shell_api::ProposalState;

use super::gate::AuditOutcome;
use super::partners::prep_access;
use super::request::Request;
use super::write::check_version;
use super::{Failure, Service, unavailable};
use crate::apply::ACCESS_GRANT_KIND;
use crate::partner_repo as prepo;

/// Where a test makes `propose_access` fail, to prove the filing protocol recovers.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailAt {
    /// After the gate filed the proposal, before the marker is set.
    AfterGate,
    /// After the marker is committed, before the request row is.
    AfterMarker,
    /// In `upsert_partner`, after the field patch and before the stage move.
    BetweenPatchAndMove,
    /// In `import_attendees`, after the import transaction committed, before the guard answers.
    AfterImport,
}

tokio::task_local! {
    static FAIL: FailAt;
}

/// Runs `run` with a failure injected at `at`; production code never calls this.
pub(crate) async fn with_failpoint<T>(at: FailAt, run: impl std::future::Future<Output = T>) -> T {
    FAIL.scope(at, run).await
}

pub(crate) fn failpoint(at: FailAt) -> Result<(), CampaignsError> {
    if FAIL.try_with(|f| *f == at).unwrap_or(false) {
        Err(CampaignsError::Unavailable)
    } else {
        Ok(())
    }
}

/// What filing an access grant answered.
pub(crate) struct Filed {
    pub(crate) proposal: ProposalRef,
    /// A `record_only` grant: the intent is recorded, nothing waits for review.
    pub(crate) recorded: bool,
}

/// Whether a proposal in `state` no longer waits for anyone. A `failed` proposal can still be
/// retried by a person, so it stays open.
pub(crate) const fn decided(state: ProposalState) -> bool {
    matches!(
        state,
        ProposalState::Applied
            | ProposalState::AutoApplied
            | ProposalState::Rejected
            | ProposalState::Expired
            | ProposalState::Withdrawn
            | ProposalState::Reverted
    )
}

impl Service {
    /// The proposals among `keys` that are decided, asked of the proposal service as the platform
    /// with the state only. A state that cannot be read is not decided: the marker stays.
    pub(crate) async fn decided_proposals(&self, keys: &[String]) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let Some(gate) = self.deps.gate.get().cloned() else {
            return out;
        };
        let cx = Ctx::system("campaigns.partners", self.deps.clock.clone());
        for key in keys {
            let Ok(human) = key.parse::<HumanKey>() else {
                continue;
            };
            if let Ok(p) = gate.get(&cx, &human).await
                && decided(p.state)
            {
                out.insert(key.clone());
            }
        }
        out
    }

    /// An agent's access grant for one partner as a `campaigns.access_grant` proposal, audited as
    /// `propose_access`.
    pub(crate) async fn propose_access_audited(
        &self,
        cx: &Ctx,
        campaign: &str,
        partner: Uuid,
        expected: Version,
        access: &AccessInput,
    ) -> Result<Filed, CampaignsError> {
        let r = self
            .propose_access(cx, campaign, partner, expected, access)
            .await
            .map_err(CampaignsError::from);
        let outcome = match &r {
            Ok(f) => AuditOutcome::Proposed(&f.proposal.key),
            Err(CampaignsError::Forbidden | CampaignsError::AgentUnsupported) => {
                AuditOutcome::Refused
            }
            Err(_) => AuditOutcome::Ignore,
        };
        self.audit_agent(cx, "propose_access", Some(campaign), outcome)
            .await;
        r
    }

    async fn propose_access(
        &self,
        cx: &Ctx,
        campaign: &str,
        partner: Uuid,
        expected: Version,
        input: &AccessInput,
    ) -> Result<Filed, Failure> {
        self.enabled(cx)?;
        // Authorization before anything about the partner is read: a campaign the caller cannot
        // read is not found, one they cannot edit is forbidden, a closed one is closed.
        let (row, _) = self.precheck(cx, campaign, None, None).await?;
        prep_access(input)?;
        let key = row.key();
        let by = cx.actor().user_id().as_uuid();
        let request = Request::current();
        let gate_key = request.as_ref().map(Request::gate_key);

        let mut tx = self.begin(cx).await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("campaigns.partner_access:{partner}"))
            .execute(&mut *tx)
            .await?;
        let p = prepo::partner(&mut tx, row.id, partner, false)
            .await?
            .ok_or(CampaignsError::NotFound)?;
        check_version(Some(expected), p.version)?;
        let mine = match &gate_key {
            Some(k) => claimed(&mut tx, partner, k).await?,
            None => false,
        };
        let open = match &p.access_proposal_key {
            Some(m) => !self
                .decided_proposals(std::slice::from_ref(m))
                .await
                .contains(m),
            None => false,
        };
        if open && !mine {
            return Err(CampaignsError::AccessProposalPending.into());
        }
        let payload =
            crate::apply::access_payload(&key, partner, expected, input).map_err(unavailable)?;
        let (proposal, recorded) = self
            .gate_draft_filed(cx, ACCESS_GRANT_KIND, Some(&key), payload, None, None)
            .await?;
        failpoint(FailAt::AfterGate)?;
        if open && p.access_proposal_key.as_deref() != Some(proposal.key.as_str()) {
            // Our own earlier proposal is decided and another is open now: never replace it.
            return Err(CampaignsError::AccessProposalPending.into());
        }
        if !recorded {
            prepo::set_marker(&mut tx, partner, Some(&proposal.key), by, cx.now()).await?;
            if let Some(k) = &gate_key {
                sqlx::query(
                    "INSERT INTO campaigns.agent_request \
                     (actor_key, idempotency_key, request_hash, result, created_at) \
                     VALUES ($1, $2, '', '{}'::jsonb, $3) ON CONFLICT DO NOTHING",
                )
                .bind(format!("access-claim:{partner}"))
                .bind(k)
                .bind(cx.now())
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await.map_err(Failure::from)?;
        failpoint(FailAt::AfterMarker)?;
        Ok(Filed { proposal, recorded })
    }
}

/// Whether the request with this gate key already took the partner's marker.
async fn claimed(tx: &mut wrapt_db::Tx, partner: Uuid, gate_key: &str) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM campaigns.agent_request \
         WHERE actor_key = $1 AND idempotency_key = $2)",
    )
    .bind(format!("access-claim:{partner}"))
    .bind(gate_key)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?)
}
