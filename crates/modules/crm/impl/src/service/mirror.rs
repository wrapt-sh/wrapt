//! The linked-task projection and the deals' next-action mirror (CC4 D8).
//!
//! `crm.linked_task` holds every task whose source is a deal (`via = source`) or whose
//! `custom.company` names a company (`via = company_field`). A row is written from a task's
//! **current snapshot** (never from a delta) and only when the snapshot's version is newer than
//! the stored one, so reversed delivery and same-version sibling events converge.
//! The mirror columns of the deal are internal: no event, facet or activity entry carries a task
//! key, kind or due date; readers get `next_action` per viewer from `service::next`.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Date, refs::HumanKey};
use wrapt_crm_api::{COMPANY, DEAL, DealNextActionChangedV1, NextActionKind};
use wrapt_db::Tx;
use wrapt_tasks_api::{Task, TaskStatus};

use super::{Failure, Service, acl_snapshot, deals, next_version, timeline::NewItem};
use crate::repo;

/// The mirror columns of a deal.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mirror {
    task_id: Option<Uuid>,
    kind: Option<String>,
    due: Option<Date>,
    key: Option<String>,
    suggested: bool,
}

/// Where a task belongs in the CRM, if anywhere.
struct Link {
    company: Uuid,
    deal: Option<Uuid>,
    via: &'static str,
}

fn number_of(prefix: wrapt_core::refs::Prefix, text: &str) -> Option<i64> {
    let key: HumanKey = text.parse().ok()?;
    (key.prefix() == prefix && key.to_string() == text)
        .then(|| i64::try_from(key.number()).ok())
        .flatten()
}

/// The next-action kind of a task: `custom.next_action_kind`, else the source's
/// `meta.next_action`, so a kind changed in place is seen.
pub(crate) fn kind_of(task: &Task) -> Option<NextActionKind> {
    task.custom
        .get("next_action_kind")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            task.source
                .as_ref()
                .and_then(|s| s.meta.as_ref())
                .and_then(|m| m.get("next_action"))
                .and_then(serde_json::Value::as_str)
        })
        .and_then(NextActionKind::parse)
}

impl Service {
    /// Resolves the CRM entities a task snapshot belongs to.
    async fn link_of(&self, tx: &mut Tx, task: &Task) -> Result<Option<Link>, Failure> {
        if let Some(number) = task
            .source
            .as_ref()
            .and_then(|s| number_of(DEAL, &s.reference))
        {
            let found: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM crm.deal WHERE number = $1")
                    .bind(number)
                    .fetch_optional(&mut **tx)
                    .await?;
            if let Some(found) = found {
                // A deal merged into another is the surviving deal (CC6 D5a).
                let id = repo::canonical_deal(tx, found).await?;
                let company: Uuid =
                    sqlx::query_scalar("SELECT company_id FROM crm.deal WHERE id = $1")
                        .bind(id)
                        .fetch_one(&mut **tx)
                        .await?;
                return Ok(Some(Link {
                    company: repo::canonical_company(tx, company).await?,
                    deal: Some(id),
                    via: "source",
                }));
            }
        }
        if let Some(number) = task
            .custom
            .get("company")
            .and_then(serde_json::Value::as_str)
            .and_then(|c| number_of(COMPANY, c))
        {
            let id: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM crm.company WHERE number = $1")
                    .bind(number)
                    .fetch_optional(&mut **tx)
                    .await?;
            if let Some(company) = id {
                return Ok(Some(Link {
                    company: repo::canonical_company(tx, company).await?,
                    deal: None,
                    via: "company_field",
                }));
            }
        }
        Ok(None)
    }

