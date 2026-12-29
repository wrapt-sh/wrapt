//! The deal and company trash (ADR-0019 "soft-deleted entities, 30 days"; ADR-0080 "Delete and
//! restore"). A deal or company that sat in the trash past the horizon is hard-deleted with what
//! hangs off it. The rule runs in the privacy sweeper (`crm.trash`), not in `crm.housekeeping`,
//! so legal holds apply.
//!
//! A record counts as held when its id is in the hold snapshot or a record merged into it is.
//! * A trashed deal stays when it, its company, or a person or company linked by a timeline item
//!   the purge deletes (the deal's own items and those of deals merged into it) is held.
//! * A trashed company stays when it, a person affiliated to it, or a person linked by one of its
//!   timeline items is held, and while any deal of it exists (deals are purged first).
//!
//! Each record goes in its own short transaction that
//! 1. takes the merge and erasure lock exclusively (merges move timeline items and affiliations
//!    under the shared side without locking the deal or company row);
//! 2. locks the parent rows `FOR UPDATE` with no eligibility predicate, company before deal (the
//!    order delete, restore and merges use). `FOR UPDATE` conflicts with the `FOR KEY SHARE` an
//!    ordinary writer's foreign-key check takes on the company row (timeline items, affiliations,
//!    deals), so it waits for in-flight writers and blocks new ones until commit. A deal is
//!    locked through its company row too, as `timeline_item.deal_id` has no foreign key;
//! 3. checks eligibility in its own statement, so its READ COMMITTED snapshot sees every writer
//!    that committed before the locks were granted (one statement with `FOR UPDATE` would keep
//!    the snapshot from before the wait);
//! 4. deletes, then purges the graph entity unless another plugin still asserts the company.
//!
//! A deadlock with another writer is retried by `in_tx_exempt`.

use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{CrmError, TrashPurged};
use wrapt_graph::GraphError;

use super::{Failure, MERGE_ERASURE_LOCK, Service, in_tx_exempt, unavailable};
use crate::directory::mirror;

/// Candidates read per page.
const PAGE: i64 = 200;

/// `col` (a record id) is held, or a record merged into it is (`$3` the held ids).
pub(super) fn held(col: &str, table: &str) -> String {
    format!(
        "({col} = ANY($3) OR EXISTS (SELECT 1 FROM crm.{table} h \
         WHERE h.merged_into_id = {col} AND h.id = ANY($3)))"
    )
}

/// A deal in the trash past the cutoff (`$2`) that no hold covers (`$3` the held ids).
fn eligible_deal() -> String {
    format!(
        "d.deleted_at < $2 AND NOT {deal} AND NOT {company} \
         AND NOT EXISTS (SELECT 1 FROM crm.timeline_item t \
             WHERE (t.deal_id = d.id OR t.deal_id IN \
                    (SELECT m.id FROM crm.deal m WHERE m.merged_into_id = d.id)) \
             AND ({person} OR {t_company}))",
        deal = held("d.id", "deal"),
        company = held("d.company_id", "company"),
        person = held("t.person_id", "person"),
        t_company = held("t.company_id", "company"),
    )
}

/// A company in the trash past the cutoff (`$2`) with no deal left that no hold covers.
fn eligible_company() -> String {
    format!(
        "c.deleted_at < $2 AND NOT {company} \
         AND NOT EXISTS (SELECT 1 FROM crm.deal x WHERE x.company_id = c.id) \
         AND NOT EXISTS (SELECT 1 FROM crm.affiliation a \
             WHERE a.company_id = c.id AND {a_person}) \
         AND NOT EXISTS (SELECT 1 FROM crm.timeline_item t \
             WHERE t.company_id = c.id AND {t_person})",
        company = held("c.id", "company"),
        a_person = held("a.person_id", "person"),
        t_person = held("t.person_id", "person"),
    )
}

