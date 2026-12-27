//! `insights_persist` (plan D9, D13): stores the validated output as chapters, decisions, action
//! items and mentions. On a reprocess it matches the new candidates to what the meeting already
//! holds and applies ADR-0043 rules 2 to 6, so a human's work survives and nothing is duplicated.

use serde_json::Value;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{Next, StepError};
use wrapt_meetings_api::events::{
    ACTION_ITEM_EXTRACTED, ACTION_ITEM_SUPERSEDED, ActionItemExtractedV1, ActionItemSupersededV1,
    DECISION_RECORDED, DecisionRecordedV1,
};

use super::facts::{self, PRow};
use super::spans::{from_json, spans_of, to_json};
use super::{Cx, Gate, fail, gate, guard, stop_private};
use crate::deps::MeetingsDeps;
use crate::events::{Facts, emit};
use crate::failure::Failure;
use crate::insights::output::{ActionOut, INSIGHTS_PROMPT_VERSION, InsightsOutput, OwnerSideOut};
use crate::insights::prompt::parse_segment_id;
use crate::insights::validate::collect_refs;
use crate::matching::{Item, OwnerSide, Span, match_items};
use crate::meeting::{self, MeetingRow};

/// A decision or action item a run holds against the meeting.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub text: String,
    pub spans: Vec<Span>,
    pub side: OwnerSide,
    pub owner: Option<Uuid>,
    pub basis: Option<&'static str>,
    pub confidence: Option<f64>,
    pub due_date: Option<String>,
    pub due_phrase: Option<String>,
    pub kind_hint: Option<String>,
}

fn side_of(s: OwnerSideOut) -> OwnerSide {
    match s {
        OwnerSideOut::Internal => OwnerSide::Internal,
        OwnerSideOut::External => OwnerSide::External,
        OwnerSideOut::Unknown => OwnerSide::Unknown,
    }
}

const fn side_str(s: OwnerSide) -> &'static str {
    match s {
        OwnerSide::Internal => "internal",
        OwnerSide::External => "external",
        OwnerSide::Unknown => "unknown",
    }
}

fn parse_side(s: &str) -> OwnerSide {
    match s {
        "internal" => OwnerSide::Internal,
        "external" => OwnerSide::External,
        _ => OwnerSide::Unknown,
    }
}

/// An action item as the model wrote it, owner mapped to the meeting's people (plan D13,
/// "Owner and due mapping"): a participant is a user by the account the import matched; an
/// external participant makes the item external; an ambiguous or unknown owner is none.
pub(crate) fn candidate_of(a: &ActionOut, people: &[PRow], spans: Vec<Span>) -> Candidate {
    let owner_row = a.owner.as_ref().and_then(|o| {
        let id = o.participant.trim().to_ascii_lowercase();
        let index = id
            .strip_prefix('p')?
            .parse::<usize>()
            .ok()?
            .checked_sub(1)?;
        people.get(index)
    });
    let mut side = side_of(a.owner_side);
    if owner_row.is_some_and(|p| !p.internal) {
        side = OwnerSide::External;
    }
    // An item for the other side has no internal owner (plan D13); the person who answers for it
    // is the external participant, who has no account to store.
    let owner = owner_row
        .filter(|p| p.internal && side != OwnerSide::External)
        .and_then(|p| p.user_id);
    Candidate {
        text: a.text.trim().to_owned(),
        spans,
        side,
        owner,
        basis: a.owner.as_ref().map(|o| o.basis.as_str()),
        confidence: a.owner.as_ref().and_then(|o| o.confidence),
        due_date: a
            .due
            .as_ref()
            .and_then(|d| d.date.as_deref())
            .map(|d| d.trim().to_owned()),
        due_phrase: a
            .due
            .as_ref()
            .and_then(|d| d.phrase.as_deref())
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty()),
        kind_hint: a
            .kind_hint
            .as_deref()
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty()),
    }
}

