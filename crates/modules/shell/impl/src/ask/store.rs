//! The Ask rows (`shell.ask`, `shell.ask_turn`) and every statement over them. The turn task's
//! writes are fenced by `generation` (`WHERE id = $1 AND generation = $2`): a write of a task
//! admitted with an older generation (an erasure, a shutdown, a newer turn) matches no row and
//! the task stores nothing more.

use serde_json::Value;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, Tx};

use super::AskError;

/// The unique index that keeps one running ask per person.
pub(crate) const ONE_RUNNING: &str = "ask_one_running_idx";

/// The state of an ask or a turn.
pub(crate) const RUNNING: &str = "running";
pub(crate) const ANSWERED: &str = "answered";
pub(crate) const FAILED: &str = "failed";
pub(crate) const CANCELED: &str = "canceled";

/// The error codes a turn stops with (ADR-0129, "How a run ends").
pub(crate) const ASK_LIMIT: &str = "ask_limit";
pub(crate) const ASK_FAILED: &str = "ask_failed";
pub(crate) const ACCESS_CHANGED: &str = "ask_access_changed";
pub(crate) const INTERRUPTED: &str = "interrupted";

/// An `ask` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct AskRow {
    pub id: Uuid,
    pub project_id: Uuid,
    pub state: String,
    pub transcript: Option<Value>,
    pub classes_seen: Vec<String>,
    pub sources: Vec<String>,
    pub closed: bool,
    pub generation: i64,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

/// An `ask_turn` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct TurnRow {
    pub seq: i64,
    pub question: String,
    pub context_refs: Vec<String>,
    pub state: String,
    pub steps: Value,
    pub answer_md: Option<String>,
    pub error_code: Option<String>,
    pub provenance: Option<Value>,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

macro_rules! ask_columns {
    () => {
        "id, project_id, state, transcript, classes_seen, sources, closed, generation, \
         created_at, expires_at"
    };
}
macro_rules! turn_columns {
    () => {
        "seq, question, context_refs, state, steps, answer_md, error_code, provenance, \
         started_at, finished_at"
    };
}

/// Whether `error` is the one-running index's unique violation.
pub(crate) fn is_one_running(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(db) if db.constraint() == Some(ONE_RUNNING))
}

/// Marks the person's turns still `running` that started before `stale_before` as
/// `failed`/`interrupted` (their process died), bumps their asks' generation and returns the
/// grants to revoke.
pub(crate) async fn fix_stale(
    tx: &mut Tx,
    user: Uuid,
    stale_before: Timestamp,
    now: Timestamp,
) -> Result<Vec<Uuid>, AskError> {
    let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "WITH stale AS (\
             UPDATE shell.ask_turn t SET state = 'failed', error_code = 'interrupted', \
                 finished_at = $3 \
             FROM shell.ask a \
             WHERE a.id = t.ask_id AND a.user_id = $1 AND a.state = 'running' \
                 AND t.state = 'running' AND t.started_at < $2 \
             RETURNING t.ask_id, t.grant_id) \
         UPDATE shell.ask a SET state = 'failed', generation = a.generation + 1, updated_at = $3 \
         FROM stale WHERE a.id = stale.ask_id \
         RETURNING a.id, stale.grant_id",
    )
    .bind(user)
    .bind(stale_before)
    .bind(now)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().filter_map(|(_, g)| g).collect())
}

/// The person's turns started after `since`, and the oldest of them.
pub(crate) async fn recent_turns(
    tx: &mut Tx,
    user: Uuid,
    since: Timestamp,
) -> Result<(i64, Option<Timestamp>), AskError> {
    Ok(sqlx::query_as(
        "SELECT count(*), min(t.started_at) FROM shell.ask_turn t \
         JOIN shell.ask a ON a.id = t.ask_id \
         WHERE a.user_id = $1 AND t.started_at > $2",
    )
    .bind(user)
    .bind(since)
    .fetch_one(&mut **tx)
    .await?)
}

/// A new ask and its first turn, both `running`.
pub(crate) struct NewRows<'a> {
    pub id: Uuid,
    pub user: Uuid,
    pub project: Uuid,
    pub instance: &'a str,
    pub now: Timestamp,
    pub expires_at: Timestamp,
    pub question: &'a str,
    pub context: &'a [String],
}

