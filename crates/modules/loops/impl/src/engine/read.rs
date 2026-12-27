//! Reading runs (AG7 D15). A run's **metadata** follows the loop's visibility; its **content**
//! (summary, result, error message, output previews, the log) carries the owner-only ACL and the
//! classes the run snapshotted when it started. The ACL is read in the same statement as the
//! content, and a reader who fails it gets the metadata with the content left out.

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{Action, Decision, Resource, Visibility, decide};
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, Principal};
use wrapt_db::Tx;
use wrapt_loops_api::{
    ErrorClass, ListRuns, LoopsError, MODULE, Output, OutputKind, OutputState, Run, RunDetail,
    RunId, RunLogEntry, RunPage,
};

use super::store::{self, RUN_COLS, RunRow, run_row_of};
use crate::repo::{self, parse_key};
use crate::service::{Service, require_row, unavailable};

fn invalid(pointer: &str, message: &str) -> LoopsError {
    LoopsError::Invalid(vec![wrapt_core::FieldError::new(
        pointer, "invalid", message,
    )])
}

/// Whether `principal` may read the content of `run`: it must be on the run's ACL and hold every
/// class the run snapshotted. A run that never started has no content to protect.
pub(crate) fn content_visible(principal: &Principal, run: &RunRow) -> bool {
    if run.content_acl.is_empty() {
        return true;
    }
    let allowed = |data_class: Option<DataClass>| {
        decide(
            principal,
            Action::Read,
            &Resource {
                id: run.id,
                module: MODULE,
                visibility: Visibility::Restricted,
                acl_principals: &run.content_acl,
                data_class,
            },
        ) == Decision::Allow
    };
    let classes: Vec<DataClass> = run
        .content_classes
        .iter()
        .filter_map(|c| c.parse().ok())
        .collect();
    if classes.is_empty() {
        allowed(None)
    } else {
        classes.into_iter().all(|c| allowed(Some(c)))
    }
}

/// The API form of a run; content fields are left out unless `content`.
pub(crate) fn run_dto(row: &RunRow, loop_key: &str, content: bool) -> Run {
    let count = |n: i32| u32::try_from(n).unwrap_or(0);
    Run {
        id: RunId::from_uuid(row.id),
        reference: row.reference(loop_key),
        loop_key: loop_key.to_owned(),
        number: row.number,
        version: count(row.version_no),
        trigger_kind: row.trigger_kind(),
        trigger_key: row.trigger_key.clone(),
        mode: row.mode(),
        status: row.status(),
        skip_reason: row.skip_reason.clone(),
        queued_at: row.queued_at,
        started_at: row.started_at,
        finished_at: row.finished_at,
        summary: content.then(|| row.summary.clone()).flatten(),
        result: content.then(|| row.result.clone()).flatten(),
        error_class: row.error_class.as_deref().and_then(ErrorClass::parse),
        error_message: content.then(|| row.error_message.clone()).flatten(),
        thread_ref: row.thread_ref.clone(),
        attempt: count(row.attempt),
        tool_calls: count(row.tool_calls),
        proposals: count(row.proposals),
        task_creates: count(row.task_creates),
        writes: count(row.writes),
        turns: count(row.turns),
        usage: row.usage.clone(),
        content_restricted: !content,
    }
}