#[derive(sqlx::FromRow)]
struct ActionRow {
    id: Uuid,
    text: String,
    suggested_owner_user_id: Option<Uuid>,
    owner_basis: Option<String>,
    owner_confidence: Option<f64>,
    owner_side: String,
    due_date: Option<String>,
    due_phrase: Option<String>,
    kind_hint: Option<String>,
    evidence_spans: Value,
    state: String,
    task_id: Option<Uuid>,
    task_ref: Option<String>,
    edited_fields: Vec<String>,
}

impl ActionRow {
    fn item(&self) -> Item {
        Item {
            spans: from_json(&self.evidence_spans),
            text: self.text.clone(),
            side: parse_side(&self.owner_side),
        }
    }

    /// Accepted, dismissed or edited: a person's decision stands (rule 2).
    fn kept(&self) -> bool {
        matches!(self.state.as_str(), "accepted" | "dismissed") || !self.edited_fields.is_empty()
    }
}

#[derive(sqlx::FromRow)]
struct DecisionRow {
    id: Uuid,
    text: String,
    evidence_spans: Value,
    state: String,
    edited: bool,
}

impl DecisionRow {
    fn kept(&self) -> bool {
        self.state == "dismissed" || self.edited
    }
}

/// What a persist changed, for the tests and the logs.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Counts {
    pub inserted: u32,
    pub updated: u32,
    pub confirmed: u32,
    pub superseded: u32,
}

const ACTION_COLUMNS: &str = "id, text, suggested_owner_user_id, owner_basis, owner_confidence, owner_side, \
    due_date::text AS due_date, due_phrase, kind_hint, evidence_spans, state, task_id, task_ref, \
    edited_fields";

const CONFIRM: &str = "confirmed_run_ids = CASE WHEN $2 = ANY(confirmed_run_ids) \
    OR origin_run_id = $2 THEN confirmed_run_ids ELSE array_append(confirmed_run_ids, $2) END";

