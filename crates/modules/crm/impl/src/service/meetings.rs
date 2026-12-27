//! The Meetings feed (CC4 D10, CRM-FR-18, 22, 23). Meetings is not built yet, so the CRM exposes
//! [`MeetingFeed`]; a thin consumer in Meetings maps `meetings.meeting.*` payloads to
//! [`MeetingFact`] later.
//!
//! `crm.meeting_state` keeps each meeting's version and state, also after a cancellation, so a
//! late older `scheduled` or `held` can never recreate a cancelled meeting. One
//! timeline item per meeting and company moves from scheduled to held on one row. A held
//! meeting completes the company's `meeting` next action through the durable `crm.complete_task`
//! job, enqueued in the feed's transaction.

use std::collections::BTreeSet;

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{
    CrmError, DealUpdatedV1, FeedOutcome, FieldChange, MeetingFact, MeetingFactKind, MeetingFeed,
};
use wrapt_db::Tx;

use super::{
    Failure, Service, acl_snapshot, deals, in_tx, next_version,
    timeline::{NewItem, Refresh},
};
use crate::{matching::normalize::normalize_email, repo};

const CONSUMER: &str = "crm.meetings";

#[async_trait]
impl MeetingFeed for Service {
    async fn apply(&self, cx: &Ctx, fact: MeetingFact) -> Result<FeedOutcome, CrmError> {
        self.apply_in(cx, fact, None).await
    }

    async fn apply_in(
        &self,
        cx: &Ctx,
        fact: MeetingFact,
        project: Option<Uuid>,
    ) -> Result<FeedOutcome, CrmError> {
        self.available()?;
        let s = self.in_project_id(project);
        let project = s.project(cx, false).await?;
        // Only a project the caller named restricts the companies the fact names.
        let only = s.named_project().map(|_| project);
        let caller = cx.clone();
        Ok(in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, fact) = (s.clone(), caller.clone(), fact.clone());
            Box::pin(async move { s.apply_fact(tx, &cx, project, only, &fact).await })
        })
        .await?)
    }
}

/// The state a fact leads to, given the stored one; `None` ignores the fact.
fn next_state(kind: MeetingFactKind, stored: Option<&str>) -> Option<&'static str> {
    match kind {
        MeetingFactKind::Scheduled => Some("scheduled"),
        MeetingFactKind::Updated => match stored {
            Some("cancelled") => None,
            Some("held") => Some("held"),
            _ => Some("scheduled"),
        },
        MeetingFactKind::Cancelled => Some("cancelled"),
        MeetingFactKind::Held | MeetingFactKind::Summarized => Some("held"),
    }
}

