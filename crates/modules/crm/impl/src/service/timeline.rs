//! The company timeline (CC4 D11, ADR-0081): items written by the `crm.timeline` consumer, the
//! `crm.tasks` consumer and the Meetings feed, the per-viewer read path with its hidden count, the
//! cross-company read, and the company summary.
//!
//! Every item carries `visibility_entity_id`, the graph id of the entity that decides who may see
//! it: the meeting, task or note for items taken from them, the company or deal itself for the
//! CRM's own items. One predicate, `push_readable`, authorizes all of them.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{COMPANY, CrmError, PERSON, TimelineItem, TimelinePage};
use wrapt_db::Tx;
use wrapt_events::Event;
use wrapt_graph::sql::push_readable;

use super::mail::{EMAIL_SENT, redacted};
use super::{Failure, Service, invalid, require_row, unavailable};
use crate::repo::{self, Which};
use crate::signals;

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

/// One item to write.
#[derive(Debug, Clone)]
pub(crate) struct NewItem {
    pub(crate) company_id: Uuid,
    pub(crate) deal_id: Option<Uuid>,
    pub(crate) person_id: Option<Uuid>,
    pub(crate) occurred_at: Timestamp,
    pub(crate) kind: String,
    pub(crate) source_module: &'static str,
    pub(crate) subject_ref: Option<String>,
    pub(crate) visibility_ref: String,
    pub(crate) visibility_entity_id: Uuid,
    pub(crate) dedupe_key: String,
    pub(crate) payload: Value,
}

/// What the `kinds` groups select: LIKE patterns on the item kind, and whether every item a rule
/// marked as a signal counts (the `signal` group). No groups means every kind.
#[derive(Debug, Default, Clone)]
pub(crate) struct KindFilter {
    patterns: Vec<String>,
    signals: bool,
}

impl KindFilter {
    /// Exactly these LIKE patterns.
    pub(crate) fn of(patterns: &[&str]) -> Self {
        Self {
            patterns: patterns.iter().map(|p| (*p).to_owned()).collect(),
            signals: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.patterns.is_empty() && !self.signals
    }

    /// `AND (kind LIKE ANY(..) OR signal_rule_key IS NOT NULL)` for the selected groups.
    fn push(&self, q: &mut QueryBuilder<sqlx::Postgres>) {
        if self.is_empty() {
            return;
        }
        q.push(" AND (");
        if !self.patterns.is_empty() {
            q.push("ti.kind LIKE ANY(")
                .push_bind(self.patterns.clone())
                .push(")");
        }
        if self.signals {
            if !self.patterns.is_empty() {
                q.push(" OR ");
            }
            q.push("ti.signal_rule_key IS NOT NULL");
        }
        q.push(")");
    }
}

fn kind_patterns(kinds: &[String]) -> Result<KindFilter, CrmError> {
    let mut out: BTreeSet<&'static str> = BTreeSet::new();
    let mut signals = false;
    for kind in kinds {
        match kind.as_str() {
            "crm" => {
                out.insert("crm.%");
                out.insert("enrichment.%");
            }
            "meeting" => {
                out.insert("meeting.%");
            }
            "task" => {
                out.insert("task.%");
            }
            "note" => {
                out.insert("note.%");
            }
            "web" => {
                out.insert("web.%");
            }
            "product" => {
                out.insert("product.%");
            }
            "revenue" => {
                out.insert("revenue.%");
            }
            "ab" => {
                out.insert("ab.%");
            }
            "signal" => signals = true,
            _ => {
                return Err(invalid(
                    "/kinds",
                    "A kind must be crm, meeting, task, note, web, product, revenue, ab or signal.",
                ));
            }
        }
    }
    Ok(KindFilter {
        patterns: out.into_iter().map(str::to_owned).collect(),
        signals,
    })
}

pub(crate) fn page_size(limit: Option<u32>) -> Result<i64, CrmError> {
    let n = limit.unwrap_or(DEFAULT_LIMIT);
    if n == 0 || n > MAX_LIMIT {
        return Err(invalid("/limit", "The limit must be between 1 and 200."));
    }
    Ok(i64::from(n))
}

/// The keyset position `(occurred_at, id)` of a cursor: `<microseconds>.<uuid>`.
pub(crate) fn parse_cursor(cursor: &str) -> Result<(Timestamp, Uuid), CrmError> {
    let bad = || invalid("/cursor", "The cursor is not valid.");
    let (micros, id) = cursor.split_once('.').ok_or_else(bad)?;
    let micros: i64 = micros.parse().map_err(|_| bad())?;
    let at = jiff::Timestamp::from_microsecond(micros).map_err(|_| bad())?;
    Ok((
        Timestamp::from_jiff(at),
        Uuid::parse_str(id).map_err(|_| bad())?,
    ))
}

pub(crate) fn cursor_of(at: Timestamp, id: Uuid) -> String {
    format!("{}.{id}", at.as_jiff().as_microsecond())
}

#[derive(Deserialize)]
struct LinkPayload {
    from: LinkEnd,
    to: LinkEnd,
    kind: String,
    link_id: Uuid,
}

#[derive(Deserialize)]
struct LinkEnd {
    id: Uuid,
    #[serde(rename = "ref")]
    reference: String,
}

fn str_of<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(Value::as_str)
}

