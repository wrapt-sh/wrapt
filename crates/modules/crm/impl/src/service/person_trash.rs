//! The person trash (retention plan D3, CRM half; ADR-0019 schedule "soft-deleted entities, 30
//! days"). A person who sat in the trash past the horizon is hard-deleted with what hangs off
//! them. The rule runs in the privacy sweeper, not in `crm.housekeeping`, so legal holds apply.
//!
//! Deleted with the person: their emails, touch row, affiliations, field sources, the merge
//! records that name them, the match overrides that target their key, the people that were
//! merged into them (rows, emails, touch rows, field sources, merge records, overrides) and the
//! graph entity of each (the person's goes to `purged`, a merged-away person's is erased).
//!
//! Before the rows go, what the CRM keeps about the person elsewhere is scrubbed as an erasure
//! would: text naming them in timeline payloads, apply-ledger and tool-request results and
//! company merge snapshots is redacted, and match decisions lose their key. No erased identifier
//! is recorded, so the person can be created again later (this is not an erasure request).
//!
//! Kept:
//! * company timeline items that linked the person stay, with the link cleared; a link by a
//!   timeline item alone does not keep the person for a held company
//!   (ADR-0019 "A company hold keeps its trashed people");
//! * an erased person stays: the erased row is the CRM's tombstone and is never a candidate. An
//!   erased person that was merged into a purged one loses only its pointer to it;
//! * a person under a legal hold, a person whose merged-away records are held, and a person with
//!   an affiliation to a held company (the company itself, or a company merged into it, is held;
//!   ended affiliations count, and so do affiliations of the people merged into them) stay, with
//!   that affiliation, until the hold ends; the next sweep after the release purges them;
//! * people that merged into another (their rows live as long as the survivor's) are never
//!   candidates themselves.
//!
//! Each person goes in its own short transaction that locks first and checks after. It takes the
//! merge/erasure lock exclusively (merges take it shared, an erasure exclusively, so no merge or
//! erasure runs between the check and the deletes), locks the person's row and the rows of the
//! people merged into them (this waits for in-flight writers, whose affiliation, email and
//! timeline inserts hold `FOR KEY SHARE` on those rows), and only then checks in a statement of
//! its own that the person is still eligible, so the check sees what those writers committed.

use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_graph::GraphError;

use super::trash::held;
use super::{Failure, MERGE_ERASURE_LOCK, Service, in_tx_exempt, unavailable};
use crate::directory::mirror;
use wrapt_crm_api::CrmError;

/// Candidates read per page.
const PAGE: i64 = 200;

/// A person in the trash past the cutoff, not erased, not merged away, not held, with no held
/// merged-away record and no affiliation (of theirs or of a merged-away record) to a held
/// company, ended ones included (`$2` the cutoff, `$3` the held ids).
fn eligible() -> String {
    format!(
        "p.deleted_at < $2 AND p.status NOT IN ('erased', 'merged') \
         AND NOT (p.id = ANY($3)) \
         AND NOT EXISTS (SELECT 1 FROM crm.person l WHERE l.merged_into_id = p.id AND l.id = ANY($3)) \
         AND NOT EXISTS (SELECT 1 FROM crm.affiliation a \
             WHERE (a.person_id = p.id \
                    OR a.person_id IN (SELECT m.id FROM crm.person m WHERE m.merged_into_id = p.id)) \
             AND {company})",
        company = held("a.company_id", "company"),
    )
}

impl Service {
    /// Purges the people who sat in the trash since before `before`, skipping `held` entities and
    /// people whose merged-away records are held. Works while the plugin is off or in
    /// maintenance (retention mode). Returns how many people were purged.
    pub(crate) async fn purge_person_trash(
        &self,
        cx: &Ctx,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<u64, CrmError> {
        let service = self.for_retention();
        let page_sql = format!(
            "SELECT p.id FROM crm.person p WHERE p.id > $1 AND {} ORDER BY p.id LIMIT $4",
            eligible()
        );
        let mut purged = 0;
        let mut after = Uuid::nil();
        loop {
            service.enabled(cx)?;
            let mut tx = service.begin(cx).await?;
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
                service.enabled(cx)?;
                let (s, caller, held) = (service.clone(), cx.clone(), held.to_vec());
                let gone = in_tx_exempt(&service.deps.db, cx, move |tx| {
                    let (s, cx, held) = (s.clone(), caller.clone(), held.clone());
                    Box::pin(async move { s.purge_person_in(tx, &cx, id, before, &held).await })
                })
                .await?;
                if gone {
                    purged += 1;
                }
            }
            after = last;
        }
    }