async fn outputs_of(tx: &mut Tx, run_id: Uuid, content: bool) -> Result<Vec<Output>, LoopsError> {
    let rows = sqlx::query(
        "SELECT id, kind, tool, target_ref, proposal_ref, state, confidence::float8 AS confidence,
                preview, created_at
         FROM loops.output WHERE run_id = $1 ORDER BY created_at, id",
    )
    .bind(run_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            let kind: String = r.try_get("kind")?;
            let state: String = r.try_get("state")?;
            let preview: Option<Value> = r.try_get("preview")?;
            Ok(Output {
                id: r.try_get("id")?,
                kind: OutputKind::parse(&kind).unwrap_or(OutputKind::RunReport),
                tool: r.try_get("tool")?,
                target_ref: r.try_get("target_ref")?,
                proposal_ref: r.try_get("proposal_ref")?,
                state: OutputState::parse(&state).unwrap_or(OutputState::Recorded),
                confidence: r.try_get("confidence")?,
                preview: content.then_some(preview).flatten(),
                created_at: r.try_get("created_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(unavailable)
}

/// The test seam between a run's ACL check and its content read (a no-op in a deployment).
async fn after_run_check(svc: &Service, run_id: Uuid) {
    if let Some(hook) = svc.deps.hooks.after_run_check.clone() {
        hook(run_id).await;
    }
}

/// The caller's view of the loop `key`: the readable loop row, in a transaction of the caller.
async fn readable_loop(
    svc: &Service,
    cx: &Ctx,
    key: &str,
) -> Result<(Tx, repo::LoopRow), LoopsError> {
    svc.enabled(cx)?;
    let which = parse_key(key).ok_or(LoopsError::NotFound)?;
    let mut tx = svc.begin(cx).await?;
    // One snapshot for the whole read: a run's content ACL and its content are read
    // by separate statements, and under READ COMMITTED a run that starts in between (its ACL,
    // events and outputs are written by `prepare`) would hand its content to a reader who
    // passed the check against the empty ACL of the queued run. REPEATABLE READ pins every
    // statement to the first one's snapshot. It must be the first statement after `begin`
    // (the role and timeout settings take no snapshot). Every run-content read goes through
    // this function, so the guarantee is structural.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    let row = repo::read(&mut tx, cx.principal(), which).await?;
    require_row(cx.principal(), Action::Read, &row)?;
    Ok((tx, row))
}

pub(crate) async fn list_runs(
    svc: &Service,
    cx: &Ctx,
    key: &str,
    query: ListRuns,
) -> Result<RunPage, LoopsError> {
    let (mut tx, row) = readable_loop(svc, cx, key).await?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(invalid("/limit", "The limit is 1 to 100."));
    }
    let after = query
        .cursor
        .as_deref()
        .map(|c| {
            c.parse::<i64>()
                .map_err(|_| invalid("/cursor", "Not a cursor."))
        })
        .transpose()?;
    let mut qb = sqlx::QueryBuilder::<sqlx::Postgres>::new(format!(
        "SELECT {RUN_COLS} FROM loops.run r WHERE r.loop_id = "
    ));
    qb.push_bind(row.id);
    if let Some(status) = query.status {
        qb.push(" AND r.status = ").push_bind(status.as_str());
    }
    if let Some(after) = after {
        qb.push(" AND r.number < ").push_bind(after);
    }
    qb.push(" ORDER BY r.number DESC LIMIT ")
        .push_bind(i64::from(limit) + 1);
    let rows = qb.build().fetch_all(&mut *tx).await.map_err(unavailable)?;
    let mut runs = rows
        .iter()
        .map(run_row_of)
        .collect::<Result<Vec<_>, _>>()
        .map_err(unavailable)?;
    let more = runs.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    runs.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let next_cursor = more
        .then(|| runs.last().map(|r| r.number.to_string()))
        .flatten();
    let loop_key = row.key();
    Ok(RunPage {
        items: runs
            .iter()
            .map(|r| run_dto(r, &loop_key, content_visible(cx.principal(), r)))
            .collect(),
        next_cursor,
    })
}

pub(crate) async fn get_run(
    svc: &Service,
    cx: &Ctx,
    key: &str,
    number: i64,
) -> Result<RunDetail, LoopsError> {
    let (mut tx, row) = readable_loop(svc, cx, key).await?;
    let run = store::run_by_number(&mut tx, row.id, number)
        .await
        .map_err(unavailable)?
        .ok_or(LoopsError::NotFound)?;
    let content = content_visible(cx.principal(), &run);
    after_run_check(svc, run.id).await;
    let outputs = outputs_of(&mut tx, run.id, content).await?;
    Ok(RunDetail {
        run: run_dto(&run, &row.key(), content),
        outputs,
    })
}

pub(crate) async fn run_events(
    svc: &Service,
    cx: &Ctx,
    key: &str,
    number: i64,
    after_seq: Option<i64>,
    limit: Option<u32>,
) -> Result<Vec<RunLogEntry>, LoopsError> {
    let (mut tx, row) = readable_loop(svc, cx, key).await?;
    let limit = limit.unwrap_or(200);
    if !(1..=1000).contains(&limit) {
        return Err(invalid("/limit", "The limit is 1 to 1000."));
    }
    let run = store::run_by_number(&mut tx, row.id, number)
        .await
        .map_err(unavailable)?
        .ok_or(LoopsError::NotFound)?;
    if !content_visible(cx.principal(), &run) {
        return Err(LoopsError::NotFound);
    }
    after_run_check(svc, run.id).await;
    let rows = sqlx::query(
        "SELECT seq, at, kind, payload FROM loops.run_event
         WHERE run_id = $1 AND seq > $2 ORDER BY seq LIMIT $3",
    )
    .bind(run.id)
    .bind(after_seq.unwrap_or(0))
    .bind(i64::from(limit))
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok(RunLogEntry {
                seq: r.try_get("seq")?,
                at: r.try_get("at")?,
                kind: r.try_get("kind")?,
                payload: r.try_get("payload")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(unavailable)
}

/// The loop's outputs that wait for review, newest first, at most 50 (D16). Each is resolved
/// through the proposal service as the reader, which applies the shell's visibility and its
/// per-reader projection; a proposal the reader cannot see is left out, and so is one that is
/// no longer waiting for a decision.
pub(crate) async fn list_reviews(
    svc: &Service,
    cx: &Ctx,
    key: &str,
) -> Result<Vec<wrapt_loops_api::ReviewItem>, LoopsError> {
    let (mut tx, row) = readable_loop(svc, cx, key).await?;
    let rows = sqlx::query(
        "SELECT o.proposal_ref, o.kind, r.number
         FROM loops.output o JOIN loops.run r ON r.id = o.run_id
         WHERE r.loop_id = $1 AND o.state = 'pending' AND o.proposal_ref IS NOT NULL
         ORDER BY o.created_at DESC, o.id DESC LIMIT 50",
    )
    .bind(row.id)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    // Do not hold the connection while the shell answers.
    tx.rollback().await.map_err(unavailable)?;
    let proposals = svc
        .deps
        .proposals()
        .map_err(|_| LoopsError::Unavailable)?
        .clone();
    let loop_key = row.key();
    let mut items = Vec::with_capacity(rows.len());
    for r in &rows {
        let proposal_ref: String = r.try_get("proposal_ref").map_err(unavailable)?;
        let kind: String = r.try_get("kind").map_err(unavailable)?;
        let number: i64 = r.try_get("number").map_err(unavailable)?;
        let Ok(human) = proposal_ref.parse::<wrapt_core::refs::HumanKey>() else {
            continue;
        };
        match proposals.get(cx, &human).await {
            Ok(p) if p.state == wrapt_shell_api::ProposalState::Pending => {
                items.push(wrapt_loops_api::ReviewItem {
                    proposal_ref,
                    run_ref: format!("{loop_key}/run-{number}"),
                    kind: OutputKind::parse(&kind).unwrap_or(OutputKind::EntityPatch),
                });
            }
            Ok(_)
            | Err(wrapt_shell_api::ShellError::NotFound | wrapt_shell_api::ShellError::Forbidden) =>
                {}
            Err(error) => return Err(unavailable(error)),
        }
    }
    Ok(items)
}