async fn apply_actions(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    now: Timestamp,
    row: &MeetingRow,
    facts: &Facts,
    run: Uuid,
    candidates: &[Candidate],
) -> Result<Counts, Failure> {
    let existing: Vec<ActionRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ACTION_COLUMNS} FROM meetings.action_item \
         WHERE meeting_id = $1 AND state <> 'superseded' ORDER BY created_at, id"
    )))
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await?;
    let old: Vec<Item> = existing.iter().map(ActionRow::item).collect();
    let new: Vec<Item> = candidates
        .iter()
        .map(|c| Item {
            spans: c.spans.clone(),
            text: c.text.clone(),
            side: c.side,
        })
        .collect();
    let matches = match_items(&old, &new);
    let mut counts = Counts::default();
    let mut matched_old = vec![false; existing.len()];
    let mut matched_new = vec![false; candidates.len()];
    for m in &matches {
        matched_old[m.existing] = true;
        matched_new[m.candidate] = true;
        let (e, c) = (&existing[m.existing], &candidates[m.candidate]);
        if e.kept() {
            // Rule 2: keep, record the run as a confirmation; the timing follows the new transcript.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE meetings.action_item SET evidence_spans = $3, {CONFIRM}, updated_at = $4 \
                 WHERE id = $1"
            )))
            .bind(e.id)
            .bind(run)
            .bind(to_json(&c.spans))
            .bind(now)
            .execute(&mut **tx)
            .await?;
            counts.confirmed += 1;
            continue;
        }
        // Rule 3: an untouched suggestion takes the new text, owner and due.
        let state = if c.side == OwnerSide::Internal {
            "suggested"
        } else {
            "external"
        };
        let changed = e.text != c.text
            || e.suggested_owner_user_id != c.owner
            || e.owner_basis.as_deref() != c.basis
            || e.owner_confidence != c.confidence
            || e.owner_side != side_str(c.side)
            || e.due_date != c.due_date
            || e.due_phrase != c.due_phrase
            || e.kind_hint != c.kind_hint
            || e.state != state;
        let pending: Option<&str> = match (&e.task_id, e.state.as_str(), state) {
            (Some(_), "suggested", "external") => Some("dismiss"),
            (Some(_), _, "suggested") if changed => Some("update"),
            _ => None,
        };
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE meetings.action_item SET text = $3, suggested_owner_user_id = $4, \
             owner_basis = $5, owner_side = $6, due_date = $7::date, due_phrase = $8, \
             kind_hint = $9, evidence_spans = $10, state = $11, \
             c1_pending = COALESCE($12, c1_pending), {CONFIRM}, updated_at = $13, \
             owner_confidence = $14 WHERE id = $1"
        )))
        .bind(e.id)
        .bind(run)
        .bind(&c.text)
        .bind(c.owner)
        .bind(c.basis)
        .bind(side_str(c.side))
        .bind(&c.due_date)
        .bind(&c.due_phrase)
        .bind(&c.kind_hint)
        .bind(to_json(&c.spans))
        .bind(state)
        .bind(pending)
        .bind(now)
        .bind(c.confidence)
        .execute(&mut **tx)
        .await?;
        if changed {
            counts.updated += 1;
        } else {
            counts.confirmed += 1;
        }
    }
    // Rule 4: an untouched suggestion nothing matches is superseded, and Tasks is told.
    for (i, e) in existing.iter().enumerate() {
        if matched_old[i] || e.kept() || !matches!(e.state.as_str(), "suggested" | "external") {
            continue;
        }
        let pending = e.task_id.map(|_| "dismiss");
        sqlx::query(
            "UPDATE meetings.action_item SET state = 'superseded', c1_pending = $2, \
             updated_at = $3 WHERE id = $1",
        )
        .bind(e.id)
        .bind(pending)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        counts.superseded += 1;
        emit(
            deps,
            tx,
            facts,
            ACTION_ITEM_SUPERSEDED,
            &ActionItemSupersededV1 {
                meeting_id: row.id,
                meeting: row.key(),
                action_item_id: e.id,
                task_ref: e.task_ref.clone(),
                visibility: facts.privacy,
            },
        )
        .await?;
    }
    // Rule 5: a candidate nothing matches is new.
    for (i, c) in candidates.iter().enumerate() {
        if matched_new[i] {
            continue;
        }
        let id = Uuid::now_v7();
        let state = if c.side == OwnerSide::Internal {
            "suggested"
        } else {
            "external"
        };
        sqlx::query(
            "INSERT INTO meetings.action_item (id, meeting_id, text, suggested_owner_user_id, \
             owner_basis, owner_side, due_date, due_phrase, kind_hint, evidence_spans, state, \
             origin_run_id, created_at, updated_at, owner_confidence) \
             VALUES ($1, $2, $3, $4, $5, $6, $7::date, $8, $9, $10, $11, $12, $13, $13, $14)",
        )
        .bind(id)
        .bind(row.id)
        .bind(&c.text)
        .bind(c.owner)
        .bind(c.basis)
        .bind(side_str(c.side))
        .bind(&c.due_date)
        .bind(&c.due_phrase)
        .bind(&c.kind_hint)
        .bind(to_json(&c.spans))
        .bind(state)
        .bind(run)
        .bind(now)
        .bind(c.confidence)
        .execute(&mut **tx)
        .await?;
        counts.inserted += 1;
        emit(
            deps,
            tx,
            facts,
            ACTION_ITEM_EXTRACTED,
            &ActionItemExtractedV1 {
                meeting_id: row.id,
                meeting: row.key(),
                action_item_id: id,
                state: state.to_owned(),
                owner_id: c.owner,
                due_date: c.due_date.clone(),
                text: facts.event_text(&c.text),
                kind: facts.kind,
                visibility: facts.privacy,
            },
        )
        .await?;
    }
    Ok(counts)
}