const DEAL_DELETES: &[&str] = &[
    // Deals merged into this one own nothing after the merge (CC6 D6a).
    "DELETE FROM crm.field_source WHERE entity_id IN \
     (SELECT id FROM crm.deal WHERE merged_into_id = $1)",
    "DELETE FROM crm.linked_task WHERE deal_id IN \
     (SELECT id FROM crm.deal WHERE merged_into_id = $1)",
    "DELETE FROM crm.timeline_item WHERE deal_id IN \
     (SELECT id FROM crm.deal WHERE merged_into_id = $1)",
    "DELETE FROM crm.deal_stage_entry WHERE deal_id IN \
     (SELECT id FROM crm.deal WHERE merged_into_id = $1)",
    "DELETE FROM crm.deal_price WHERE deal_id IN \
     (SELECT id FROM crm.deal WHERE merged_into_id = $1)",
    "DELETE FROM crm.deal WHERE merged_into_id = $1",
    "DELETE FROM crm.linked_task WHERE deal_id = $1",
    "DELETE FROM crm.field_source WHERE entity_id = $1",
    "DELETE FROM crm.timeline_item WHERE deal_id = $1",
    "DELETE FROM crm.deal_stage_entry WHERE deal_id = $1",
    "DELETE FROM crm.deal_price WHERE deal_id = $1",
    "DELETE FROM crm.deal WHERE id = $1",
];

const COMPANY_DELETES: &[&str] = &[
    // Companies merged into this one own nothing after the merge, and their merge records go
    // with them (CC6 D6a).
    "DELETE FROM crm.merge_record WHERE entity = 'company' AND (into_id = $1 \
     OR from_id = $1 OR from_id IN \
     (SELECT id FROM crm.company WHERE merged_into_id = $1))",
    "DELETE FROM crm.field_source WHERE entity_id IN \
     (SELECT id FROM crm.company WHERE merged_into_id = $1)",
    "DELETE FROM crm.company WHERE merged_into_id = $1",
    "DELETE FROM crm.linked_task WHERE company_id = $1",
    "DELETE FROM crm.timeline_item WHERE company_id = $1",
    "DELETE FROM crm.signal_fire WHERE company_id = $1",
    "DELETE FROM crm.company_account WHERE company_id = $1",
    // The row stays as the ordering tombstone of its source (CC5 D11).
    "UPDATE crm.revenue_customer SET company_id = NULL WHERE company_id = $1",
    "DELETE FROM crm.company_summary WHERE company_id = $1",
    "DELETE FROM crm.affiliation WHERE company_id = $1",
    "DELETE FROM crm.company_domain WHERE company_id = $1",
    "UPDATE crm.company_suggestion SET company_id = NULL WHERE company_id = $1",
    "DELETE FROM crm.field_source WHERE entity_id = $1",
    "DELETE FROM crm.company WHERE id = $1",
];

#[derive(Clone, Copy)]
enum Kind {
    Deal,
    Company,
}