/// Inserts a new ask with its first turn (generation 1). The one-running index refuses a second
/// running ask of the person.
pub(crate) async fn insert_ask(tx: &mut Tx, new: &NewRows<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO shell.ask (id, user_id, project_id, state, sources, instance_id, created_at, \
             expires_at, updated_at) \
         VALUES ($1, $2, $3, 'running', $4, $5, $6, $7, $6)",
    )
    .bind(new.id)
    .bind(new.user)
    .bind(new.project)
    .bind(new.context)
    .bind(new.instance)
    .bind(new.now)
    .bind(new.expires_at)
    .execute(&mut **tx)
    .await?;
    insert_turn(tx, new.id, 1, new.question, new.context, new.now).await
}

/// Inserts a `running` turn.
pub(crate) async fn insert_turn(
    tx: &mut Tx,
    ask: Uuid,
    seq: i64,
    question: &str,
    context: &[String],
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO shell.ask_turn (ask_id, seq, question, context_refs, state, started_at) \
         VALUES ($1, $2, $3, $4, 'running', $5)",
    )
    .bind(ask)
    .bind(seq)
    .bind(question)
    .bind(context)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The person's ask, locked for an admission.
pub(crate) async fn lock_ask(
    tx: &mut Tx,
    id: Uuid,
    user: Uuid,
) -> Result<Option<AskRow>, AskError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        ask_columns!(),
        " FROM shell.ask WHERE id = $1 AND user_id = $2 FOR UPDATE"
    ))
    .bind(id)
    .bind(user)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The person's ask, unlocked.
pub(crate) async fn find_ask(
    tx: &mut Tx,
    id: Uuid,
    user: Uuid,
) -> Result<Option<AskRow>, AskError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        ask_columns!(),
        " FROM shell.ask WHERE id = $1 AND user_id = $2"
    ))
    .bind(id)
    .bind(user)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The turns of an ask, in order.
pub(crate) async fn turns(tx: &mut Tx, ask: Uuid) -> Result<Vec<TurnRow>, AskError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        turn_columns!(),
        " FROM shell.ask_turn WHERE ask_id = $1 ORDER BY seq"
    ))
    .bind(ask)
    .fetch_all(&mut **tx)
    .await?)
}

/// Admits a follow-up on a locked ask: `running`, a new generation, no cancel. Returns the new
/// generation. The one-running index refuses it while another ask of the person runs.
pub(crate) async fn admit_follow_up(
    tx: &mut Tx,
    ask: Uuid,
    instance: &str,
    now: Timestamp,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE shell.ask SET state = 'running', generation = generation + 1, \
             cancel_requested = false, instance_id = $2, updated_at = $3 \
         WHERE id = $1 RETURNING generation",
    )
    .bind(ask)
    .bind(instance)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
}

/// What a follow-up's admission changed on its ask, to put back when the grant is refused.
pub(crate) struct Previous<'a> {
    pub state: &'a str,
    pub sources: &'a [String],
}