impl Service {
    async fn apply_fact(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        only: Option<Uuid>,
        fact: &MeetingFact,
    ) -> Result<FeedOutcome, Failure> {
        let fresh = sqlx::query(
            "INSERT INTO crm.processed_event (consumer, event_id) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(CONSUMER)
        .bind(fact.event_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if fresh == 0 {
            return Ok(FeedOutcome::Duplicate);
        }
        let stored = sqlx::query(
            "SELECT version, state, starts_at, held_applied FROM crm.meeting_state \
             WHERE meeting_id = $1 FOR UPDATE",
        )
        .bind(fact.meeting_id)
        .fetch_optional(&mut **tx)
        .await?;
        let (stored_version, stored_state, stored_start, held_applied): (
            Option<i64>,
            Option<String>,
            Option<Timestamp>,
            bool,
        ) = match &stored {
            Some(r) => (
                Some(r.try_get("version")?),
                Some(r.try_get("state")?),
                r.try_get("starts_at")?,
                r.try_get("held_applied")?,
            ),
            None => (None, None, None, false),
        };
        if stored_version.is_some_and(|v| fact.version <= v) {
            return Ok(FeedOutcome::Stale);
        }
        let Some(state) = next_state(fact.kind, stored_state.as_deref()) else {
            return Ok(FeedOutcome::Stale);
        };
        let starts_at = fact.starts_at.or(stored_start);
        // The held effects run once, with the first held or summarized fact that applies: a
        // summary that overtakes the held fact (which is then stale) carries them.
        let run_held = state == "held"
            && !held_applied
            && matches!(
                fact.kind,
                MeetingFactKind::Held | MeetingFactKind::Summarized
            );
        sqlx::query(
            "INSERT INTO crm.meeting_state (meeting_id, meeting_ref, version, state, private, \
             starts_at, updated_at, held_applied) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) \
             ON CONFLICT (meeting_id) DO UPDATE SET meeting_ref = EXCLUDED.meeting_ref, \
             version = EXCLUDED.version, state = EXCLUDED.state, private = EXCLUDED.private, \
             starts_at = EXCLUDED.starts_at, updated_at = EXCLUDED.updated_at, \
             held_applied = crm.meeting_state.held_applied OR EXCLUDED.held_applied",
        )
        .bind(fact.meeting_id)
        .bind(&fact.meeting_ref)
        .bind(fact.version)
        .bind(state)
        .bind(fact.private)
        .bind(starts_at)
        .bind(cx.now())
        .bind(run_held)
        .execute(&mut **tx)
        .await?;
        let prefix = format!("meeting:{}:", fact.meeting_id);
        let companies = self.companies_of(tx, only, &fact.company_refs).await?;
        // Items of companies the meeting no longer names (or of a cancelled meeting) go.
        let keep: Vec<String> = if state == "cancelled" {
            Vec::new()
        } else {
            companies
                .iter()
                .map(|(id, _)| format!("{prefix}{id}"))
                .collect()
        };
        let dropped: Vec<Uuid> = sqlx::query_scalar(
            "DELETE FROM crm.timeline_item WHERE dedupe_key LIKE $1 || '%' \
             AND NOT (dedupe_key = ANY($2)) RETURNING company_id",
        )
        .bind(&prefix)
        .bind(&keep)
        .fetch_all(&mut **tx)
        .await?;
        // One refresh for every company the meeting touched, after all its items are written.
        let mut touched: BTreeSet<Uuid> = dropped.into_iter().collect();
        if state == "cancelled" {
            self.refresh_summaries(tx, &touched.into_iter().collect::<Vec<_>>())
                .await?;
            return Ok(FeedOutcome::Applied);
        }
        for (company, deal) in &companies {
            self.meeting_item(
                tx,
                cx,
                fact,
                state,
                starts_at,
                *company,
                *deal,
                &prefix,
                &mut touched,
            )
            .await?;
        }
        self.refresh_summaries(tx, &touched.into_iter().collect::<Vec<_>>())
            .await?;
        if run_held {
            self.meeting_held(tx, cx, project, fact, starts_at, &companies)
                .await?;
        }
        Ok(FeedOutcome::Applied)
    }

    /// The live companies named by `refs` with each one's open deal.
    pub(crate) async fn companies_of(
        &self,
        tx: &mut Tx,
        only: Option<Uuid>,
        refs: &[String],
    ) -> Result<Vec<(Uuid, Option<Uuid>)>, Failure> {
        let numbers: Vec<i64> = refs
            .iter()
            .filter_map(|r| match repo::parse_key(wrapt_crm_api::COMPANY, r) {
                Some(repo::Which::Number(n)) => Some(n),
                _ => None,
            })
            .collect();
        let mut q = sqlx::QueryBuilder::new("SELECT c.id FROM crm.company c WHERE c.number = ANY(");
        q.push_bind(numbers)
            .push(") AND c.deleted_at IS NULL AND ")
            .push(repo::adopted("c"));
        if let Some(project) = only {
            q.push(" AND ");
            repo::push_in_project(&mut q, "c.project_id", project);
        }
        q.push(" ORDER BY c.number");
        let rows = q.build().fetch_all(&mut **tx).await?;
        let found: Vec<Uuid> = rows
            .iter()
            .map(|r| r.try_get("id"))
            .collect::<Result<_, _>>()?;
        self.live_with_deal(tx, &found).await
    }

    /// The live companies among `found` (a merged company is its survivor) with each one's open
    /// deal.
    pub(crate) async fn live_with_deal(
        &self,
        tx: &mut Tx,
        found: &[Uuid],
    ) -> Result<Vec<(Uuid, Option<Uuid>)>, Failure> {
        // A merged company is its survivor (CC6 D5a).
        let mut ids: Vec<Uuid> = Vec::new();
        for row in found {
            let id = repo::canonical_company(tx, *row).await?;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let mut out = Vec::new();
        for id in ids {
            let deal: Option<Uuid> = sqlx::query_scalar(
                "SELECT d.id FROM crm.deal d JOIN crm.company c ON c.id = d.company_id \
                 WHERE d.company_id = $1 AND d.status = 'open' AND d.deleted_at IS NULL \
                   AND c.deleted_at IS NULL AND c.status <> 'merged' \
                 ORDER BY d.number LIMIT 1",
            )
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
            let live: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM crm.company WHERE id = $1 AND deleted_at IS NULL \
                 AND status <> 'merged' AND origin <> 'directory')",
            )
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
            if live {
                out.push((id, deal));
            }
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    async fn meeting_item(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        fact: &MeetingFact,
        state: &str,
        starts_at: Option<Timestamp>,
        company: Uuid,
        deal: Option<Uuid>,
        prefix: &str,
        touched: &mut BTreeSet<Uuid>,
    ) -> Result<(), Failure> {
        let dedupe_key = format!("{prefix}{company}");
        let existing =
            sqlx::query("SELECT payload, occurred_at FROM crm.timeline_item WHERE dedupe_key = $1")
                .bind(&dedupe_key)
                .fetch_optional(&mut **tx)
                .await?;
        let (mut payload, was): (Map<String, Value>, Option<Timestamp>) = match &existing {
            Some(r) => (
                r.try_get::<Value, _>("payload")?
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                Some(r.try_get("occurred_at")?),
            ),
            None => (Map::new(), None),
        };
        if fact.private {
            // Neither title nor summary is stored (OR-25).
            payload = Map::new();
            payload.insert("private".into(), json!(true));
            payload.insert("title".into(), json!("Private meeting"));
        } else {
            payload.remove("private");
            if let Some(title) = &fact.title {
                payload.insert("title".into(), json!(title));
            }
            if let Some(line) = &fact.summary_first_line {
                payload.insert("summary".into(), json!(line));
            }
        }
        let item = NewItem {
            company_id: company,
            deal_id: deal,
            person_id: None,
            occurred_at: starts_at.or(was).unwrap_or_else(|| cx.now()),
            kind: format!("meeting.{state}"),
            source_module: "meetings",
            subject_ref: Some(fact.meeting_ref.clone()),
            visibility_ref: fact.meeting_ref.clone(),
            visibility_entity_id: fact.meeting_id,
            dedupe_key,
            payload: Value::Object(payload),
        };
        self.upsert_item(tx, &item, &mut Refresh::Later(touched))
            .await
    }

    /// A meeting that took place: completes the `meeting` next action it fulfils, and moves the
    /// participants' last meeting. A private meeting leaves the persons alone.
    async fn meeting_held(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        fact: &MeetingFact,
        starts_at: Option<Timestamp>,
        companies: &[(Uuid, Option<Uuid>)],
    ) -> Result<(), Failure> {
        let at = starts_at.unwrap_or_else(|| cx.now());
        if !fact.private {
            for participant in &fact.participants {
                let Ok(n) = normalize_email(&participant.email) else {
                    continue;
                };
                let mut q = sqlx::QueryBuilder::new("UPDATE crm.person SET last_meeting_ref = ");
                q.push_bind(fact.meeting_ref.clone())
                    .push(", last_meeting_at = ")
                    .push_bind(at)
                    .push(" WHERE id IN (SELECT person_id FROM crm.person_email WHERE email = ")
                    .push_bind(n.email.clone())
                    .push(" OR match_key = ")
                    .push_bind(n.match_key.clone())
                    .push(") AND status = 'active' AND deleted_at IS NULL AND ");
                repo::push_in_project(&mut q, "project_id", project);
                q.push(" AND (last_meeting_at IS NULL OR last_meeting_at < ")
                    .push_bind(at)
                    .push(")");
                q.build().execute(&mut **tx).await?;
            }
        }
        // The feed records items while the module is off but completes nothing.
        if self.enabled(cx).is_err() {
            return Ok(());
        }
        for (_, deal) in companies {
            let Some(deal) = deal else { continue };
            let n = self
                .enqueue_meeting_completion(tx, *deal, &format!("meeting:{}", fact.meeting_ref), at)
                .await?;
            if n > 0 {
                let meeting = (!fact.private).then_some(fact.meeting_ref.as_str());
                self.completed_by(tx, cx, *deal, meeting).await?;
            }
        }
        Ok(())
    }

    /// Records on the deal that a meeting fulfilled its next action: a `crm.deal.updated` whose
    /// activity entry reads "Completed by M-43". The change names the meeting only, never the
    /// task. A private meeting is not named (it would show the reference to every reader of the
    /// deal); the entry then reads "Completed by a meeting".
    async fn completed_by(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        deal_id: Uuid,
        meeting: Option<&str>,
    ) -> Result<(), Failure> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{} WHERE d.id = $1 FOR UPDATE OF d",
            repo::DEAL_SELECT
        )))
        .bind(deal_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(row) = row else { return Ok(()) };
        let deal = repo::deal_of(&row)?;
        let version = next_version(deal.version)?;
        sqlx::query("UPDATE crm.deal SET version = $2, updated_at = $3 WHERE id = $1")
            .bind(deal_id)
            .bind(version)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
        let mut changes = std::collections::BTreeMap::new();
        let (field, to) = match meeting {
            Some(reference) => ("completed_by", json!(reference)),
            None => ("completed_by_meeting", json!(true)),
        };
        changes.insert(
            field.to_owned(),
            FieldChange {
                from: Value::Null,
                to,
            },
        );
        self.emit(
            tx,
            "crm.deal.updated",
            &deal.key(),
            deal.id,
            version,
            &DealUpdatedV1 {
                company_id: deal.company_id,
                changes,
            },
            acl_snapshot(&deal.guard())?,
            deals::facets(&deal),
        )
        .await
    }
}