    /// One person, in the caller's transaction. False when they are gone, restored, erased or
    /// held now.
    async fn purge_person_in(
        &self,
        tx: &mut wrapt_db::Tx,
        cx: &Ctx,
        id: Uuid,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<bool, Failure> {
        // Lock first, then check: the exclusive lock keeps merges and erasures out, the row locks
        // wait for in-flight writers (affiliation, email and timeline inserts hold `FOR KEY SHARE`
        // on the rows they name), and the check below runs in a fresh statement, so it sees what
        // they committed.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(MERGE_ERASURE_LOCK)
            .execute(&mut **tx)
            .await?;
        let number: Option<i64> =
            sqlx::query_scalar("SELECT number FROM crm.person WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?;
        let Some(number) = number else {
            return Ok(false);
        };
        let losers: Vec<(Uuid, i64, String)> = sqlx::query_as(
            "SELECT id, number, status FROM crm.person WHERE merged_into_id = $1 ORDER BY id FOR UPDATE",
        )
        .bind(id)
        .fetch_all(&mut **tx)
        .await?;
        // `$1` is the person; the predicate numbers the cutoff `$2` and the holds `$3`.
        let check = format!(
            "SELECT EXISTS (SELECT 1 FROM crm.person p WHERE p.id = $1 AND {})",
            eligible()
        );
        let eligible: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(check))
            .bind(id)
            .bind(before)
            .bind(held)
            .fetch_one(&mut **tx)
            .await?;
        if !eligible {
            return Ok(false);
        }
        // Before any row goes: the scrub reads the person's emails and names to find the retained
        // text that mentions them (timeline payloads, ledger and tool-request results).
        super::privacy::scrub_before_purge(tx, self.dir(), &format!("P-{number}"), cx.now())
            .await?;
        // An erased loser stays as the tombstone; only its pointer goes.
        let live: Vec<(Uuid, i64)> = losers
            .iter()
            .filter(|(_, _, status)| status != "erased")
            .map(|(l, n, _)| (*l, *n))
            .collect();
        let mut owners: Vec<Uuid> = vec![id];
        owners.extend(live.iter().map(|(l, _)| *l));
        let mut keys: Vec<String> = vec![format!("P-{number}")];
        keys.extend(live.iter().map(|(_, n)| format!("P-{n}")));
        let merged_away: Vec<Uuid> = live.iter().map(|(l, _)| *l).collect();

        // The survivor and the merged-away records they owned leave the Directory with them,
        // unless another plugin still asserts one: its Directory row, graph entity and the
        // Directory's own trash rule stay (release R2, ADR-0126 section 10). A person only the CRM
        // asserted is gone from the Directory here as well, or by the Directory's rule first.
        mirror::purge_entities(tx, self.dir(), &owners).await?;
        let kept = mirror::present(tx, self.dir(), &[id]).await?;
        // Deleted goes to purged; active or archived is deleted first. Anything else (no entity,
        // erased, purged) has nothing left to take.
        if kept.is_empty() {
            match self.deps.graph.delete(tx, id).await {
                Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(e) => return Err(e.into()),
            }
            match self.deps.graph.purge(tx, id).await {
                Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        for loser in &merged_away {
            match self.deps.graph.erase(tx, *loser).await {
                Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }

        sqlx::query(
            "DELETE FROM crm.merge_record WHERE entity = 'person' \
             AND (into_id = $1 OR from_id = $1 OR from_id = ANY($2))",
        )
        .bind(id)
        .bind(&merged_away)
        .execute(&mut **tx)
        .await?;
        let overrides: Vec<Uuid> = sqlx::query_scalar(
            "DELETE FROM crm.match_override WHERE target_ref = ANY($1) RETURNING id",
        )
        .bind(&keys)
        .fetch_all(&mut **tx)
        .await?;
        crate::directory::rules::forget_overrides(tx, self.dir(), &overrides).await?;
        for sql in [
            "DELETE FROM crm.field_source WHERE entity_id = ANY($1)",
            "DELETE FROM crm.person_email WHERE person_id = ANY($1)",
            "DELETE FROM crm.person_touch WHERE person_id = ANY($1)",
            "DELETE FROM crm.affiliation WHERE person_id = ANY($1)",
            // Company timeline items stay; only the link to the person goes.
            "UPDATE crm.timeline_item SET person_id = NULL WHERE person_id = ANY($1)",
        ] {
            sqlx::query(sql).bind(&owners).execute(&mut **tx).await?;
        }
        sqlx::query("UPDATE crm.person SET merged_into_id = NULL WHERE merged_into_id = $1 AND status = 'erased'")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM crm.person WHERE id = ANY($1)")
            .bind(&merged_away)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM crm.person WHERE id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        Ok(true)
    }
}
