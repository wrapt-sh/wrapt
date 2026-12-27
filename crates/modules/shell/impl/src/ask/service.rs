//! The Ask operations behind `/api/v1/asks` (ADR-0129 decisions 1, 2, 5 and 10).
//!
//! **Admission** of a turn: the shell's transaction stores it `running` (the one-running index,
//! the row lock of a follow-up and the hourly count are enforced there), then an identity
//! transaction issues the turn's grant as the person's session. If the grant is refused, a
//! compensating transaction conditioned on the admitted generation undoes the turn. The turn then
//! runs in a task of this process and the `POST` answers `202` with the ask.

use std::collections::BTreeSet;

use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;

use super::access::{self, parse_classes};
use super::dto::{Ask, AskProblem, AskState, AskStep, AskSummary, AskTurn};
use super::limits::{self, plus};
use super::run::{self, Admitted};
use super::store::{self, ACCESS_CHANGED, AskRow, INTERRUPTED, NewRows, RUNNING, TurnRow};
use super::{AskDeps, AskError, grant, notice};

/// A first question.
#[derive(Debug, Clone)]
pub struct NewAsk {
    /// The question.
    pub question: String,
    /// Refs to read first.
    pub context: Vec<String>,
    /// The project's slug or id.
    pub project: String,
}

/// A follow-up.
#[derive(Debug, Clone)]
pub struct NewTurn {
    /// The question.
    pub question: String,
    /// Refs to read first.
    pub context: Vec<String>,
}

const MAX_QUESTION: usize = 4_000;
const MAX_CONTEXT: usize = 10;

fn check_question(question: &str, context: &[String]) -> Result<String, AskError> {
    let mut errors = Vec::new();
    let trimmed = question.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_QUESTION {
        errors.push(FieldError::new(
            "/question",
            "invalid_length",
            "the question must have 1 to 4,000 characters",
        ));
    }
    if context.len() > MAX_CONTEXT {
        errors.push(FieldError::new(
            "/context",
            "too_many",
            "at most 10 context refs",
        ));
    }
    if errors.is_empty() {
        Ok(trimmed.to_owned())
    } else {
        Err(AskError::Invalid(errors))
    }
}

fn days(n: i64) -> std::time::Duration {
    std::time::Duration::from_secs(u64::try_from(n).unwrap_or(30) * 86_400)
}

/// Revokes grants of turns that a stale fix marked interrupted.
async fn revoke_all(deps: &AskDeps, grants: Vec<Uuid>) {
    for g in grants {
        grant::revoke(
            deps,
            wrapt_core::id::GrantId::from_uuid(g),
            "ask turn interrupted",
        )
        .await;
    }
}

/// The project a body names, when the person reaches it.
async fn project_of(deps: &AskDeps, cx: &Ctx, key: &str) -> Result<(Uuid, String), AskError> {
    let invalid = || {
        AskError::Invalid(vec![FieldError::new(
            "/project",
            "unavailable",
            "no such project, or not one of yours",
        )])
    };
    let found = deps
        .shell
        .projects
        .find(key.trim())
        .await
        .map_err(AskError::internal)?
        .ok_or_else(invalid)?;
    let id = found.project.id.as_uuid();
    if !cx.principal().projects.contains(id) {
        return Err(invalid());
    }
    Ok((id, found.project.slug))
}

/// Issues the turn's grant and, on success, records it and starts the turn. On refusal the
/// admission is undone.
#[allow(clippy::too_many_arguments)]
async fn launch(
    deps: &AskDeps,
    cx: &Ctx,
    row: &AskRow,
    seq: i64,
    generation: i64,
    previous: Option<store::Previous<'_>>,
    question: String,
    context: Vec<String>,
    project_slug: String,
) -> Result<(), AskError> {
    let started_at = cx.now();
    let expires = plus(started_at, deps.limits.wall_clock + deps.limits.grant_grace);
    let system = grant::system(deps, None);
    let (grant_id, classes) = match grant::issue(deps, cx, row.id, row.project_id, expires).await {
        Ok(issued) => issued,
        Err(error) => {
            store::compensate(&deps.shell.db, &system, row.id, seq, generation, previous).await?;
            return Err(error);
        }
    };
    if !store::set_grant(
        &deps.shell.db,
        &system,
        row.id,
        seq,
        generation,
        grant_id.as_uuid(),
    )
    .await?
    {
        // The ask moved on (an erasure) before the turn started.
        grant::revoke(deps, grant_id, "ask turn not started").await;
        return Ok(());
    }
    let transcript = match &row.transcript {
        Some(serde_json::Value::Array(items)) if seq > 1 => Some(items.clone()),
        _ => None,
    };
    run::spawn(
        deps,
        Admitted {
            ask: row.id,
            seq,
            generation,
            user: cx.principal().user_id,
            project: project_slug,
            grant: grant_id,
            classes,
            question,
            context,
            transcript,
            seen: parse_classes(&row.classes_seen),
            sources: row.sources.clone(),
            started_at,
        },
    );
    notice::ask_updated(deps, cx.principal().user_id);
    Ok(())
}

