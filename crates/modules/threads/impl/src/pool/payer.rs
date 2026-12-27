//! Who pays for AI (OV5d, ADR-0125 section 7; product decision O7 a): the instance's recorded
//! choice between the company account, the pooled seats and everyone bringing their own.
//!
//! It is a policy record, not a router: which bucket a thread uses stays as ADR-0054 built it.
//! Nothing here writes `threads.capacity_bucket`, so a personal seat keeps its holder and its
//! sharing whatever is chosen. Recording the first `pooled_seats` choice also records the
//! acceptance of pooled seats (step-up) in the same transaction, through the same insert as
//! [`SeatPoolService::accept_pooled`](wrapt_threads_api::SeatPoolService::accept_pooled).

use std::collections::HashMap;

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::id::UserId;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_threads_api::{
    AiPayerChoice, AiPayerOption, AiPayerView, PooledAcceptance, SetAiPayer, ThreadsError,
};

use super::admin::{clean_acceptance, insert_acceptance};
use crate::service::{Failure, Service, denied, invalid, is_agent, unavailable};

/// Why `bring_your_own` cannot be picked.
const BYO_REASON: &str = "Coming later: people cannot add their own AI accounts yet.";
/// Why `company_account` cannot be picked.
const NO_ORG_SEAT_REASON: &str =
    "Add an organization seat to the pool first (Admin > Pool, sharing: organization seat).";

/// An active organization seat: not removed, not disabled, with a live credential.
async fn has_org_seat(tx: &mut Tx) -> Result<bool, ThreadsError> {
    sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM threads.capacity_bucket b
              JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
             WHERE b.sharing = 'org_seat' AND b.removed_at IS NULL AND b.status <> 'disabled')",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

impl Service {
    /// The stored choice and the options.
    pub(crate) async fn payer_get(&self, cx: &Ctx) -> Result<AiPayerView, ThreadsError> {
        self.pool_admin(cx)?;
        self.payer_read(cx).await
    }

    /// The stored choice for a human administrator without the Threads kill switch: the
    /// first-invite checklist must still say whether a choice was made while Threads is off.
    pub(crate) async fn payer_get_ungated(&self, cx: &Ctx) -> Result<AiPayerView, ThreadsError> {
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        require_admin(cx.principal()).map_err(denied)?;
        self.payer_read(cx).await
    }

