//! The SQL of runs: rows, admission counts, the run log and outputs. Statements here run in the
//! caller's transaction; the callers hold the loop's row lock where the plan (D4) says so.

use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_loops_api::{ErrorClass, RunMode, RunStatus, TriggerKind};

/// The most bytes a run-event payload may take as `jsonb` text (the table's CHECK).
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// The columns of [`RunRow`] (table alias `r`).
pub(crate) const RUN_COLS: &str = "r.id, r.loop_id, r.loop_version_id, r.number, r.trigger_kind, \
    r.trigger_key, r.mode, r.status, r.skip_reason, r.queued_at, r.started_at, r.finished_at, \
    r.deadline_at, r.summary, r.result, r.error_class, r.error_message, r.thread_ref, r.attempt, \
    r.workflow_run_id, r.grant_id, r.requested_by, r.content_acl, r.content_classes, \
    r.tool_calls, r.proposals, r.task_creates, r.writes, r.turns, r.usage, r.trigger_context, \
    (SELECT v.version FROM loops.loop_version v WHERE v.id = r.loop_version_id) AS version_no";

/// A row of `loops.run`.
#[derive(Debug, Clone)]
pub(crate) struct RunRow {
    pub(crate) id: Uuid,
    pub(crate) loop_id: Uuid,
    pub(crate) loop_version_id: Uuid,
    pub(crate) number: i64,
    pub(crate) trigger_kind: String,
    pub(crate) trigger_key: String,
    pub(crate) mode: String,
    pub(crate) status: String,
    pub(crate) skip_reason: Option<String>,
    pub(crate) queued_at: Timestamp,
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) finished_at: Option<Timestamp>,
    pub(crate) deadline_at: Option<Timestamp>,
    pub(crate) summary: Option<String>,
    pub(crate) result: Option<Value>,
    pub(crate) error_class: Option<String>,
    pub(crate) error_message: Option<String>,
    pub(crate) thread_ref: Option<String>,
    pub(crate) attempt: i32,
    pub(crate) workflow_run_id: Option<Uuid>,
    pub(crate) grant_id: Option<Uuid>,
    #[allow(dead_code)] // read by the outputs and the failure alert (G4b)
    pub(crate) requested_by: Option<Uuid>,
    pub(crate) content_acl: Vec<Uuid>,
    pub(crate) content_classes: Vec<String>,
    pub(crate) tool_calls: i32,
    pub(crate) proposals: i32,
    pub(crate) task_creates: i32,
    pub(crate) writes: i32,
    pub(crate) turns: i32,
    pub(crate) usage: Value,
    /// What started an event run: event id, type and subject, no content (CM5 A5).
    pub(crate) trigger_context: Option<Value>,
    pub(crate) version_no: i32,
}

pub(crate) fn run_row_of(row: &PgRow) -> Result<RunRow, sqlx::Error> {
    Ok(RunRow {
        id: row.try_get("id")?,
        loop_id: row.try_get("loop_id")?,
        loop_version_id: row.try_get("loop_version_id")?,
        number: row.try_get("number")?,
        trigger_kind: row.try_get("trigger_kind")?,
        trigger_key: row.try_get("trigger_key")?,
        mode: row.try_get("mode")?,
        status: row.try_get("status")?,
        skip_reason: row.try_get("skip_reason")?,
        queued_at: row.try_get("queued_at")?,
        started_at: row.try_get("started_at")?,
        finished_at: row.try_get("finished_at")?,
        deadline_at: row.try_get("deadline_at")?,
        summary: row.try_get("summary")?,
        result: row.try_get("result")?,
        error_class: row.try_get("error_class")?,
        error_message: row.try_get("error_message")?,
        thread_ref: row.try_get("thread_ref")?,
        attempt: row.try_get("attempt")?,
        workflow_run_id: row.try_get("workflow_run_id")?,
        grant_id: row.try_get("grant_id")?,
        requested_by: row.try_get("requested_by")?,
        content_acl: row.try_get("content_acl")?,
        content_classes: row.try_get("content_classes")?,
        tool_calls: row.try_get("tool_calls")?,
        proposals: row.try_get("proposals")?,
        task_creates: row.try_get("task_creates")?,
        writes: row.try_get("writes")?,
        turns: row.try_get("turns")?,
        usage: row.try_get("usage")?,
        trigger_context: row.try_get("trigger_context")?,
        version_no: row.try_get("version_no")?,
    })
}

impl RunRow {
    pub(crate) fn status(&self) -> RunStatus {
        RunStatus::parse(&self.status).unwrap_or(RunStatus::Failed)
    }

    pub(crate) fn mode(&self) -> RunMode {
        RunMode::parse(&self.mode).unwrap_or(RunMode::Normal)
    }

    pub(crate) fn trigger_kind(&self) -> TriggerKind {
        TriggerKind::parse(&self.trigger_kind).unwrap_or(TriggerKind::Manual)
    }

    pub(crate) fn error_class(&self) -> Option<ErrorClass> {
        self.error_class.as_deref().and_then(ErrorClass::parse)
    }

