//! `topics_tag` (plan D9, ADR-0043 Pass B): themes from the curated taxonomy and free topics for
//! the meeting. A failed topic pass never fails the meeting; the meeting simply has no topics.

use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_ai_api::{AiError, CallInput, Retry, call_json};
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobError, Next, StepError};

use super::facts::participant_rows;
use super::{Cx, Gate, RunKey, Tally, fail, gate, guard, insert_run, stop_private};
use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::insights::output::{
    INSIGHTS_PROMPT_VERSION, InsightsOutput, TOPICS_PROMPT_VERSION, TOPICS_ROUTE, TopicsOutput,
};
use crate::insights::prompt::{defuse, slugify};
use crate::meeting::MeetingRow;
use crate::workflow::{MAX_ATTEMPTS, ProcessData};

const MAX_THEMES: usize = 6;
const MAX_TOPICS: usize = 3;
const MAX_NAME: usize = 60;

struct Theme {
    id: Uuid,
    name: String,
    description: String,
}

async fn taxonomy(tx: &mut Tx) -> Result<Vec<Theme>, Failure> {
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, name, description FROM meetings.topic \
         WHERE kind = 'theme' AND archived_at IS NULL ORDER BY position, name",
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, description)| Theme {
            id,
            name,
            description,
        })
        .collect())
}

/// The meeting as Pass B reads it: title, kind, people, chapters, decisions and salient terms.
async fn meeting_text(
    tx: &mut Tx,
    row: &MeetingRow,
    data: &ProcessData,
) -> Result<String, Failure> {
    let people = participant_rows(tx, row.id).await?;
    let names: Vec<String> = people
        .iter()
        .map(|p| {
            format!(
                "{} ({})",
                defuse(if p.display_name.is_empty() {
                    p.email.as_deref().unwrap_or("?")
                } else {
                    &p.display_name
                }),
                if p.internal { "internal" } else { "external" }
            )
        })
        .collect();
    let chapters: Vec<String> =
        sqlx::query_scalar("SELECT title FROM meetings.chapter WHERE meeting_id = $1 ORDER BY seq")
            .bind(row.id)
            .fetch_all(&mut **tx)
            .await?;
    let decisions: Vec<String> = sqlx::query_scalar(
        "SELECT text FROM meetings.decision WHERE meeting_id = $1 AND state = 'active' \
         ORDER BY created_at, id",
    )
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await?;
    let output: Option<Value> = sqlx::query_scalar(
        "SELECT output FROM meetings.insight_run WHERE meeting_id = $1 AND transcript_id = $2 \
         AND generation = $3 AND pass = 'insights' AND prompt_version = $4 \
         AND status = 'succeeded' ORDER BY started_at DESC LIMIT 1",
    )
    .bind(row.id)
    .bind(data.transcript_id)
    .bind(data.generation)
    .bind(INSIGHTS_PROMPT_VERSION)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    let terms = output
        .and_then(|v| serde_json::from_value::<InsightsOutput>(v).ok())
        .map(|o| o.salient_terms)
        .unwrap_or_default();
    let list = |items: &[String]| {
        if items.is_empty() {
            "(none)".to_owned()
        } else {
            items
                .iter()
                .map(|i| format!("- {}", defuse(i)))
                .collect::<Vec<_>>()
                .join("\n")
        }
    };
    Ok(format!(
        "Meeting: {} \"{}\"\nKind: {}\nParticipants: {}\n\nChapters:\n{}\n\nDecisions:\n{}\n\nSalient terms: {}",
        row.key(),
        defuse(&row.title),
        row.kind,
        names.join(", "),
        list(&chapters),
        list(&decisions),
        if terms.is_empty() {
            "(none)".to_owned()
        } else {
            terms
                .iter()
                .map(|t| defuse(t))
                .collect::<Vec<_>>()
                .join(", ")
        }
    ))
}