/// `POST /api/v1/asks`: a first question.
///
/// # Errors
/// As the API: `403` (not a member's or admin's session, frozen agents), `422` (question,
/// context, project), `409 ask_running`, `429`, `503` (Ask off).
pub async fn start(deps: &AskDeps, cx: &Ctx, new: NewAsk) -> Result<Ask, AskError> {
    access::require_asker(cx)?;
    access::require_route(deps)?;
    let question = check_question(&new.question, &new.context)?;
    let (project, slug) = project_of(deps, cx, &new.project).await?;
    let user = cx.principal().user_id.as_uuid();
    let now = cx.now();
    let id = Uuid::now_v7();
    let mut tx = Tx::begin(&deps.shell.db, crate::SCHEMA, cx).await?;
    let context =
        access::check_context(deps, &mut tx, cx.principal(), project, &new.context).await?;
    let stale =
        store::fix_stale(&mut tx, user, limits::stale_before(&deps.limits, now), now).await?;
    limits::check_hourly(&deps.limits, &mut tx, user, now).await?;
    let rows = NewRows {
        id,
        user,
        project,
        instance: deps.runtime.instance_id(),
        now,
        expires_at: plus(now, days(deps.limits.retention_days)),
        question: &question,
        context: &context,
    };
    if let Err(error) = store::insert_ask(&mut tx, &rows).await {
        let _ = tx.rollback().await;
        revoke_all(deps, stale).await;
        return Err(if store::is_one_running(&error) {
            AskError::Running
        } else {
            AskError::internal(error)
        });
    }
    let row = store::find_ask(&mut tx, id, user)
        .await?
        .ok_or(AskError::NotFound)?;
    tx.commit().await?;
    revoke_all(deps, stale).await;
    launch(
        deps,
        cx,
        &row,
        1,
        row.generation,
        None,
        question,
        context,
        slug,
    )
    .await?;
    get(deps, cx, id).await
}

/// `POST /api/v1/asks/{id}/turns`: a follow-up.
///
/// # Errors
/// As [`start`], plus `404` (not the person's) and `409 ask_closed` (closed, withheld, expired
/// or at six turns).
pub async fn follow_up(deps: &AskDeps, cx: &Ctx, id: Uuid, new: NewTurn) -> Result<Ask, AskError> {
    access::require_asker(cx)?;
    access::require_route(deps)?;
    let question = check_question(&new.question, &new.context)?;
    let user = cx.principal().user_id.as_uuid();
    let now = cx.now();
    let mut tx = Tx::begin(&deps.shell.db, crate::SCHEMA, cx).await?;
    let stale =
        store::fix_stale(&mut tx, user, limits::stale_before(&deps.limits, now), now).await?;
    let admitted = admit_follow_up(deps, cx, &mut tx, id, user, now, &question, &new.context).await;
    let (row, seq, previous, context) = match admitted {
        Ok(found) => found,
        Err(error) => {
            let _ = tx.rollback().await;
            // A stale fix of this request is still worth keeping: write it alone.
            if !stale.is_empty() {
                let mut fix = Tx::begin(&deps.shell.db, crate::SCHEMA, cx).await?;
                let again =
                    store::fix_stale(&mut fix, user, limits::stale_before(&deps.limits, now), now)
                        .await?;
                fix.commit().await?;
                revoke_all(deps, again).await;
            }
            return Err(error);
        }
    };
    tx.commit().await?;
    revoke_all(deps, stale).await;
    let slug = project_slug(deps, row.project_id).await;
    launch(
        deps,
        cx,
        &row,
        seq,
        row.generation,
        Some(store::Previous {
            state: &previous.0,
            sources: &previous.1,
        }),
        question,
        context,
        slug,
    )
    .await?;
    get(deps, cx, id).await
}