    /// Whether the run has ended (every status but `queued` and `running`).
    pub(crate) fn is_final(&self) -> bool {
        !matches!(self.status(), RunStatus::Queued | RunStatus::Running)
    }

    /// `L-3/run-42`.
    pub(crate) fn reference(&self, loop_key: &str) -> String {
        format!("{loop_key}/run-{}", self.number)
    }
}

/// A run to insert at admission.
pub(crate) struct NewRunRow<'a> {
    pub(crate) id: Uuid,
    pub(crate) loop_id: Uuid,
    pub(crate) loop_version_id: Uuid,
    pub(crate) number: i64,
    pub(crate) trigger_kind: TriggerKind,
    pub(crate) trigger_key: &'a str,
    pub(crate) mode: RunMode,
    pub(crate) requested_by: Option<Uuid>,
    pub(crate) queued_at: Timestamp,
    pub(crate) trigger_context: Option<&'a Value>,
    /// The loop's platform project, copied so "all runs in a project" needs no join.
    pub(crate) project_id: Option<Uuid>,
}

/// Inserts the run as `queued`; `false` when the loop already has a run with that trigger key.
pub(crate) async fn insert_run(tx: &mut Tx, run: &NewRunRow<'_>) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO loops.run
            (id, loop_id, loop_version_id, number, trigger_kind, trigger_key, mode, status,
             queued_at, requested_by, trigger_context, project_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'queued', $8, $9, $10, $11)
         ON CONFLICT (loop_id, trigger_key) DO NOTHING",
    )
    .bind(run.id)
    .bind(run.loop_id)
    .bind(run.loop_version_id)
    .bind(run.number)
    .bind(run.trigger_kind.as_str())
    .bind(run.trigger_key)
    .bind(run.mode.as_str())
    .bind(run.queued_at)
    .bind(run.requested_by)
    .bind(run.trigger_context)
    .bind(run.project_id)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// The run with `trigger_key` of `loop_id`, if any.
pub(crate) async fn run_by_trigger_key(
    tx: &mut Tx,
    loop_id: Uuid,
    trigger_key: &str,
) -> Result<Option<RunRow>, sqlx::Error> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLS} FROM loops.run r WHERE r.loop_id = $1 AND r.trigger_key = $2"
    )))
    .bind(loop_id)
    .bind(trigger_key)
    .fetch_optional(&mut **tx)
    .await?;
    row.as_ref().map(run_row_of).transpose()
}

/// A run by id; `lock` takes the row `FOR UPDATE`.
pub(crate) async fn run_by_id(
    tx: &mut Tx,
    id: Uuid,
    lock: bool,
) -> Result<Option<RunRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {RUN_COLS} FROM loops.run r WHERE r.id = $1{}",
        if lock { " FOR UPDATE OF r" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    row.as_ref().map(run_row_of).transpose()
}

/// A run by its number within the loop.
pub(crate) async fn run_by_number(
    tx: &mut Tx,
    loop_id: Uuid,
    number: i64,
) -> Result<Option<RunRow>, sqlx::Error> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLS} FROM loops.run r WHERE r.loop_id = $1 AND r.number = $2"
    )))
    .bind(loop_id)
    .bind(number)
    .fetch_optional(&mut **tx)
    .await?;
    row.as_ref().map(run_row_of).transpose()
}

/// The admission counts. The status test is in `WHERE` too (both counts are subsets of it), so
/// `run_loop_status_idx (loop_id, status)` narrows the scan to the live runs.
const COUNTS_SQL: &str = "SELECT
            count(*) FILTER (WHERE workflow_run_id IS NOT NULL
                             AND status IN ('queued', 'running')) AS active,
            count(*) FILTER (WHERE workflow_run_id IS NULL AND status = 'queued') AS waiting
         FROM loops.run
         WHERE loop_id = $1 AND mode = 'normal' AND status IN ('queued', 'running')";

/// How many normal runs of the loop hold a slot (a started workflow that has not ended) and how
/// many wait without a workflow.
pub(crate) async fn counts(tx: &mut Tx, loop_id: Uuid) -> Result<(i64, i64), sqlx::Error> {
    let row = sqlx::query(COUNTS_SQL)
        .bind(loop_id)
        .fetch_one(&mut **tx)
        .await?;
    Ok((row.try_get("active")?, row.try_get("waiting")?))
}

/// The oldest normal run that waits without a workflow, locked.
pub(crate) async fn oldest_waiting(
    tx: &mut Tx,
    loop_id: Uuid,
) -> Result<Option<RunRow>, sqlx::Error> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLS} FROM loops.run r
         WHERE r.loop_id = $1 AND r.mode = 'normal' AND r.workflow_run_id IS NULL
           AND r.status = 'queued'
         ORDER BY r.number LIMIT 1 FOR UPDATE OF r"
    )))
    .bind(loop_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.as_ref().map(run_row_of).transpose()
}