impl Service {
    /// Purges the deals, then the companies, that sat in the trash since before `before`,
    /// skipping what `held` covers. Works while the plugin is off or in maintenance (retention
    /// mode). Returns how many of each were purged.
    pub(crate) async fn purge_trash(
        &self,
        cx: &Ctx,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<TrashPurged, CrmError> {
        let service = self.for_retention();
        let deals = service.purge_kind(cx, Kind::Deal, before, held).await?;
        let companies = service.purge_kind(cx, Kind::Company, before, held).await?;
        Ok(TrashPurged { deals, companies })
    }

    async fn purge_kind(
        &self,
        cx: &Ctx,
        kind: Kind,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<u64, CrmError> {
        let (table, alias, eligible) = match kind {
            Kind::Deal => ("deal", "d", eligible_deal()),
            Kind::Company => ("company", "c", eligible_company()),
        };
        let page_sql = format!(
            "SELECT {alias}.id FROM crm.{table} {alias} WHERE {alias}.id > $1 AND {eligible} \
             ORDER BY {alias}.id LIMIT $4"
        );
        let check_sql = format!(
            "SELECT EXISTS (SELECT 1 FROM crm.{table} {alias} WHERE {alias}.id = $1 \
             AND {eligible})"
        );
        let mut purged = 0;
        let mut after = Uuid::nil();
        loop {
            self.enabled(cx)?;
            let mut tx = self.begin(cx).await?;
            let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(page_sql.clone()))
                .bind(after)
                .bind(before)
                .bind(held)
                .bind(PAGE)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
            tx.rollback().await.map_err(unavailable)?;
            let Some(last) = ids.last().copied() else {
                return Ok(purged);
            };
            for id in ids {
                self.enabled(cx)?;
                let (s, caller, held, check_sql) =
                    (self.clone(), cx.clone(), held.to_vec(), check_sql.clone());
                let gone = in_tx_exempt(&self.deps.db, cx, move |tx| {
                    let (s, cx, held, check_sql) =
                        (s.clone(), caller.clone(), held.clone(), check_sql.clone());
                    Box::pin(async move {
                        s.purge_one_in(tx, &cx, kind, &check_sql, id, before, &held)
                            .await
                    })
                })
                .await?;
                if gone {
                    purged += 1;
                }
            }
            after = last;
        }
    }

    /// One record, in the caller's transaction. False when it is gone, moved, restored, linked
    /// to a held record or held now.
    #[allow(clippy::too_many_arguments)]
    async fn purge_one_in(
        &self,
        tx: &mut wrapt_db::Tx,
        _cx: &Ctx,
        kind: Kind,
        check_sql: &str,
        id: Uuid,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<bool, Failure> {
        // Exclusive: a merge (shared side) moves timeline items and affiliations without
        // locking this row, so none may run between the check and the deletes.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(MERGE_ERASURE_LOCK)
            .execute(&mut **tx)
            .await?;
        // Lock the parent rows without the eligibility predicate, company before deal: this
        // waits for in-flight foreign-key writers and blocks new ones until commit.
        match kind {
            Kind::Company => {
                let locked: Option<Uuid> =
                    sqlx::query_scalar("SELECT id FROM crm.company WHERE id = $1 FOR UPDATE")
                        .bind(id)
                        .fetch_optional(&mut **tx)
                        .await?;
                if locked.is_none() {
                    return Ok(false);
                }
            }
            Kind::Deal => {
                let company: Option<Uuid> =
                    sqlx::query_scalar("SELECT company_id FROM crm.deal WHERE id = $1")
                        .bind(id)
                        .fetch_optional(&mut **tx)
                        .await?;
                let Some(company) = company else {
                    return Ok(false);
                };
                let company_row: Option<Uuid> =
                    sqlx::query_scalar("SELECT id FROM crm.company WHERE id = $1 FOR UPDATE")
                        .bind(company)
                        .fetch_optional(&mut **tx)
                        .await?;
                // Gone, or moved to another company meanwhile: the next run retries.
                let deal_row: Option<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM crm.deal WHERE id = $1 AND company_id = $2 FOR UPDATE",
                )
                .bind(id)
                .bind(company)
                .fetch_optional(&mut **tx)
                .await?;
                if company_row.is_none() || deal_row.is_none() {
                    return Ok(false);
                }
            }
        }
        // Eligibility in its own statement: a fresh snapshot that sees every writer committed
        // before the locks were granted. `$1` is the record, `$2` the cutoff, `$3` the holds.
        let eligible: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(check_sql.to_owned()))
            .bind(id)
            .bind(before)
            .bind(held)
            .fetch_one(&mut **tx)
            .await?;
        if !eligible {
            return Ok(false);
        }
        // The companies merged into this one are deleted with it; the Directory drops them too.
        let mut gone: Vec<Uuid> = vec![id];
        if matches!(kind, Kind::Company) {
            gone.extend(
                sqlx::query_scalar::<_, Uuid>(
                    "SELECT id FROM crm.company WHERE merged_into_id = $1",
                )
                .bind(id)
                .fetch_all(&mut **tx)
                .await?,
            );
        }
        let deletes = match kind {
            Kind::Deal => DEAL_DELETES,
            Kind::Company => COMPANY_DELETES,
        };
        for sql in deletes {
            sqlx::query(*sql).bind(id).execute(&mut **tx).await?;
        }
        // A company another plugin still asserts stays in the Directory with its graph entity
        // (ADR-0126 section 10); any other one, and every deal, leaves the graph.
        let kept = if matches!(kind, Kind::Company) {
            mirror::purge_entities(tx, self.dir(), &gone).await?;
            !mirror::present(tx, self.dir(), &[id]).await?.is_empty()
        } else {
            false
        };
        if !kept {
            // An organization the Directory kept until now is still active in the graph.
            match self.deps.graph.delete(tx, id).await {
                Ok(()) | Err(GraphError::InvalidState(_)) => {}
                Err(e) => return Err(e.into()),
            }
            self.deps.graph.purge(tx, id).await?;
        }
        Ok(true)
    }
}