/// The admission of a follow-up in `tx`: the row lock, the state checks, the read checks, the
/// hourly count, a new generation and the next `seq`.
#[allow(clippy::too_many_arguments)]
async fn admit_follow_up(
    deps: &AskDeps,
    cx: &Ctx,
    tx: &mut Tx,
    id: Uuid,
    user: Uuid,
    now: Timestamp,
    question: &str,
    context: &[String],
) -> Result<(AskRow, i64, (String, Vec<String>), Vec<String>), AskError> {
    let row = store::lock_ask(tx, id, user)
        .await?
        .ok_or(AskError::NotFound)?;
    if row.state == RUNNING {
        return Err(AskError::Running);
    }
    let turns = store::turns(tx, id).await?;
    let count = u32::try_from(turns.len()).unwrap_or(u32::MAX);
    if row.closed || row.expires_at <= now || count >= deps.limits.turns_per_ask {
        return Err(AskError::Closed);
    }
    if access::withheld(deps, tx, cx.principal(), &row).await? {
        return Err(AskError::Closed);
    }
    let context = access::check_context(deps, tx, cx.principal(), row.project_id, context).await?;
    let all: BTreeSet<&String> = row.sources.iter().chain(&context).collect();
    if all.len() > deps.limits.max_sources {
        return Err(AskError::Closed);
    }
    limits::check_hourly(&deps.limits, tx, user, now).await?;
    let generation = match store::admit_follow_up(tx, id, deps.runtime.instance_id(), now).await {
        Ok(generation) => generation,
        Err(error) if store::is_one_running(&error) => return Err(AskError::Running),
        Err(error) => return Err(AskError::internal(error)),
    };
    let seq = i64::from(count) + 1;
    store::insert_turn(tx, id, seq, question, &context, now)
        .await
        .map_err(AskError::internal)?;
    let sources: Vec<String> = all.into_iter().cloned().collect();
    sqlx::query("UPDATE shell.ask SET sources = $2 WHERE id = $1")
        .bind(id)
        .bind(&sources)
        .execute(&mut **tx)
        .await?;
    let previous = (row.state.clone(), row.sources.clone());
    let row = AskRow {
        generation,
        sources,
        ..row
    };
    Ok((row, seq, previous, context))
}

async fn project_slug(deps: &AskDeps, project: Uuid) -> String {
    match deps.shell.projects.find(&project.to_string()).await {
        Ok(Some(found)) => found.project.slug,
        _ => project.to_string(),
    }
}

fn parse_steps(steps: &serde_json::Value, stale: bool) -> Vec<AskStep> {
    let mut out: Vec<AskStep> = serde_json::from_value(steps.clone()).unwrap_or_default();
    if stale {
        for step in &mut out {
            if step.state == "running" {
                step.state = "failed".to_owned();
            }
        }
    }
    out
}

/// The view of a turn; `withheld` keeps only the question.
fn turn_view(turn: TurnRow, withheld: bool, stale: bool, sources: &BTreeSet<String>) -> AskTurn {
    let (model, prompt_version) = turn.provenance.as_ref().map_or((None, None), |p| {
        (
            p.get("model").and_then(|v| v.as_str()).map(str::to_owned),
            p.get("prompt_version")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
        )
    });
    let running_stale = turn.state == RUNNING && stale;
    let state = if running_stale {
        AskState::Failed
    } else {
        AskState::parse(&turn.state)
    };
    let error = if running_stale {
        Some(AskProblem::of(INTERRUPTED))
    } else {
        turn.error_code.as_deref().map(AskProblem::of)
    };
    let citations = turn
        .answer_md
        .as_deref()
        .map(|a| super::sources::cite(a, sources).1)
        .unwrap_or_default();
    let seq = u8::try_from(turn.seq).unwrap_or(0);
    if withheld {
        return AskTurn {
            seq,
            question: turn.question,
            context: Vec::new(),
            state,
            steps: Vec::new(),
            answer_md: None,
            citations: Vec::new(),
            error: turn
                .answer_md
                .as_ref()
                .map(|_| AskProblem::of(ACCESS_CHANGED))
                .or(error),
            model,
            prompt_version,
            started_at: turn.started_at,
            finished_at: turn.finished_at,
        };
    }
    AskTurn {
        seq,
        question: turn.question,
        context: turn.context_refs,
        state,
        steps: parse_steps(&turn.steps, running_stale),
        answer_md: turn.answer_md,
        citations,
        error,
        model,
        prompt_version,
        started_at: turn.started_at,
        finished_at: turn
            .finished_at
            .or(running_stale.then_some(turn.started_at)),
    }
}

