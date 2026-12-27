//! Manual and test runs (LOOP-FR-07, LOOP-FR-11): who may start one, which version it runs, and
//! the admission under the system's context (D4).

use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_loops_api::{
    LoopStatus, LoopsError, PauseCause, Run, RunLoop, RunMode, RunVersion, TriggerKind,
};

use super::admit::{NewAdmission, admit};
use super::read::{content_visible, run_dto};
use crate::SCHEMA;
use crate::repo::{self, parse_key};
use crate::service::{Service, is_run_agent, require_row, unavailable};

fn digest(text: &str) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut acc, b| {
            let _ = write!(acc, "{b:02x}");
            acc
        })
}

pub(crate) async fn start_run(
    svc: &Service,
    cx: &Ctx,
    key: &str,
    input: RunLoop,
    request_key: Option<&str>,
) -> Result<Run, LoopsError> {
    svc.enabled(cx)?;
    let which = parse_key(key).ok_or(LoopsError::NotFound)?;
    let system = Ctx::system("loops", svc.deps.clock.clone());
    let mut tx = wrapt_db::Tx::begin(&svc.deps.db, SCHEMA, &system)
        .await
        .map_err(unavailable)?;
    // The loop first: a loop the caller cannot read is 404 whatever else is wrong.
    let row = repo::lock(&mut tx, cx.principal(), which).await?;
    require_row(cx.principal(), Action::Read, &row)?;
    if is_run_agent(cx) {
        return Err(LoopsError::Forbidden);
    }
    require_row(cx.principal(), Action::Write, &row)?;
    if input.mode == RunMode::Normal {
        // A normal run is the owner's (or an admin's) decision (LOOP-FR-11).
        Service::require_owner_or_admin(cx, &row)?;
        if input.version == RunVersion::Draft {
            return Err(LoopsError::Invalid(vec![wrapt_core::FieldError::new(
                "/version",
                "draft_is_for_tests",
                "Only a test run can use the draft.",
            )]));
        }
    }
    let status = row.status()?;
    match status {
        LoopStatus::Archived | LoopStatus::Draft if input.mode == RunMode::Normal => {
            return Err(LoopsError::LoopNotActive(status.to_string()));
        }
        LoopStatus::Archived => return Err(LoopsError::LoopNotActive(status.to_string())),
        _ => {}
    }
    if status == LoopStatus::Paused {
        match row.pause_cause()? {
            Some(PauseCause::Frozen) => return Err(LoopsError::LoopNotActive("frozen".to_owned())),
            Some(PauseCause::Moving) => return Err(LoopsError::LoopNotActive("moving".to_owned())),
            _ => {}
        }
    }

    let version_id = match input.version {
        RunVersion::Current => row
            .current_version_id
            .ok_or_else(|| LoopsError::Conflict("the loop has no published version".to_owned()))?,
        RunVersion::Draft => row
            .draft_version_id
            .ok_or_else(|| LoopsError::Conflict("the loop has no draft".to_owned()))?,
    };
    let version = repo::version_by_id(&mut tx, version_id).await?;
    let triggers = repo::triggers_of(&mut tx, version.id).await?;
    let resolved = version.resolved(&triggers)?;
    if let Some(reason) = svc.unavailable_reason(&resolved) {
        return Err(LoopsError::ClassUnavailable(reason));
    }

    let requested_by = cx.actor().user_id().as_uuid();
    let run = admit(
        &svc.deps,
        &mut tx,
        &system,
        &row,
        &version,
        NewAdmission {
            mode: input.mode,
            trigger_kind: TriggerKind::Manual,
            trigger_key: match request_key {
                // A caller-chosen key makes the run idempotent: a replay finds the first run by
                // its trigger key (`admit`). The key is scoped to the requesting user.
                Some(request_key) => format!("manual:{requested_by}:{}", digest(request_key)),
                None => format!("manual:{}", Uuid::now_v7()),
            },
            requested_by: Some(requested_by),
            trigger_context: None,
        },
    )
    .await?;
    tx.commit().await.map_err(unavailable)?;
    let content = content_visible(cx.principal(), &run);
    Ok(run_dto(&run, &row.key(), content))
}
