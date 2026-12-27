//! Mirrored task data, per viewer (CC4 D8, D11). `crm.linked_task` is the CRM's
//! projection of tasks linked to a company or its deals; it is internal. A task is shown, filtered
//! on or counted only for a viewer who can read its graph entity (`push_readable` on the task's
//! id), so a task restricted or narrowed after projection disappears for those who cannot read it.

use std::collections::HashMap;

use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::{principal::Principal, time::Date};
use wrapt_crm_api::{NextAction, NextActionKind};
use wrapt_db::Tx;
use wrapt_graph::sql::push_readable;

use super::{Failure, unavailable};
use crate::fields::READABLE_TASKS_SETTING;

/// What a viewer may know of the tasks and meetings behind one deal.
#[derive(Debug, Clone, Default)]
pub(crate) struct Viewed {
    pub(crate) next_action: Option<NextAction>,
    pub(crate) task_count: u32,
    pub(crate) meeting_count: u32,
}

impl super::Service {
    /// The ids of the tasks behind `keys`, for declaring them on a response (ADR-0004 replay
    /// authorization). Keys the CRM has not mirrored are skipped.
    pub(crate) async fn task_ids(
        &self,
        cx: &wrapt_core::Ctx,
        keys: &[String],
    ) -> Result<Vec<Uuid>, Failure> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.begin(cx).await?;
        let ids = sqlx::query_scalar(
            "SELECT DISTINCT task_id FROM crm.linked_task WHERE task_key = ANY($1)",
        )
        .bind(keys)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(ids)
    }
}

impl super::Service {
    /// The keys among `keys` whose task the caller can read now (a replay is re-authorized
    /// against current access, ADR-0004).
    pub(crate) async fn readable_task_keys(
        &self,
        cx: &wrapt_core::Ctx,
        keys: &[String],
    ) -> Result<std::collections::HashSet<String>, Failure> {
        if keys.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let mut tx = self.begin(cx).await?;
        let mut q = QueryBuilder::new(
            "SELECT lt.task_key FROM crm.linked_task lt WHERE lt.task_key = ANY(",
        );
        q.push_bind(keys.to_vec()).push(") AND ");
        push_readable(&mut q, cx.principal(), "lt.task_id")?;
        let rows = q.build().fetch_all(&mut *tx).await?;
        tx.rollback().await?;
        rows.iter()
            .map(|r| r.try_get::<String, _>("task_key").map_err(Failure::from))
            .collect()
    }
}

/// Writes the open linked tasks `p` can read into the transaction setting the deal registry's
/// filter-only next-action fields match against. Call it once per transaction, before the query.
pub(crate) async fn scope_to_viewer(tx: &mut Tx, p: &Principal) -> Result<(), Failure> {
    let mut q = QueryBuilder::new(format!(
        "SELECT set_config('{READABLE_TASKS_SETTING}', COALESCE((SELECT string_agg(lt.task_id::text, ',') \
         FROM crm.linked_task lt WHERE lt.status NOT IN ('done', 'canceled') AND "
    ));
    push_readable(&mut q, p, "lt.task_id")?;
    q.push("), ''), true)");
    q.build().execute(&mut **tx).await?;
    Ok(())
}

fn count(row: &sqlx::postgres::PgRow, column: &str) -> Result<u32, Failure> {
    let n: i64 = row.try_get(column)?;
    u32::try_from(n).map_err(|_| unavailable("count").into())
}

/// The current next action, the open task counts and the meeting count of each deal, for `p`.
/// A closed deal has no next action. Deals with nothing to show are present with defaults.
pub(crate) async fn viewed(
    tx: &mut Tx,
    p: &Principal,
    deals: &[Uuid],
) -> Result<HashMap<Uuid, Viewed>, Failure> {
    if deals.is_empty() {
        return Ok(HashMap::new());
    }
    let mut q = QueryBuilder::new(
        "SELECT d.id AS deal_id, na.task_key, na.kind, na.due, na.suggested, \
         (SELECT count(*) FROM crm.linked_task lt WHERE lt.company_id = d.company_id \
          AND lt.status NOT IN ('done', 'canceled') AND ",
    );
    push_readable(&mut q, p, "lt.task_id")?;
    q.push(
        ") AS task_count, (SELECT count(DISTINCT COALESCE(ti.subject_ref, ti.id::text)) \
         FROM crm.timeline_item ti WHERE ti.company_id = d.company_id AND ti.kind LIKE 'meeting.%' AND ",
    );
    push_readable(&mut q, p, "ti.visibility_entity_id")?;
    q.push(
        ") AS meeting_count FROM crm.deal d LEFT JOIN LATERAL (SELECT lt.task_key, \
         lt.next_action_kind AS kind, lt.due_date AS due, lt.suggested FROM crm.linked_task lt \
         WHERE lt.deal_id = d.id AND d.status = 'open' AND lt.next_action_kind IS NOT NULL \
         AND lt.status NOT IN ('done', 'canceled') AND ",
    );
    push_readable(&mut q, p, "lt.task_id")?;
    q.push(
        " ORDER BY lt.due_date NULLS LAST, lt.set_at, lt.task_id LIMIT 1) na ON true WHERE d.id = ANY(",
    );
    q.push_bind(deals.to_vec()).push("::uuid[])");
    let rows = q.build().fetch_all(&mut **tx).await?;
    let mut out = HashMap::new();
    for r in &rows {
        let next_action = match r.try_get::<Option<String>, _>("task_key")? {
            Some(task_key) => {
                let kind: String = r.try_get("kind")?;
                Some(NextAction {
                    task_key,
                    kind: NextActionKind::parse(&kind).ok_or_else(|| unavailable("kind"))?,
                    due: r.try_get::<Option<Date>, _>("due")?,
                    suggested: r.try_get("suggested")?,
                })
            }
            None => None,
        };
        out.insert(
            r.try_get("deal_id")?,
            Viewed {
                next_action,
                task_count: count(r, "task_count")?,
                meeting_count: count(r, "meeting_count")?,
            },
        );
    }
    Ok(out)
}