/// `GET /api/v1/asks/{id}`: the person's ask, with its answers only while every read check holds.
///
/// # Errors
/// `403` (not a member's or admin's session), `404` (not the person's).
pub async fn get(deps: &AskDeps, cx: &Ctx, id: Uuid) -> Result<Ask, AskError> {
    access::require_asker(cx)?;
    let user = cx.principal().user_id.as_uuid();
    let now = cx.now();
    let mut tx = Tx::begin(&deps.shell.db, crate::SCHEMA, cx).await?;
    // One snapshot for the ask (its sources and classes) and its turns (the answers): a turn that
    // ends between the two reads must not pair a new answer with the old sources.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let row = store::find_ask(&mut tx, id, user)
        .await?
        .ok_or(AskError::NotFound)?;
    if row.expires_at <= now {
        let _ = tx.rollback().await;
        return Err(AskError::NotFound);
    }
    let turns = store::turns(&mut tx, id).await?;
    let withheld = access::withheld(deps, &mut tx, cx.principal(), &row).await?;
    tx.rollback().await?;
    let sources: BTreeSet<String> = row.sources.iter().cloned().collect();
    let stale_turn = turns
        .iter()
        .any(|t| t.state == RUNNING && limits::is_stale(&deps.limits, t.started_at, now));
    let mut views: Vec<AskTurn> = turns
        .into_iter()
        .map(|t| {
            let stale = t.state == RUNNING && limits::is_stale(&deps.limits, t.started_at, now);
            turn_view(t, withheld, stale, &sources)
        })
        .collect();
    let state = if row.state == RUNNING && stale_turn {
        AskState::Failed
    } else {
        AskState::parse(&row.state)
    };
    if withheld {
        for turn in &mut views {
            turn.citations.clear();
        }
    }
    Ok(Ask {
        id: row.id,
        project: project_slug(deps, row.project_id).await,
        state,
        created_at: row.created_at,
        expires_at: row.expires_at,
        error: withheld.then(|| AskProblem::of(ACCESS_CHANGED)),
        turns: views,
    })
}

/// `GET /api/v1/asks?limit=`: the person's recent questions, newest first: the first question,
/// the state and the time, which are the person's own words (no source check).
///
/// # Errors
/// `403` (not a member's or admin's session).
pub async fn list(deps: &AskDeps, cx: &Ctx, limit: u32) -> Result<Vec<AskSummary>, AskError> {
    access::require_asker(cx)?;
    let user = cx.principal().user_id.as_uuid();
    let now = cx.now();
    let mut tx = Tx::begin(&deps.shell.db, crate::SCHEMA, cx).await?;
    let rows = store::summaries(&mut tx, user, now, i64::from(limit.clamp(1, 20))).await?;
    tx.rollback().await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let stale = row
            .running_since
            .is_some_and(|at| limits::is_stale(&deps.limits, at, now));
        out.push(AskSummary {
            id: row.id,
            project: project_slug(deps, row.project_id).await,
            question: row.question,
            state: if stale {
                AskState::Failed
            } else {
                AskState::parse(&row.state)
            },
            created_at: row.created_at,
        });
    }
    Ok(out)
}

/// `POST /api/v1/asks/{id}:cancel`: asks the running turn to stop. The task reads the flag before
/// each tool call and model request; a turn on this instance also stops at once.
///
/// # Errors
/// `403` (not a member's or admin's session), `404` (not the person's).
pub async fn cancel(deps: &AskDeps, cx: &Ctx, id: Uuid) -> Result<(), AskError> {
    access::require_asker(cx)?;
    let user = cx.principal().user_id.as_uuid();
    let mut tx = Tx::begin(&deps.shell.db, crate::SCHEMA, cx).await?;
    let found = store::request_cancel(&mut tx, id, user, cx.now()).await?;
    tx.commit().await?;
    match found {
        None => Err(AskError::NotFound),
        Some(running) => {
            if running {
                deps.runtime.cancel(id);
            }
            Ok(())
        }
    }
}