/// Rewrites string members of an object payload that name a merged entity's key.
fn rekey_payload(payload: &mut Value, from: &str, to: &str) {
    if let Some(map) = payload.as_object_mut() {
        for value in map.values_mut() {
            if value.as_str() == Some(from) {
                *value = Value::String(to.to_owned());
            }
        }
    }
}

/// An item that names a company, deal or person merged since (a late writer, CC6 D5a) is
/// written to the survivor: the references to the merged entity, including the entity that
/// decides who may see the item and the keys in the payload, follow it.
pub(crate) async fn canonical_item(tx: &mut Tx, item: &NewItem) -> Result<NewItem, Failure> {
    let mut out = item.clone();
    let company = repo::canonical_company(tx, item.company_id).await?;
    if company != item.company_id {
        let (old, new) = (
            repo::key_of(tx, "company", item.company_id).await?,
            repo::key_of(tx, "company", company).await?,
        );
        if out.visibility_entity_id == item.company_id {
            out.visibility_entity_id = company;
            if let Some(new) = &new {
                out.visibility_ref.clone_from(new);
            }
        }
        if let (Some(old), Some(new)) = (&old, &new) {
            if out.subject_ref.as_deref() == Some(old) {
                out.subject_ref = Some(new.clone());
            }
            rekey_payload(&mut out.payload, old, new);
        }
        out.company_id = company;
    }
    if let Some(deal) = item.deal_id {
        let canonical = repo::canonical_deal(tx, deal).await?;
        if canonical != deal {
            let (old, new) = (
                repo::key_of(tx, "deal", deal).await?,
                repo::key_of(tx, "deal", canonical).await?,
            );
            if out.visibility_entity_id == deal {
                out.visibility_entity_id = canonical;
                if let Some(new) = &new {
                    out.visibility_ref.clone_from(new);
                }
            }
            if let (Some(old), Some(new)) = (&old, &new) {
                if out.subject_ref.as_deref() == Some(old) {
                    out.subject_ref = Some(new.clone());
                }
                rekey_payload(&mut out.payload, old, new);
            }
            out.deal_id = Some(canonical);
        }
    }
    if let Some(person) = item.person_id {
        out.person_id = Some(repo::canonical_person(tx, person).await?);
    }
    Ok(out)
}

/// When a write refreshes the summary of the company it touched: right away, or later, by the
/// caller that writes for many companies in one transaction and refreshes them once.
pub(crate) enum Refresh<'a> {
    /// Refresh before returning (every single-writer path).
    Now,
    /// Record the company in the set; the caller runs `refresh_summaries` for the set.
    Later(&'a mut BTreeSet<Uuid>),
}