/// Undoes an admission whose grant was refused, if nothing moved the ask since: deletes the turn
/// and the ask (a first question), or puts back the ask's state and sources (a follow-up: its
/// context refs joined the sources at admission).
pub(crate) async fn compensate(
    db: &Db,
    cx: &wrapt_core::Ctx,
    ask: Uuid,
    seq: i64,
    generation: i64,
    previous: Option<Previous<'_>>,
) -> Result<(), AskError> {
    let mut tx = Tx::begin(db, crate::SCHEMA, cx).await?;
    let current: Option<i64> =
        sqlx::query_scalar("SELECT generation FROM shell.ask WHERE id = $1 FOR UPDATE")
            .bind(ask)
            .fetch_optional(&mut *tx)
            .await?;
    if current == Some(generation) {
        sqlx::query("DELETE FROM shell.ask_turn WHERE ask_id = $1 AND seq = $2")
            .bind(ask)
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        match previous {
            None => {
                sqlx::query("DELETE FROM shell.ask WHERE id = $1")
                    .bind(ask)
                    .execute(&mut *tx)
                    .await?;
            }
            Some(previous) => {
                sqlx::query("UPDATE shell.ask SET state = $2, sources = $3 WHERE id = $1")
                    .bind(ask)
                    .bind(previous.state)
                    .bind(previous.sources)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Records the turn's grant, fenced. `false` when the ask moved on (nothing recorded).
pub(crate) async fn set_grant(
    db: &Db,
    cx: &wrapt_core::Ctx,
    ask: Uuid,
    seq: i64,
    generation: i64,
    grant: Uuid,
) -> Result<bool, AskError> {
    let mut tx = Tx::begin(db, crate::SCHEMA, cx).await?;
    let done = sqlx::query(
        "UPDATE shell.ask_turn t SET grant_id = $4 FROM shell.ask a \
         WHERE a.id = t.ask_id AND t.ask_id = $1 AND t.seq = $2 AND a.generation = $3",
    )
    .bind(ask)
    .bind(seq)
    .bind(generation)
    .bind(grant)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(done == 1)
}

/// The ask's current generation and whether a cancel was asked; `None` once it is gone.
pub(crate) async fn signal(
    db: &Db,
    cx: &wrapt_core::Ctx,
    ask: Uuid,
) -> Result<Option<(i64, bool)>, AskError> {
    let mut tx = Tx::begin(db, crate::SCHEMA, cx).await?;
    let row = sqlx::query_as("SELECT generation, cancel_requested FROM shell.ask WHERE id = $1")
        .bind(ask)
        .fetch_optional(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(row)
}

/// Appends a step to the turn, fenced. Returns the step's index, `None` when fenced out.
pub(crate) async fn push_step(
    db: &Db,
    cx: &wrapt_core::Ctx,
    ask: Uuid,
    seq: i64,
    generation: i64,
    step: &Value,
) -> Result<Option<i32>, AskError> {
    let mut tx = Tx::begin(db, crate::SCHEMA, cx).await?;
    let index: Option<i32> = sqlx::query_scalar(
        "UPDATE shell.ask_turn t SET steps = t.steps || jsonb_build_array($4::jsonb) \
         FROM shell.ask a \
         WHERE a.id = t.ask_id AND t.ask_id = $1 AND t.seq = $2 AND a.generation = $3 \
         RETURNING jsonb_array_length(t.steps) - 1",
    )
    .bind(ask)
    .bind(seq)
    .bind(generation)
    .bind(step)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(index)
}

/// Ends step `index` of the turn with `state` at `at`, fenced. `false` when fenced out.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn finish_step(
    db: &Db,
    cx: &wrapt_core::Ctx,
    ask: Uuid,
    seq: i64,
    generation: i64,
    index: i32,
    state: &str,
    at: Timestamp,
) -> Result<bool, AskError> {
    let mut tx = Tx::begin(db, crate::SCHEMA, cx).await?;
    let done = sqlx::query(
        "UPDATE shell.ask_turn t SET steps = jsonb_set(jsonb_set(t.steps, \
             ARRAY[$4::text, 'state'], to_jsonb($5::text)), \
             ARRAY[$4::text, 'finished_at'], to_jsonb($6::text)) \
         FROM shell.ask a \
         WHERE a.id = t.ask_id AND t.ask_id = $1 AND t.seq = $2 AND a.generation = $3",
    )
    .bind(ask)
    .bind(seq)
    .bind(generation)
    .bind(index.to_string())
    .bind(state)
    .bind(at.to_string())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(done == 1)
}

/// The end of a turn, written in one fenced transaction.
pub(crate) struct Finish<'a> {
    pub ask: Uuid,
    pub seq: i64,
    pub generation: i64,
    pub state: &'a str,
    pub answer: Option<&'a str>,
    pub error_code: Option<&'a str>,
    pub provenance: Option<&'a Value>,
    pub at: Timestamp,
    /// The new transcript, classes seen, sources and citations; `None` keeps the stored ones.
    pub record: Option<Record<'a>>,
}

/// What a turn adds to its ask.
pub(crate) struct Record<'a> {
    pub transcript: &'a Value,
    pub classes_seen: &'a [String],
    pub sources: &'a [String],
    pub citations: &'a [String],
}

/// Writes the end of a turn, fenced by `generation`. `false` when fenced out (nothing written).
pub(crate) async fn finish(
    db: &Db,
    cx: &wrapt_core::Ctx,
    f: &Finish<'_>,
) -> Result<bool, AskError> {
    let mut tx = Tx::begin(db, crate::SCHEMA, cx).await?;
    let moved = match &f.record {
        Some(r) => sqlx::query(
            "UPDATE shell.ask SET state = $3, transcript = $4, classes_seen = $5, sources = $6, \
                 citations = ARRAY(SELECT DISTINCT c FROM unnest(citations || $7::text[]) AS c), \
                 updated_at = $8 \
             WHERE id = $1 AND generation = $2",
        )
        .bind(f.ask)
        .bind(f.generation)
        .bind(f.state)
        .bind(r.transcript)
        .bind(r.classes_seen)
        .bind(r.sources)
        .bind(r.citations)
        .bind(f.at)
        .execute(&mut *tx)
        .await?
        .rows_affected(),
        None => sqlx::query(
            "UPDATE shell.ask SET state = $3, updated_at = $4 WHERE id = $1 AND generation = $2",
        )
        .bind(f.ask)
        .bind(f.generation)
        .bind(f.state)
        .bind(f.at)
        .execute(&mut *tx)
        .await?
        .rows_affected(),
    };
    if moved != 1 {
        tx.rollback().await?;
        return Ok(false);
    }
    sqlx::query(
        "UPDATE shell.ask_turn SET state = $3, answer_md = $4, error_code = $5, provenance = $6, \
             finished_at = $7, \
             steps = (SELECT coalesce(jsonb_agg(CASE WHEN s->>'state' = 'running' \
                 THEN s || jsonb_build_object('state', 'failed', 'finished_at', $8::text) \
                 ELSE s END ORDER BY n), '[]'::jsonb) \
                 FROM jsonb_array_elements(steps) WITH ORDINALITY AS e(s, n)) \
         WHERE ask_id = $1 AND seq = $2",
    )
    .bind(f.ask)
    .bind(f.seq)
    .bind(f.state)
    .bind(f.answer)
    .bind(f.error_code)
    .bind(f.provenance)
    .bind(f.at)
    .bind(f.at.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Asks for a cancel of the person's running ask. `None` when the ask is not theirs, else whether
/// it was running.
pub(crate) async fn request_cancel(
    tx: &mut Tx,
    ask: Uuid,
    user: Uuid,
    now: Timestamp,
) -> Result<Option<bool>, AskError> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT state FROM shell.ask WHERE id = $1 AND user_id = $2 FOR UPDATE")
            .bind(ask)
            .bind(user)
            .fetch_optional(&mut **tx)
            .await?;
    let Some((state,)) = row else {
        return Ok(None);
    };
    if state != RUNNING {
        return Ok(Some(false));
    }
    sqlx::query("UPDATE shell.ask SET cancel_requested = true, updated_at = $2 WHERE id = $1")
        .bind(ask)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    Ok(Some(true))
}

/// One row of the recent-questions list.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct SummaryRow {
    pub id: Uuid,
    pub project_id: Uuid,
    pub state: String,
    pub created_at: Timestamp,
    pub question: String,
    pub running_since: Option<Timestamp>,
}

/// The person's asks that have not expired, newest first, with the first question.
pub(crate) async fn summaries(
    tx: &mut Tx,
    user: Uuid,
    now: Timestamp,
    limit: i64,
) -> Result<Vec<SummaryRow>, AskError> {
    Ok(sqlx::query_as(
        "SELECT a.id, a.project_id, a.state, a.created_at, first.question, \
             (SELECT max(t.started_at) FROM shell.ask_turn t \
                 WHERE t.ask_id = a.id AND t.state = 'running') AS running_since \
         FROM shell.ask a \
         JOIN shell.ask_turn first ON first.ask_id = a.id AND first.seq = 1 \
         WHERE a.user_id = $1 AND a.expires_at > $2 \
         ORDER BY a.created_at DESC, a.id DESC LIMIT $3",
    )
    .bind(user)
    .bind(now)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?)
}
