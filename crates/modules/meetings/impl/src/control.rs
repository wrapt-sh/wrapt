//! Regenerate and retry (plan D9, D13, D17): the owner of a meeting, or an admin who can see it,
//! starts the next processing generation. Reprocessing keeps what people decided (ADR-0043).

use uuid::Uuid;
use wrapt_authz::{Resource, Visible, can_see};
use wrapt_core::Ctx;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_db::Tx;
use wrapt_meetings_api::MeetingsError;

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::meeting::{self, MeetingRow};
use crate::settings::ensure_enabled;
use crate::workflow::STAGES;

/// A processing generation a request started or found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunStart {
    /// The meeting the run is for.
    pub meeting_id: Uuid,
    /// The generation number.
    pub generation: i64,
    /// `false` when the request had been served before and nothing new started.
    pub started: bool,
}

#[allow(clippy::needless_pass_by_value)] // used as a `map_err` function
fn unavailable(e: Failure) -> MeetingsError {
    tracing::warn!(error = %e, "a meetings run could not be started");
    MeetingsError::Unavailable
}

fn number_of(key: &str) -> Option<i64> {
    key.strip_prefix("M-")?.parse().ok()
}

/// Loads the meeting by key, locked, and checks that the caller may start a run.
async fn authorize(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    key: &str,
) -> Result<MeetingRow, MeetingsError> {
    let number = number_of(key).ok_or(MeetingsError::NotFound)?;
    let id: Option<Uuid> = sqlx::query_scalar("SELECT id FROM meetings.meeting WHERE number = $1")
        .bind(number)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| unavailable(e.into()))?;
    let id = id.ok_or(MeetingsError::NotFound)?;
    let row = meeting::load(tx, id, true).await.map_err(unavailable)?;
    let acl = meeting::acl_from_db(tx, &row).await.map_err(unavailable)?;
    let principal = cx.principal();
    let sees = can_see(
        principal,
        &Resource {
            id,
            module: wrapt_meetings_api::MODULE,
            visibility: acl.visibility,
            acl_principals: &acl.principals,
            data_class: acl.data_class,
        },
        Visible::Content,
    );
    // The project rules of ADR-0112: not a member, or Meetings off in the project, is not found;
    // starting a run is a write, which an archived project refuses.
    let facts = crate::access::facts_for(deps, principal, &row).await?;
    if !sees || !wrapt_authz::project_visible(principal, wrapt_meetings_api::MODULE, &facts) {
        return Err(MeetingsError::NotFound);
    }
    let is_owner = row.owner_user_id == Some(principal.user_id.as_uuid());
    let is_admin = principal.role == Role::Admin;
    if principal.kind == PrincipalKind::Agent || !(is_owner || is_admin) {
        return Err(MeetingsError::Forbidden);
    }
    if facts.archived {
        return Err(MeetingsError::ProjectArchived);
    }
    Ok(row)
}

/// The transcript a run would process, or why none can run.
async fn runnable(tx: &mut Tx, row: &MeetingRow) -> Result<Uuid, MeetingsError> {
    if row.record_decision == "skip" {
        return Err(MeetingsError::Conflict("The meeting was skipped.".into()));
    }
    if !row.classified() {
        // D3a/D10: nothing reaches the model before the calendar classification settles.
        return Err(MeetingsError::Conflict(
            "The meeting is waiting for its calendar classification.".into(),
        ));
    }
    if row.is_private() {
        return Err(MeetingsError::Conflict(
            "Private meetings are processed when an EU route exists.".into(),
        ));
    }
    let transcript: Option<Uuid> = match row.primary_capture_id {
        Some(capture) => sqlx::query_scalar(
            "SELECT id FROM meetings.transcript WHERE capture_id = $1 AND is_current",
        )
        .bind(capture)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| unavailable(e.into()))?,
        None => None,
    };
    transcript.ok_or_else(|| MeetingsError::Conflict("The meeting has no transcript.".into()))
}