impl Service {
    /// Writes an item once: a repeated `dedupe_key` changes nothing. Returns whether it was new.
    pub(crate) async fn insert_item(&self, tx: &mut Tx, item: &NewItem) -> Result<bool, Failure> {
        self.insert_item_with(tx, item, &mut Refresh::Now).await
    }

    /// [`insert_item`](Self::insert_item) with the summary refresh either done now or recorded
    /// for the caller to run once for a batch.
    pub(crate) async fn insert_item_with(
        &self,
        tx: &mut Tx,
        item: &NewItem,
        refresh: &mut Refresh<'_>,
    ) -> Result<bool, Failure> {
        let item = &canonical_item(tx, item).await?;
        let done = sqlx::query(
            "INSERT INTO crm.timeline_item (id, company_id, deal_id, person_id, occurred_at, kind, \
             source_module, subject_ref, visibility_ref, visibility_entity_id, dedupe_key, payload, \
             updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) \
             ON CONFLICT (dedupe_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(item.company_id)
        .bind(item.deal_id)
        .bind(item.person_id)
        .bind(item.occurred_at)
        .bind(&item.kind)
        .bind(item.source_module)
        .bind(&item.subject_ref)
        .bind(&item.visibility_ref)
        .bind(item.visibility_entity_id)
        .bind(&item.dedupe_key)
        .bind(&item.payload)
        .bind(self.deps.clock.now())
        .execute(&mut **tx)
        .await?;
        if done.rows_affected() > 0 {
            self.refresh_or_defer(tx, refresh, item.company_id).await?;
        }
        Ok(done.rows_affected() > 0)
    }

    /// Writes an item, or refreshes the one with the same `dedupe_key` (a meeting's item moves
    /// from scheduled to held on one row). The summary refresh is done now or recorded for the
    /// caller to run once for a batch.
    pub(crate) async fn upsert_item(
        &self,
        tx: &mut Tx,
        item: &NewItem,
        refresh: &mut Refresh<'_>,
    ) -> Result<(), Failure> {
        let item = &canonical_item(tx, item).await?;
        sqlx::query(
            "INSERT INTO crm.timeline_item (id, company_id, deal_id, person_id, occurred_at, kind, \
             source_module, subject_ref, visibility_ref, visibility_entity_id, dedupe_key, payload, \
             updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) \
             ON CONFLICT (dedupe_key) DO UPDATE SET deal_id = EXCLUDED.deal_id, \
             occurred_at = EXCLUDED.occurred_at, kind = EXCLUDED.kind, \
             subject_ref = EXCLUDED.subject_ref, visibility_ref = EXCLUDED.visibility_ref, \
             visibility_entity_id = EXCLUDED.visibility_entity_id, payload = EXCLUDED.payload, \
             updated_at = EXCLUDED.updated_at",
        )
        .bind(Uuid::now_v7())
        .bind(item.company_id)
        .bind(item.deal_id)
        .bind(item.person_id)
        .bind(item.occurred_at)
        .bind(&item.kind)
        .bind(item.source_module)
        .bind(&item.subject_ref)
        .bind(&item.visibility_ref)
        .bind(item.visibility_entity_id)
        .bind(&item.dedupe_key)
        .bind(&item.payload)
        .bind(self.deps.clock.now())
        .execute(&mut **tx)
        .await?;
        self.refresh_or_defer(tx, refresh, item.company_id).await
    }

    /// Removes the item with this key (an unlinked note), if any.
    pub(crate) async fn remove_item(&self, tx: &mut Tx, dedupe_key: &str) -> Result<(), Failure> {
        let company: Option<Uuid> = sqlx::query_scalar(
            "DELETE FROM crm.timeline_item WHERE dedupe_key = $1 RETURNING company_id",
        )
        .bind(dedupe_key)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(company) = company {
            self.refresh_summary(tx, company).await?;
        }
        Ok(())
    }

    /// Refreshes `company` now, or records it in the caller's set to be refreshed once.
    pub(crate) async fn refresh_or_defer(
        &self,
        tx: &mut Tx,
        refresh: &mut Refresh<'_>,
        company: Uuid,
    ) -> Result<(), Failure> {
        match refresh {
            Refresh::Now => self.refresh_summary(tx, company).await,
            Refresh::Later(set) => {
                set.insert(company);
                Ok(())
            }
        }
    }

    /// Recomputes one company's summary: a one-element [`refresh_summaries`](Self::refresh_summaries).
    pub(crate) async fn refresh_summary(&self, tx: &mut Tx, company: Uuid) -> Result<(), Failure> {
        self.refresh_summaries(tx, &[company]).await
    }

    /// Recomputes the summaries of `companies` (merged ones through their survivor) from their
    /// timelines: the latest item, the latest `meeting.held` and the earliest future
    /// `meeting.scheduled`, then the signal columns (web, product, revenue). The statement count
    /// does not depend on the number of companies. `crm.reconcile` computes the first three for
    /// every company. The upsert takes the summary rows in id order, so concurrent refreshes of
    /// overlapping sets do not deadlock; the signal-column `UPDATE ... FROM UNNEST` statements are
    /// fed the ids sorted but Postgres does not promise their lock order.
    pub(crate) async fn refresh_summaries(
        &self,
        tx: &mut Tx,
        companies: &[Uuid],
    ) -> Result<(), Failure> {
        // A summary is never written for a merged company (CC6 D5a).
        let ids = repo::canonical_companies(tx, companies).await?;
        if ids.is_empty() {
            return Ok(());
        }
        let now = self.deps.clock.now();
        sqlx::query(
            "INSERT INTO crm.company_summary (company_id, last_activity_at, last_meeting_at, \
                 next_meeting_at, refreshed_at) \
             SELECT c.id, \
                 max(t.occurred_at) FILTER (WHERE t.occurred_at <= $1), \
                 max(t.occurred_at) FILTER (WHERE t.kind = 'meeting.held'), \
                 min(t.occurred_at) FILTER (WHERE t.kind = 'meeting.scheduled' AND t.occurred_at >= $1), \
                 $1 \
             FROM crm.company c LEFT JOIN crm.timeline_item t ON t.company_id = c.id \
                 AND (t.payload->>'private') IS DISTINCT FROM 'true' \
             WHERE c.id = ANY($2) GROUP BY c.id ORDER BY c.id \
             ON CONFLICT (company_id) DO UPDATE SET last_activity_at = EXCLUDED.last_activity_at, \
                 last_meeting_at = EXCLUDED.last_meeting_at, next_meeting_at = EXCLUDED.next_meeting_at, \
                 refreshed_at = EXCLUDED.refreshed_at",
        )
        .bind(now)
        .bind(&ids)
        .execute(&mut **tx)
        .await?;
        self.refresh_signal_columns_many(tx, &ids).await
    }

    // ------------------------------------------------------------------------------ writing

    /// Turns one `crm.*` or `graph.link.*` event into its timeline item (D11).
    pub(crate) async fn record_event(&self, tx: &mut Tx, event: &Event) -> Result<(), Failure> {
        let kind = event.event_type.as_str();
        let reference = event.subject.reference.to_string();
        let payload = &event.payload;
        if kind.starts_with("graph.link.") {
            return self.record_link(tx, event).await;
        }
        let (company_id, deal, label): (Uuid, Option<(Uuid, String)>, &str) =
            if let Some(rest) = kind.strip_prefix("crm.company.") {
                let label = match rest {
                    "created" => "crm.created",
                    "deleted" => "crm.deleted",
                    "restored" => "crm.restored",
                    "updated" => return self.record_contacts(tx, event).await,
                    _ => return Ok(()),
                };
                (event.subject.id, None, label)
            } else if let Some(rest) = kind.strip_prefix("crm.deal.") {
                let label = match rest {
                    "created" => "crm.created",
                    "stage_changed" => "crm.stage_changed",
                    "owner_changed" => "crm.owner_changed",
                    "closed" => "crm.closed",
                    "reopened" => "crm.reopened",
                    _ => return Ok(()),
                };
                let company: Option<Uuid> =
                    sqlx::query_scalar("SELECT company_id FROM crm.deal WHERE id = $1")
                        .bind(event.subject.id)
                        .fetch_optional(&mut **tx)
                        .await?;
                let Some(company) = company else {
                    return Ok(());
                };
                (company, Some((event.subject.id, reference.clone())), label)
            } else {
                return Ok(());
            };
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM crm.company WHERE id = $1)")
                .bind(company_id)
                .fetch_one(&mut **tx)
                .await?;
        if !exists {
            return Ok(());
        }
        let body = match kind {
            "crm.deal.created" => {
                json!({"entity": "deal", "deal": reference, "stage": str_of(payload, "stage")})
            }
            "crm.company.created" => json!({"entity": "company", "company": reference}),
            "crm.deal.stage_changed" => json!({
                "deal": reference, "from_stage": str_of(payload, "from_stage"),
                "to_stage": str_of(payload, "to_stage"),
            }),
            "crm.deal.owner_changed" => json!({
                "deal": reference, "from": payload.get("from"), "to": payload.get("to"),
            }),
            "crm.deal.closed" => json!({
                "deal": reference, "outcome": str_of(payload, "outcome"),
                "reason": str_of(payload, "reason"),
            }),
            "crm.deal.reopened" => json!({
                "deal": reference, "stage": str_of(payload, "stage"),
            }),
            _ => json!({"entity": "company", "company": reference}),
        };
        self.insert_item(
            tx,
            &NewItem {
                company_id,
                deal_id: deal.as_ref().map(|(id, _)| *id),
                person_id: None,
                occurred_at: event.occurred_at,
                kind: label.to_owned(),
                source_module: "crm",
                subject_ref: Some(reference.clone()),
                // The CRM's own items point at the company or deal itself.
                visibility_ref: reference,
                visibility_entity_id: event.subject.id,
                dedupe_key: format!("event:{}", event.id),
                payload: body,
            },
        )
        .await?;
        Ok(())
    }

