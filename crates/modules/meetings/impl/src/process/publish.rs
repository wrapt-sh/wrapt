//! `search_publish` (plan D9, D14, D16): the insights are in; the meeting is `done` and
//! `meetings.meeting.summarized` tells search and the activity feed. Search itself is a provider
//! on that event (G5).

use serde_json::Value;
use wrapt_jobs::{Next, StepError};
use wrapt_meetings_api::events::{MEETING_SUMMARIZED, MeetingSummarizedV1};

use super::{Cx, Gate, fail, gate, guard, set_state, stop_private};
use crate::deps::MeetingsDeps;
use crate::events::emit;
use crate::insights::output::INSIGHTS_PROMPT_VERSION;
use crate::meeting;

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
    let id = data.meeting_id;
    let count = |sql: &'static str| sqlx::query_scalar::<_, i64>(sql).bind(id);
    let chapters = count("SELECT count(*) FROM meetings.chapter WHERE meeting_id = $1")
        .fetch_one(&mut **tx)
        .await
        .map_err(fail)?;
    let decisions =
        count("SELECT count(*) FROM meetings.decision WHERE meeting_id = $1 AND state = 'active'")
            .fetch_one(&mut **tx)
            .await
            .map_err(fail)?;
    let actions = count(
        "SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1 \
         AND state IN ('suggested', 'accepted', 'external')",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(fail)?;
    let linked = count(
        "SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1 \
         AND state IN ('suggested', 'accepted') AND task_id IS NOT NULL",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(fail)?;
    let mentions =
        count("SELECT count(*) FROM meetings.mention WHERE meeting_id = $1 AND current AND linked")
            .fetch_one(&mut **tx)
            .await
            .map_err(fail)?;
    let topics = count("SELECT count(*) FROM meetings.meeting_topic WHERE meeting_id = $1")
        .fetch_one(&mut **tx)
        .await
        .map_err(fail)?;
    let stats: Option<Value> = sqlx::query_scalar(
        "SELECT stats FROM meetings.insight_run WHERE meeting_id = $1 AND transcript_id = $2 \
         AND generation = $3 AND pass = 'insights' AND prompt_version = $4 \
         AND status = 'succeeded' ORDER BY started_at DESC LIMIT 1",
    )
    .bind(id)
    .bind(data.transcript_id)
    .bind(data.generation)
    .bind(INSIGHTS_PROMPT_VERSION)
    .fetch_optional(&mut **tx)
    .await
    .map_err(fail)?;
    let language = stats
        .as_ref()
        .and_then(|s| s.get("language"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let dropped = stats
        .as_ref()
        .and_then(|s| s.get("dropped_refs"))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    if let Some(code) = crate::read::language_code(&language) {
        sqlx::query("UPDATE meetings.meeting SET languages = ARRAY[$2]::text[] WHERE id = $1")
            .bind(id)
            .bind(code)
            .execute(&mut **tx)
            .await
            .map_err(fail)?;
    }
    set_state(tx, &ctx, id, "done").await?;
    let facts = meeting::facts(tx, id).await.map_err(fail)?;
    let n = |v: i64| u32::try_from(v).unwrap_or(u32::MAX);
    emit(
        deps,
        tx,
        &facts,
        MEETING_SUMMARIZED,
        &MeetingSummarizedV1 {
            meeting_id: id,
            meeting: facts.key(),
            transcript_id: data.transcript_id,
            generation: data.generation,
            language,
            chapters: n(chapters),
            decisions: n(decisions),
            action_items: n(actions),
            linked_tasks: n(linked),
            mentions: n(mentions),
            topics: n(topics),
            dropped_refs: dropped,
            kind: facts.kind,
            category: facts.category.into(),
            visibility: facts.privacy,
            title: facts.event_title(),
        },
    )
    .await
    .map_err(fail)?;
    Ok(Next::Complete)
}