pub(crate) async fn set_workflow(
    tx: &mut Tx,
    run_id: Uuid,
    workflow_run_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE loops.run SET workflow_run_id = $2 WHERE id = $1")
        .bind(run_id)
        .bind(workflow_run_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Whether the run has an output that waits for review, or a dispatched write that has not been
/// recorded yet (it may still produce a proposal, so the run is held for review).
pub(crate) async fn has_pending_output(tx: &mut Tx, run_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM loops.output WHERE run_id = $1 AND state = 'pending')
             OR EXISTS (SELECT 1 FROM loops.run WHERE id = $1 AND writes_in_flight > 0)",
    )
    .bind(run_id)
    .fetch_one(&mut **tx)
    .await
}

/// When the last normal run of the loop that did its work finished.
pub(crate) async fn last_successful_run_at(
    tx: &mut Tx,
    loop_id: Uuid,
) -> Result<Option<Timestamp>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT max(finished_at) FROM loops.run
         WHERE loop_id = $1 AND mode = 'normal' AND status IN ('succeeded', 'needs_review')",
    )
    .bind(loop_id)
    .fetch_one(&mut **tx)
    .await
}

// ----- the run log -------------------------------------------------------------------------

/// The length `value` has as `jsonb` text (`{"a": 1, "b": [1, 2]}`): the compact form plus the
/// space `jsonb` puts after each colon and comma.
fn jsonb_text_len(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            let inner: usize = map
                .iter()
                .map(|(k, v)| Value::String(k.clone()).to_string().len() + 2 + jsonb_text_len(v))
                .sum();
            // braces, plus ", " between entries
            2 + inner + map.len().saturating_sub(1) * 2
        }
        Value::Array(items) => {
            let inner: usize = items.iter().map(jsonb_text_len).sum();
            2 + inner + items.len().saturating_sub(1) * 2
        }
        other => other.to_string().len(),
    }
}

/// `payload` itself when it fits the table's limit as `jsonb` text, else a marker that keeps
/// the first part of its text.
pub(crate) fn bounded_payload(payload: Value) -> Value {
    // Leave room for the marker object around the preview.
    const LIMIT: usize = MAX_PAYLOAD_BYTES - 1024;
    let length = jsonb_text_len(&payload);
    if length <= LIMIT {
        return payload;
    }
    let text = payload.to_string();
    let keep: String = text.chars().take(16 * 1024).collect();
    json!({"truncated": true, "original_bytes": length, "preview": keep})
}

/// Appends an entry to the run's log with the next sequence number; the payload is bounded.
pub(crate) async fn append_event(
    tx: &mut Tx,
    run_id: Uuid,
    at: Timestamp,
    kind: &str,
    payload: Value,
) -> Result<i64, sqlx::Error> {
    let payload = bounded_payload(payload);
    for _ in 0..4 {
        // The primary key arbitrates a concurrent appender (a host report during a step).
        let inserted: Option<i64> = sqlx::query_scalar(
            "INSERT INTO loops.run_event (run_id, seq, at, kind, payload)
             SELECT $1::uuid, coalesce(max(seq), 0) + 1, $2::timestamptz, $3::text, $4::jsonb
             FROM loops.run_event WHERE run_id = $1
             ON CONFLICT DO NOTHING RETURNING seq",
        )
        .bind(run_id)
        .bind(at)
        .bind(kind)
        .bind(&payload)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(seq) = inserted {
            return Ok(seq);
        }
    }
    Err(sqlx::Error::Protocol(
        "the run log sequence is contended".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_admission_counts_narrow_the_scan_by_status_in_the_index() {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        let mut tx = test.admin().begin().await.unwrap();
        sqlx::raw_sql("SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let plan =
            wrapt_testkit::explain::explain_with(&mut tx, COUNTS_SQL, |q| q.bind(Uuid::nil()))
                .await;
        wrapt_testkit::explain::assert_plan_uses_index(&plan, "run_loop_status_idx");
        assert!(
            plan.lines()
                .any(|l| l.trim_start().starts_with("Index Cond:") && l.contains("status = ANY")),
            "status not in the index condition:\n{plan}"
        );
    }

    #[test]
    fn small_payloads_pass_and_large_ones_are_marked() {
        let small = json!({"a": [1, 2, 3], "b": "x"});
        assert_eq!(bounded_payload(small.clone()), small);
        let big = json!({"text": "y".repeat(70_000)});
        let marked = bounded_payload(big);
        assert_eq!(marked["truncated"], true);
        assert!(marked["preview"].as_str().unwrap().len() < 20_000);
        assert!(jsonb_text_len(&marked) < MAX_PAYLOAD_BYTES);
    }

    #[test]
    fn the_jsonb_text_length_counts_the_spaces() {
        let v = json!({"a": 1, "b": [1, 2]});
        // {"a": 1, "b": [1, 2]}
        assert_eq!(jsonb_text_len(&v), 21);
        assert_eq!(jsonb_text_len(&json!({})), 2);
        assert_eq!(jsonb_text_len(&json!([])), 2);
    }
}