/// Starts the next generation over the current transcript. A request key makes the call
/// replayable: the same key returns the generation it started and starts nothing.
///
/// # Errors
/// `Disabled`; `NotFound` for a missing or unreadable meeting; `Forbidden` for anyone but the
/// owner or an admin; `Conflict` when the meeting cannot be processed; `Unavailable`.
pub async fn regenerate(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    request_key: &str,
) -> Result<RunStart, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| unavailable(e.into()))?;
    let row = authorize(deps, &mut tx, cx, key).await?;
    let served: Option<i64> = sqlx::query_scalar(
        "SELECT generation FROM meetings.process_run WHERE meeting_id = $1 AND request_key = $2",
    )
    .bind(row.id)
    .bind(request_key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| unavailable(e.into()))?;
    if let Some(generation) = served {
        tx.rollback().await.map_err(|e| unavailable(e.into()))?;
        return Ok(RunStart {
            meeting_id: row.id,
            generation,
            started: false,
        });
    }
    let transcript = runnable(&mut tx, &row).await?;
    let generation = meeting::begin_run(
        deps,
        &mut tx,
        cx,
        &row,
        transcript,
        "regenerate",
        Some(request_key),
        None,
    )
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(|e| unavailable(e.into()))?;
    Ok(RunStart {
        meeting_id: row.id,
        generation,
        started: true,
    })
}

/// Restarts processing from `stage` (`insights`, `topics`, `links`, `tasks` or `publish`) as the
/// next generation. A stage after `insights` reuses the answer the model already gave.
///
/// # Errors
/// As [`regenerate`], and `Invalid` for an unknown stage; `Conflict` when a later stage has no
/// stored answer to build on.
pub async fn retry(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    stage: &str,
) -> Result<RunStart, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    if !STAGES.iter().any(|(name, _)| *name == stage) {
        return Err(MeetingsError::Invalid(vec![wrapt_core::FieldError::new(
            "/stage",
            "unknown_stage",
            "Use insights, topics, links, tasks or publish.",
        )]));
    }
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| unavailable(e.into()))?;
    let row = authorize(deps, &mut tx, cx, key).await?;
    // Failed native recordings are fetched again whatever the transcript can do (CC1b D9).
    let recordings = match deps.jobs.get() {
        Some(jobs) => crate::recordings::retry_failed(&jobs, &mut tx, row.id, cx.now())
            .await
            .map_err(unavailable)?,
        None => 0,
    };
    let transcript = match runnable(&mut tx, &row).await {
        Ok(transcript) => transcript,
        Err(_) if recordings > 0 => {
            // Nothing to rerun: the retry was for the recordings.
            tx.commit().await.map_err(|e| unavailable(e.into()))?;
            return Ok(RunStart {
                meeting_id: row.id,
                generation: row.processing_generation,
                started: false,
            });
        }
        Err(e) => return Err(e),
    };
    let generation = row.processing_generation + 1;
    let from = if stage == "insights" {
        None
    } else {
        // The later stages read the answer of their generation: carry the last good one over.
        let copied = sqlx::query(
            "INSERT INTO meetings.insight_run (id, meeting_id, transcript_id, generation, pass, \
               prompt_version, model, ai_call_id, status, error_code, input_tokens, output_tokens, \
               started_at, finished_at, output, stats, applied_at) \
             SELECT gen_random_uuid(), meeting_id, transcript_id, $3, pass, prompt_version, model, \
               ai_call_id, status, error_code, input_tokens, output_tokens, started_at, \
               finished_at, output, stats, applied_at \
             FROM meetings.insight_run WHERE meeting_id = $1 AND transcript_id = $2 \
               AND pass = 'insights' AND status = 'succeeded' AND output IS NOT NULL \
             ORDER BY started_at DESC, id DESC LIMIT 1",
        )
        .bind(row.id)
        .bind(transcript)
        .bind(generation)
        .execute(&mut *tx)
        .await
        .map_err(|e| unavailable(e.into()))?;
        if copied.rows_affected() == 0 {
            return Err(MeetingsError::Conflict(
                "There is no earlier answer to build on; retry from insights.".into(),
            ));
        }
        Some(stage)
    };
    let started = meeting::begin_run(deps, &mut tx, cx, &row, transcript, "retry", None, from)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(|e| unavailable(e.into()))?;
    Ok(RunStart {
        meeting_id: row.id,
        generation: started,
        started: true,
    })
}