    /// Projects one task into `crm.linked_task`: `Some(snapshot)` is the task's current state,
    /// `None` a task that is gone. Returns the deals whose mirror may have changed.
    pub(crate) async fn project_task(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        task_id: Uuid,
        snapshot: Option<&Task>,
    ) -> Result<Vec<Uuid>, Failure> {
        let existing = sqlx::query(
            "SELECT deal_id, task_version FROM crm.linked_task WHERE task_id = $1 FOR UPDATE",
        )
        .bind(task_id)
        .fetch_optional(&mut **tx)
        .await?;
        let (old_deal, old_version): (Option<Uuid>, Option<i64>) = match &existing {
            Some(r) => (r.try_get("deal_id")?, Some(r.try_get("task_version")?)),
            None => (None, None),
        };
        let live = snapshot.filter(|t| t.deleted_at.is_none() && t.archived_at.is_none());
        let link = match live {
            Some(task) => self.link_of(tx, task).await?,
            None => None,
        };
        let (Some(task), Some(link)) = (live, link) else {
            if existing.is_some() {
                sqlx::query("DELETE FROM crm.linked_task WHERE task_id = $1")
                    .bind(task_id)
                    .execute(&mut **tx)
                    .await?;
            }
            return Ok(old_deal.into_iter().collect());
        };
        if old_version.is_some_and(|v| v >= task.version.get()) {
            // Not newer than what the projection holds: nothing to write.
            return Ok(old_deal.into_iter().collect());
        }
        sqlx::query(
            "INSERT INTO crm.linked_task (task_id, task_key, company_id, deal_id, via, \
             next_action_kind, status, suggested, due_date, assignee_id, task_version, set_at, \
             updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
             ON CONFLICT (task_id) DO UPDATE SET task_key = EXCLUDED.task_key, \
             company_id = EXCLUDED.company_id, deal_id = EXCLUDED.deal_id, via = EXCLUDED.via, \
             next_action_kind = EXCLUDED.next_action_kind, status = EXCLUDED.status, \
             suggested = EXCLUDED.suggested, due_date = EXCLUDED.due_date, \
             assignee_id = EXCLUDED.assignee_id, task_version = EXCLUDED.task_version, \
             set_at = CASE WHEN crm.linked_task.next_action_kind IS DISTINCT FROM \
                 EXCLUDED.next_action_kind THEN $14 ELSE crm.linked_task.set_at END, \
             updated_at = EXCLUDED.updated_at",
        )
        .bind(task_id)
        .bind(&task.key)
        .bind(link.company)
        .bind(link.deal)
        .bind(link.via)
        .bind(kind_of(task).map(NextActionKind::as_str))
        .bind(task.status.as_str())
        .bind(task.status == TaskStatus::Suggested)
        .bind(task.due_date)
        .bind(task.assignee_id.map(|u| u.as_uuid()))
        .bind(task.version.get())
        .bind(task.created_at)
        .bind(cx.now())
        // A next action changed in place (for example into a Meeting) is effective from the
        // change, not from the task's creation.
        .bind(task.updated_at)
        .execute(&mut **tx)
        .await?;
        self.task_items(tx, cx, task, &link).await?;
        let mut touched: Vec<Uuid> = old_deal.into_iter().collect();
        touched.extend(link.deal);
        touched.sort_unstable();
        touched.dedup();
        Ok(touched)
    }

    /// Writes the task's timeline items (D11): `task.created` once the task is accepted and
    /// `task.completed` once it is done. `visibility_ref` is the task, so only readers of the
    /// task see them and a restricted task counts in `hidden_count` for everyone else.
    async fn task_items(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        task: &Task,
        link: &Link,
    ) -> Result<(), Failure> {
        let id = task.id.as_uuid();
        let item = |kind: &str, suffix: &str, at| NewItem {
            company_id: link.company,
            deal_id: link.deal,
            person_id: None,
            occurred_at: at,
            kind: kind.to_owned(),
            source_module: "tasks",
            subject_ref: Some(task.key.clone()),
            visibility_ref: task.key.clone(),
            visibility_entity_id: id,
            dedupe_key: format!("task:{id}:{suffix}"),
            payload: json!({"title": task.title}),
        };
        if task.status != TaskStatus::Suggested {
            self.insert_item(tx, &item("task.created", "created", task.created_at))
                .await?;
        }
        if task.status == TaskStatus::Done {
            let at = task.completed_at.unwrap_or_else(|| cx.now());
            self.insert_item(tx, &item("task.completed", "completed", at))
                .await?;
        }
        Ok(())
    }