async fn apply_decisions(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    now: Timestamp,
    row: &MeetingRow,
    facts: &Facts,
    run: Uuid,
    candidates: &[(String, Vec<Span>)],
) -> Result<Counts, Failure> {
    let existing: Vec<DecisionRow> = sqlx::query_as(
        "SELECT id, text, evidence_spans, state, edited FROM meetings.decision \
         WHERE meeting_id = $1 AND state <> 'superseded' ORDER BY created_at, id",
    )
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await?;
    let old: Vec<Item> = existing
        .iter()
        .map(|d| Item {
            spans: from_json(&d.evidence_spans),
            text: d.text.clone(),
            side: OwnerSide::Unknown,
        })
        .collect();
    let new: Vec<Item> = candidates
        .iter()
        .map(|(text, spans)| Item {
            spans: spans.clone(),
            text: text.clone(),
            side: OwnerSide::Unknown,
        })
        .collect();
    let matches = match_items(&old, &new);
    let mut counts = Counts::default();
    let mut matched_old = vec![false; existing.len()];
    let mut matched_new = vec![false; candidates.len()];
    for m in &matches {
        matched_old[m.existing] = true;
        matched_new[m.candidate] = true;
        let (e, (text, spans)) = (&existing[m.existing], &candidates[m.candidate]);
        if e.kept() {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE meetings.decision SET evidence_spans = $3, {CONFIRM}, updated_at = $4 \
                 WHERE id = $1"
            )))
            .bind(e.id)
            .bind(run)
            .bind(to_json(spans))
            .bind(now)
            .execute(&mut **tx)
            .await?;
            counts.confirmed += 1;
        } else {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE meetings.decision SET text = $3, evidence_spans = $4, {CONFIRM}, \
                 updated_at = $5 WHERE id = $1"
            )))
            .bind(e.id)
            .bind(run)
            .bind(text)
            .bind(to_json(spans))
            .bind(now)
            .execute(&mut **tx)
            .await?;
            if &e.text == text {
                counts.confirmed += 1;
            } else {
                counts.updated += 1;
            }
        }
    }
    for (i, e) in existing.iter().enumerate() {
        if matched_old[i] || e.kept() || e.state != "active" {
            continue;
        }
        sqlx::query(
            "UPDATE meetings.decision SET state = 'superseded', updated_at = $2 WHERE id = $1",
        )
        .bind(e.id)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        counts.superseded += 1;
    }
    for (i, (text, spans)) in candidates.iter().enumerate() {
        if matched_new[i] {
            continue;
        }
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO meetings.decision (id, meeting_id, text, evidence_spans, state, \
             origin_run_id, created_at, updated_at) VALUES ($1, $2, $3, $4, 'active', $5, $6, $6)",
        )
        .bind(id)
        .bind(row.id)
        .bind(text)
        .bind(to_json(spans))
        .bind(run)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        counts.inserted += 1;
        emit(
            deps,
            tx,
            facts,
            DECISION_RECORDED,
            &DecisionRecordedV1 {
                meeting_id: row.id,
                meeting: row.key(),
                decision_id: id,
                text: facts.event_text(text),
                kind: facts.kind,
                visibility: facts.privacy,
            },
        )
        .await?;
    }
    Ok(counts)
}

pub(crate) async fn run(deps: &MeetingsDeps, cx: &mut Cx) -> Result<Next, StepError> {
    let data = cx.data().clone();
    let ctx = cx.ctx().clone();
    match gate(deps, &ctx, &data).await? {
        Gate::Stale => return Ok(Next::Complete),
        Gate::Private => return stop_private(cx).await,
        Gate::Go(_) => {}
    }
    if let Some(next) = guard(cx, &ctx, &data).await? {
        return Ok(next);
    }
    let tx = cx.tx().await?;
    persist(deps, tx, &ctx, &data).await.map_err(fail)
}