    async fn payer_read(&self, cx: &Ctx) -> Result<AiPayerView, ThreadsError> {
        let mut tx = self.begin(cx).await?;
        let row = sqlx::query(
            "SELECT p.choice, p.chosen_by, p.chosen_at,
                    a.id AS a_id, a.accepted_by, a.accepted_at, a.note, a.reference
               FROM threads.ai_payer p
               LEFT JOIN threads.pooled_acceptance a ON a.id = p.acceptance_id",
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let org_seat = has_org_seat(&mut tx).await?;
        tx.rollback().await.map_err(unavailable)?;

        let options = AiPayerChoice::ALL
            .into_iter()
            .map(|choice| {
                let (selectable, reason) = match choice {
                    AiPayerChoice::CompanyAccount if !org_seat => {
                        (false, Some(NO_ORG_SEAT_REASON.to_owned()))
                    }
                    AiPayerChoice::BringYourOwn => (false, Some(BYO_REASON.to_owned())),
                    _ => (true, None),
                };
                AiPayerOption {
                    choice,
                    selectable,
                    reason,
                }
            })
            .collect();
        let Some(row) = row else {
            return Ok(AiPayerView {
                choice: None,
                chosen_by: None,
                chosen_at: None,
                acceptance: None,
                options,
            });
        };
        let choice: String = row.try_get("choice").map_err(unavailable)?;
        let chosen_by: Option<Uuid> = row.try_get("chosen_by").map_err(unavailable)?;
        let acceptance = match row
            .try_get::<Option<Uuid>, _>("a_id")
            .map_err(unavailable)?
        {
            Some(id) => Some(PooledAcceptance {
                id,
                accepted_by: UserId::from_uuid(row.try_get("accepted_by").map_err(unavailable)?),
                accepted_at: row.try_get("accepted_at").map_err(unavailable)?,
                note: row.try_get("note").map_err(unavailable)?,
                reference: row.try_get("reference").map_err(unavailable)?,
            }),
            None => None,
        };
        Ok(AiPayerView {
            choice: Some(choice.parse().map_err(|()| unavailable("choice"))?),
            chosen_by: self.person_name(cx, chosen_by).await,
            chosen_at: Some(
                row.try_get::<Timestamp, _>("chosen_at")
                    .map_err(unavailable)?,
            ),
            acceptance,
            options,
        })
    }

    /// The display name of a person, `None` for nobody (erased) or an unknown id.
    async fn person_name(&self, cx: &Ctx, id: Option<Uuid>) -> Option<String> {
        let id = UserId::from_uuid(id?);
        let names: HashMap<_, _> = self.deps.identity.display_names(cx, &[id]).await.ok()?;
        names.get(&id).map(|p| p.display_name.clone())
    }

    /// Records who pays.
    pub(crate) async fn payer_set(
        &self,
        cx: &Ctx,
        input: SetAiPayer,
    ) -> Result<AiPayerView, ThreadsError> {
        self.pool_admin(cx)?;
        if input.choice == AiPayerChoice::BringYourOwn {
            return Err(ThreadsError::NotAvailableYet);
        }
        let given = match (input.choice, &input.acceptance) {
            (AiPayerChoice::PooledSeats, Some(a)) => Some(clean_acceptance(a.clone())?),
            _ => None,
        };
        let choice = input.choice;
        let service = self.clone();
        self.run(cx, move |tx| {
            let (given, cx, service) = (given.clone(), cx.clone(), service.clone());
            Box::pin(async move {
                // Until the singleton exists `FOR UPDATE` locks nothing, so two first saves would
                // both see no choice and no acceptance. Serialize every save on a lock scoped to
                // this transaction and to this table.
                sqlx::query("SELECT pg_advisory_xact_lock(hashtext('threads.ai_payer'))")
                    .execute(&mut **tx)
                    .await?;
                let previous: Option<String> =
                    sqlx::query_scalar("SELECT choice FROM threads.ai_payer FOR UPDATE")
                        .fetch_optional(&mut **tx)
                        .await?;
                let mut acceptance_id: Option<Uuid> = None;
                match choice {
                    AiPayerChoice::CompanyAccount => {
                        if !has_org_seat(tx).await? {
                            return Err(ThreadsError::NoOrganizationSeat.into());
                        }
                    }
                    AiPayerChoice::PooledSeats => {
                        let existing: Option<Uuid> = sqlx::query_scalar(
                            "SELECT id FROM threads.pooled_acceptance
                              ORDER BY accepted_at DESC, id DESC LIMIT 1",
                        )
                        .fetch_optional(&mut **tx)
                        .await?;
                        acceptance_id = match (existing, given) {
                            (Some(id), _) => Some(id),
                            (None, Some((note, reference))) => {
                                // The first acceptance needs a recent sign-in, like accept_pooled.
                                require_step_up(cx.principal(), cx.now()).map_err(denied)?;
                                Some(insert_acceptance(&service, tx, &cx, &note, &reference).await?)
                            }
                            (None, None) => {
                                return Err(invalid(
                                    "/acceptance",
                                    "Record the acceptance of pooled seats with this choice.",
                                )
                                .into());
                            }
                        };
                    }
                    AiPayerChoice::BringYourOwn => return Err(ThreadsError::NotAvailableYet.into()),
                }
                if previous.as_deref() == Some(choice.as_str()) {
                    // Nothing changes: no new row version and no audit entry.
                    return Ok::<_, Failure>(());
                }
                sqlx::query(
                    "INSERT INTO threads.ai_payer (singleton, choice, chosen_by, chosen_at, acceptance_id)
                     VALUES (true, $1, $2, $3, $4)
                     ON CONFLICT (singleton) DO UPDATE
                        SET choice = EXCLUDED.choice, chosen_by = EXCLUDED.chosen_by,
                            chosen_at = EXCLUDED.chosen_at, acceptance_id = EXCLUDED.acceptance_id",
                )
                .bind(choice.as_str())
                .bind(cx.principal().user_id.as_uuid())
                .bind(cx.now())
                .bind(acceptance_id)
                .execute(&mut **tx)
                .await?;
                let id = Uuid::now_v7();
                let subject = ExternalRef::new("thread_ai_payer", &id.to_string())
                    .map(Ref::External)
                    .map_err(unavailable)?;
                audit::record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::Security,
                        "threads.ai_payer_set",
                        AuditOutcome::Success,
                    )
                    .subject(subject, id)
                    .details(json!({
                        "from": previous,
                        "to": choice.as_str(),
                        "acceptance_id": acceptance_id.filter(|_| choice == AiPayerChoice::PooledSeats),
                    })),
                )
                .await?;
                Ok(())
            })
        })
        .await?;
        self.payer_get(cx).await
    }
}