fn taxonomy_text(themes: &[Theme]) -> String {
    if themes.is_empty() {
        return "(no themes defined)".to_owned();
    }
    themes
        .iter()
        .map(|t| {
            format!(
                "{} | {} | {}",
                t.id,
                defuse(&t.name),
                defuse(&t.description)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) async fn run(deps: &MeetingsDeps, cx: &mut Cx) -> Result<Next, StepError> {
    let data = cx.data().clone();
    let ctx = cx.ctx().clone();
    let row = match gate(deps, &ctx, &data).await? {
        Gate::Stale => return Ok(Next::Complete),
        Gate::Private => return stop_private(cx).await,
        Gate::Go(row) => *row,
    };
    let (text, themes, done) = {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &ctx).await.map_err(fail)?;
        let done: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM meetings.insight_run WHERE meeting_id = $1 AND \
             transcript_id = $2 AND generation = $3 AND pass = 'topics' AND prompt_version = $4 \
             AND status = 'succeeded')",
        )
        .bind(row.id)
        .bind(data.transcript_id)
        .bind(data.generation)
        .bind(TOPICS_PROMPT_VERSION)
        .fetch_one(&mut *tx)
        .await
        .map_err(fail)?;
        let text = meeting_text(&mut tx, &row, &data).await.map_err(fail)?;
        let themes = taxonomy(&mut tx).await.map_err(fail)?;
        tx.rollback().await.map_err(fail)?;
        (text, themes, done)
    };
    if done {
        return Ok(Next::Goto("links_sync"));
    }
    let mut tally = Tally::default();
    let mut result = None;
    for _ in 0..2 {
        let mut variables = Map::new();
        variables.insert("meeting".into(), Value::String(text.clone()));
        variables.insert("taxonomy".into(), Value::String(taxonomy_text(&themes)));
        let input = CallInput {
            variables,
            classes: Vec::new(),
            input_refs: vec![row.key(), format!("transcript:{}", data.transcript_id)],
            subject_ref: Some(row.key()),
            run_ref: Some(format!("workflow:{}", cx.run_id())),
            thread_ref: None,
        };
        match call_json::<TopicsOutput>(&*deps.ai, &ctx, &TOPICS_ROUTE, input).await {
            Ok(r) => {
                tally.add(&r);
                result = Some(r.value);
                break;
            }
            Err(AiError::SchemaInvalid { .. }) => {}
            Err(e) => match e.retry() {
                Retry::After(wait) => return Err(JobError::snooze(wait)),
                Retry::Backoff if cx.attempt() < MAX_ATTEMPTS => {
                    return Err(JobError::retryable("the model is unavailable"));
                }
                _ => return give_up(cx, &row, &data, &tally, e.code()).await,
            },
        }
    }
    let Some(out) = result else {
        return give_up(cx, &row, &data, &tally, "schema_invalid").await;
    };
    if let Some(next) = guard(cx, &ctx, &data).await? {
        return Ok(next);
    }
    let tx = cx.tx().await?;
    apply(tx, &ctx, &row, &data, &tally, &out, &themes)
        .await
        .map_err(fail)?;
    Ok(Next::Goto("links_sync"))
}

async fn give_up(
    cx: &mut Cx,
    row: &MeetingRow,
    data: &ProcessData,
    tally: &Tally,
    code: &str,
) -> Result<Next, StepError> {
    let ctx = cx.ctx().clone();
    if let Some(next) = guard(cx, &ctx, data).await? {
        return Ok(next);
    }
    let tx = cx.tx().await?;
    insert_run(
        tx,
        &ctx,
        &RunKey::topics(row.id, data),
        tally,
        "failed",
        Some(code),
        None,
        json!({}),
    )
    .await
    .map_err(fail)?;
    Ok(Next::Goto("links_sync"))
}

async fn apply(
    tx: &mut Tx,
    ctx: &Ctx,
    row: &MeetingRow,
    data: &ProcessData,
    tally: &Tally,
    out: &TopicsOutput,
    themes: &[Theme],
) -> Result<(), Failure> {
    let run = insert_run(
        tx,
        ctx,
        &RunKey::topics(row.id, data),
        tally,
        "succeeded",
        None,
        None,
        json!({
            "themes": out.themes.len(),
            "topics": out.topics.len(),
        }),
    )
    .await?;
    sqlx::query("DELETE FROM meetings.meeting_topic WHERE meeting_id = $1")
        .bind(row.id)
        .execute(&mut **tx)
        .await?;
    let mut chosen: Vec<(Uuid, f64)> = Vec::new();
    for t in &out.themes {
        let Ok(id) = t.id.trim().parse::<Uuid>() else {
            continue;
        };
        if themes.iter().any(|known| known.id == id) && !chosen.iter().any(|(c, _)| *c == id) {
            chosen.push((id, t.confidence));
        }
    }
    chosen.sort_by(|a, b| b.1.total_cmp(&a.1));
    chosen.truncate(MAX_THEMES);
    let mut topic_ids: Vec<Uuid> = chosen.into_iter().map(|(id, _)| id).collect();
    for t in out.topics.iter().take(MAX_TOPICS) {
        let name: String = t.name.split_whitespace().collect::<Vec<_>>().join(" ");
        let name: String = name.chars().take(MAX_NAME).collect();
        let slug = slugify(&name);
        if slug.is_empty() {
            continue;
        }
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO meetings.topic (id, kind, slug, name, description, created_at) \
             VALUES ($1, 'free', $2, $3, $4, $5) \
             ON CONFLICT (kind, slug) DO UPDATE SET slug = EXCLUDED.slug RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(&slug)
        .bind(&name)
        .bind(t.description.as_deref().unwrap_or("").trim())
        .bind(ctx.now())
        .fetch_one(&mut **tx)
        .await?;
        if !topic_ids.contains(&id) {
            topic_ids.push(id);
        }
    }
    for id in topic_ids {
        sqlx::query(
            "INSERT INTO meetings.meeting_topic (meeting_id, topic_id, run_id) VALUES ($1, $2, $3)",
        )
        .bind(row.id)
        .bind(id)
        .bind(run)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