async fn persist(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    ctx: &Ctx,
    data: &crate::workflow::ProcessData,
) -> Result<Next, Failure> {
    let now = ctx.now();
    let row = meeting::load(tx, data.meeting_id, true).await?;
    let stored: Option<(Uuid, Option<Value>, Option<Timestamp>)> = sqlx::query_as(
        "SELECT id, output, applied_at FROM meetings.insight_run WHERE meeting_id = $1 AND \
         transcript_id = $2 AND generation = $3 AND pass = 'insights' AND prompt_version = $4 \
         AND status = 'succeeded' ORDER BY started_at DESC LIMIT 1",
    )
    .bind(row.id)
    .bind(data.transcript_id)
    .bind(data.generation)
    .bind(INSIGHTS_PROMPT_VERSION)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((run, Some(output), applied)) = stored else {
        tracing::warn!("meetings.process reached persist without insights");
        return Ok(Next::Complete);
    };
    if applied.is_some() {
        return Ok(Next::Goto("topics_tag"));
    }
    let out: InsightsOutput =
        serde_json::from_value(output).map_err(|_| Failure::Invalid("stored insights"))?;
    let times = facts::segment_times(tx, data.transcript_id).await?;
    let people = facts::participant_rows(tx, row.id).await?;
    let acl = meeting::acl_from_db(tx, &row).await?;
    let known = facts::resolve_refs(deps, tx, row.id, &acl, &collect_refs(&out)).await?;

    // Chapters follow the transcript they were written for; nobody edits them in M0.
    sqlx::query("DELETE FROM meetings.chapter WHERE meeting_id = $1")
        .bind(row.id)
        .execute(&mut **tx)
        .await?;
    for (seq, c) in (0_i64..).zip(&out.chapters) {
        let start = parse_segment_id(&c.start_segment)
            .and_then(|s| times.get(&s))
            .map_or(0, |(a, _)| *a);
        sqlx::query(
            "INSERT INTO meetings.chapter (id, meeting_id, transcript_id, seq, title, start_ms) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(row.id)
        .bind(data.transcript_id)
        .bind(seq)
        .bind(c.title.trim())
        .bind(start)
        .execute(&mut **tx)
        .await?;
    }

    // Mentions: the ones this run names are current, the rest stop being current (their links
    // are removed by links_sync).
    sqlx::query("UPDATE meetings.mention SET current = false WHERE meeting_id = $1")
        .bind(row.id)
        .execute(&mut **tx)
        .await?;
    for m in &out.mentions {
        let key = crate::insights::validate::normalise_ref(&m.reference);
        let Some(entity) = known.get(&key) else {
            continue;
        };
        let spans = spans_of(&m.evidence, &times);
        sqlx::query(
            "INSERT INTO meetings.mention (meeting_id, entity_id, ref, evidence_spans, current, run_id) \
             VALUES ($1, $2, $3, $4, true, $5) \
             ON CONFLICT (meeting_id, entity_id) DO UPDATE SET ref = EXCLUDED.ref, \
               evidence_spans = EXCLUDED.evidence_spans, current = true, run_id = EXCLUDED.run_id",
        )
        .bind(row.id)
        .bind(entity.id)
        .bind(&key)
        .bind(to_json(&spans))
        .bind(run)
        .execute(&mut **tx)
        .await?;
    }

    let facts = meeting::facts(tx, row.id).await?;
    let decisions: Vec<(String, Vec<Span>)> = out
        .decisions
        .iter()
        .map(|d| (d.text.trim().to_owned(), spans_of(&d.evidence, &times)))
        .collect();
    let d = apply_decisions(deps, tx, now, &row, &facts, run, &decisions).await?;
    let candidates: Vec<Candidate> = out
        .action_items
        .iter()
        .map(|a| candidate_of(a, &people, spans_of(&a.evidence, &times)))
        .collect();
    let a = apply_actions(deps, tx, now, &row, &facts, run, &candidates).await?;
    crate::series::followups::store(
        tx,
        row.id,
        INSIGHTS_PROMPT_VERSION,
        &out.carried_over,
        &times,
        now,
    )
    .await?;
    sqlx::query("UPDATE meetings.insight_run SET applied_at = $2 WHERE id = $1")
        .bind(run)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    tracing::info!(
        decisions_new = d.inserted,
        actions_new = a.inserted,
        actions_updated = a.updated,
        actions_confirmed = a.confirmed,
        actions_superseded = a.superseded,
        "meeting insights stored"
    );
    Ok(Next::Goto("topics_tag"))
}