    /// Recomputes a deal's mirror from `linked_task`: the earliest-due open next-action task
    /// (ties by `set_at`) and the start of the stretch without an accepted one. Writes the deal
    /// and emits `crm.deal.next_action_changed` (naming only the deal) when the shown task
    /// changed. Returns whether it did.
    pub(crate) async fn recompute_mirror(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        deal_id: Uuid,
    ) -> Result<bool, Failure> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{} WHERE d.id = $1 FOR UPDATE OF d",
            repo::DEAL_SELECT
        )))
        .bind(deal_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(row) = row else { return Ok(false) };
        let deal = repo::deal_of(&row)?;
        let old = sqlx::query(
            "SELECT next_action_task_id, next_action_kind, next_action_due, next_action_key, \
             next_action_suggested, no_next_action_since FROM crm.deal WHERE id = $1",
        )
        .bind(deal_id)
        .fetch_one(&mut **tx)
        .await?;
        let before = Mirror {
            task_id: old.try_get("next_action_task_id")?,
            kind: old.try_get("next_action_kind")?,
            due: old.try_get("next_action_due")?,
            key: old.try_get("next_action_key")?,
            suggested: old.try_get("next_action_suggested")?,
        };
        let since: Option<wrapt_core::Timestamp> = old.try_get("no_next_action_since")?;
        let open = deal.status == "open" && deal.deleted_at.is_none();
        let after = if open {
            sqlx::query(
                "SELECT task_id, task_key, next_action_kind, due_date, suggested \
                 FROM crm.linked_task WHERE deal_id = $1 AND next_action_kind IS NOT NULL \
                 AND status NOT IN ('done', 'canceled') \
                 ORDER BY due_date NULLS LAST, set_at, task_id LIMIT 1",
            )
            .bind(deal_id)
            .fetch_optional(&mut **tx)
            .await?
            .map(|r| -> Result<Mirror, sqlx::Error> {
                Ok(Mirror {
                    task_id: Some(r.try_get("task_id")?),
                    kind: Some(r.try_get("next_action_kind")?),
                    due: r.try_get("due_date")?,
                    key: Some(r.try_get("task_key")?),
                    suggested: r.try_get("suggested")?,
                })
            })
            .transpose()?
        } else {
            None
        }
        .unwrap_or(Mirror {
            task_id: None,
            kind: None,
            due: None,
            key: None,
            suggested: false,
        });
        let accepted: bool = open
            && sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM crm.linked_task WHERE deal_id = $1 \
                 AND next_action_kind IS NOT NULL AND status NOT IN ('done', 'canceled') \
                 AND NOT suggested)",
            )
            .bind(deal_id)
            .fetch_one(&mut **tx)
            .await?;
        let new_since = if open && !accepted {
            Some(since.unwrap_or_else(|| cx.now()))
        } else {
            None
        };
        if after == before {
            if new_since != since {
                sqlx::query("UPDATE crm.deal SET no_next_action_since = $2 WHERE id = $1")
                    .bind(deal_id)
                    .bind(new_since)
                    .execute(&mut **tx)
                    .await?;
            }
            return Ok(false);
        }
        let version = next_version(deal.version)?;
        sqlx::query(
            "UPDATE crm.deal SET next_action_task_id = $2, next_action_kind = $3, \
             next_action_due = $4, next_action_key = $5, next_action_suggested = $6, \
             no_next_action_since = $7, version = $8, updated_at = $9 WHERE id = $1",
        )
        .bind(deal_id)
        .bind(after.task_id)
        .bind(&after.kind)
        .bind(after.due)
        .bind(&after.key)
        .bind(after.suggested)
        .bind(new_since)
        .bind(version)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        self.emit(
            tx,
            "crm.deal.next_action_changed",
            &deal.key(),
            deal.id,
            version,
            &DealNextActionChangedV1 { deal: deal.key() },
            acl_snapshot(&deal.guard())?,
            deals::facets(&deal),
        )
        .await?;
        Ok(true)
    }

    /// Projects a task and recomputes every deal it touched.
    pub(crate) async fn apply_task(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        task_id: Uuid,
        snapshot: Option<&Task>,
    ) -> Result<(), Failure> {
        for deal in self.project_task(tx, cx, task_id, snapshot).await? {
            self.recompute_mirror(tx, cx, deal).await?;
        }
        Ok(())
    }
}