    /// `crm.company.updated` with new contacts: one `crm.contact_added` item per added person.
    async fn record_contacts(&self, tx: &mut Tx, event: &Event) -> Result<(), Failure> {
        let list = |side: &str| -> BTreeSet<String> {
            event
                .payload
                .pointer(&format!("/changes/contacts/{side}"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        };
        let (before, after) = (list("from"), list("to"));
        let reference = event.subject.reference.to_string();
        for person in after.difference(&before) {
            let Some(Which::Number(number)) = repo::parse_key(PERSON, person) else {
                continue;
            };
            let id: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM crm.person WHERE number = $1")
                    .bind(number)
                    .fetch_optional(&mut **tx)
                    .await?;
            self.insert_item(
                tx,
                &NewItem {
                    company_id: event.subject.id,
                    deal_id: None,
                    person_id: id,
                    occurred_at: event.occurred_at,
                    kind: "crm.contact_added".to_owned(),
                    source_module: "crm",
                    subject_ref: Some(person.clone()),
                    visibility_ref: reference.clone(),
                    visibility_entity_id: event.subject.id,
                    dedupe_key: format!("event:{}:{person}", event.id),
                    payload: json!({"person": person}),
                },
            )
            .await?;
        }
        Ok(())
    }

    /// A note linked to a company or deal (`attached`, `mentions`) becomes `note.attached`; the
    /// unlink removes it.
    async fn record_link(&self, tx: &mut Tx, event: &Event) -> Result<(), Failure> {
        let Ok(link) = serde_json::from_value::<LinkPayload>(event.payload.clone()) else {
            return Ok(());
        };
        if !matches!(link.kind.as_str(), "attached" | "mentions")
            || !link.from.reference.starts_with("N-")
        {
            return Ok(());
        }
        let dedupe_key = format!("note:{}", link.link_id);
        if event.event_type == "graph.link.deleted" {
            return self.remove_item(tx, &dedupe_key).await;
        }
        let target = if link.to.reference.starts_with("C-") {
            sqlx::query(
                "SELECT id AS company_id, NULL::uuid AS deal_id FROM crm.company WHERE id = $1",
            )
        } else if link.to.reference.starts_with("D-") {
            sqlx::query("SELECT company_id, id AS deal_id FROM crm.deal WHERE id = $1")
        } else {
            return Ok(());
        };
        let Some(row) = target.bind(link.to.id).fetch_optional(&mut **tx).await? else {
            return Ok(());
        };
        self.insert_item(
            tx,
            &NewItem {
                company_id: row.try_get("company_id")?,
                deal_id: row.try_get("deal_id")?,
                person_id: None,
                occurred_at: event.occurred_at,
                kind: "note.attached".to_owned(),
                source_module: "notes",
                subject_ref: Some(link.from.reference.clone()),
                visibility_ref: link.from.reference,
                visibility_entity_id: link.from.id,
                dedupe_key,
                payload: json!({"link": link.kind}),
            },
        )
        .await?;
        Ok(())
    }

    // ------------------------------------------------------------------------------- reading

    /// The timeline of one company, as the viewer may read it.
    pub(crate) async fn company_timeline(
        &self,
        cx: &Ctx,
        key: &str,
        kinds: &[String],
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<TimelinePage, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let patterns = kind_patterns(kinds)?;
        let size = page_size(limit)?;
        let after = cursor.map(parse_cursor).transpose()?;
        let mut tx = self.begin(cx).await?;
        let mut company =
            repo::read_company_any(&mut tx, cx.principal(), which, false, false).await?;
        if company.status == "merged" {
            // The timeline of a merged key is the survivor's (CC6 D9).
            let survivor = repo::merged_into(&mut tx, "company", company.id)
                .await?
                .ok_or(CrmError::NotFound)?;
            company =
                repo::read_company(&mut tx, cx.principal(), Which::Id(survivor), false, false)
                    .await?;
        }
        require_row(cx, Action::Read, &company.guard())?;
        let page = self
            .read_items(&mut tx, cx, Some(company.id), None, &patterns, after, size)
            .await?;
        tx.rollback().await?;
        Ok(page)
    }

    /// Items of every readable company, optionally since a time.
    pub(crate) async fn timeline_since_in(
        &self,
        cx: &Ctx,
        since: Option<Timestamp>,
        kinds: &[String],
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<TimelinePage, Failure> {
        self.enabled(cx)?;
        let patterns = kind_patterns(kinds)?;
        let size = page_size(limit)?;
        let after = cursor.map(parse_cursor).transpose()?;
        let mut tx = self.begin(cx).await?;
        let page = self
            .read_items(&mut tx, cx, None, since, &patterns, after, size)
            .await?;
        tx.rollback().await?;
        Ok(page)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn read_items(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: Option<Uuid>,
        since: Option<Timestamp>,
        patterns: &KindFilter,
        after: Option<(Timestamp, Uuid)>,
        size: i64,
    ) -> Result<TimelinePage, Failure> {
        let p = cx.principal();
        let scope = |q: &mut QueryBuilder<sqlx::Postgres>| -> Result<(), Failure> {
            q.push(" WHERE c.deleted_at IS NULL");
            match company {
                Some(id) => {
                    q.push(" AND ti.company_id = ").push_bind(id);
                }
                None => {
                    q.push(" AND ");
                    repo::visible(q, p, "c")?;
                }
            }
            if let Some(since) = since {
                q.push(" AND ti.occurred_at >= ").push_bind(since);
            }
            patterns.push(q);
            Ok(())
        };
        let revenue = signals::holds_revenue(p);
        let mut q = QueryBuilder::new(
            "SELECT ti.id, ti.kind, ti.occurred_at, ti.source_module, ti.subject_ref, ti.payload, \
             c.number AS company_number, \
             CASE WHEN d.id IS NOT NULL AND ",
        );
        repo::visible_deal(&mut q, p, "d")?;
        q.push(" THEN d.number END AS deal_number, CASE WHEN pe.id IS NOT NULL AND ");
        repo::visible(&mut q, p, "pe")?;
        // Whether the viewer may read the item's source: an `email.sent` item of a company the
        // viewer reads is shown anyway, as a stub when the source is not theirs (ML1b, N2).
        q.push(" THEN pe.number END AS person_number, ");
        push_readable(&mut q, p, "ti.visibility_entity_id")?;
        q.push(
            " AS source_readable \
             FROM crm.timeline_item ti JOIN crm.company c ON c.id = ti.company_id \
             LEFT JOIN crm.deal d ON d.id = ti.deal_id \
             LEFT JOIN crm.person pe ON pe.id = ti.person_id",
        );
        scope(&mut q)?;
        q.push(" AND (");
        push_readable(&mut q, p, "ti.visibility_entity_id")?;
        q.push(" OR ti.kind = ").push_bind(EMAIL_SENT).push(")");
        if !revenue {
            // Items of the revenue class are for holders of `dc:revenue` only (D8). The class of
            // a mail item is ordinary CRM contact data, not revenue.
            q.push(" AND (ti.data_class IS NULL OR ti.kind = ")
                .push_bind(EMAIL_SENT)
                .push(")");
        }
        if let Some((at, id)) = after {
            q.push(" AND (ti.occurred_at, ti.id) < (")
                .push_bind(at)
                .push(", ")
                .push_bind(id)
                .push(")");
        }
        q.push(" ORDER BY ti.occurred_at DESC, ti.id DESC LIMIT ")
            .push_bind(size + 1);
        let rows = q.build().fetch_all(&mut **tx).await?;
        let more = i64::try_from(rows.len()).map_err(unavailable)? > size;
        let mut items = Vec::new();
        let mut last = None;
        for row in rows
            .iter()
            .take(usize::try_from(size).map_err(unavailable)?)
        {
            let id: Uuid = row.try_get("id")?;
            let occurred_at: Timestamp = row.try_get("occurred_at")?;
            last = Some((occurred_at, id));
            let number = |col: &str, prefix: &str| -> Result<Option<String>, Failure> {
                Ok(row
                    .try_get::<Option<i64>, _>(col)?
                    .map(|n| format!("{prefix}-{n}")))
            };
            let kind: String = row.try_get("kind")?;
            let mut payload: Value = row.try_get("payload")?;
            if kind == EMAIL_SENT && !row.try_get::<bool, _>("source_readable")? {
                payload = redacted(&payload);
            }
            items.push(TimelineItem {
                id,
                text: signals::render_text(&kind, &payload),
                evidence: signals::evidence_of(&payload),
                kind,
                occurred_at,
                source_module: row.try_get("source_module")?,
                subject_ref: row.try_get("subject_ref")?,
                company: number("company_number", "C")?.ok_or_else(|| unavailable("company"))?,
                deal: number("deal_number", "D")?,
                person: number("person_number", "P")?,
                payload,
            });
        }
        let mut hidden = QueryBuilder::new(
            "SELECT count(*) FROM crm.timeline_item ti JOIN crm.company c ON c.id = ti.company_id",
        );
        scope(&mut hidden)?;
        hidden
            .push(" AND ti.kind <> ")
            .push_bind(EMAIL_SENT)
            .push(" AND (NOT ");
        push_readable(&mut hidden, p, "ti.visibility_entity_id")?;
        if !revenue {
            hidden.push(" OR ti.data_class IS NOT NULL");
        }
        hidden.push(")");
        let hidden_count: i64 = hidden.build_query_scalar().fetch_one(&mut **tx).await?;
        Ok(TimelinePage {
            items,
            hidden_count: u64::try_from(hidden_count).map_err(unavailable)?,
            next_cursor: if more {
                last.map(|(at, id)| cursor_of(at, id))
            } else {
                None
            },
        })
    }
}
