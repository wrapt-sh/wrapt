//! `loops.fire`: a cron trigger's occurrence becomes a run (ADR-0056, AG7 D2, D4). A fire that is
//! stale (the loop is no longer active, or the trigger is not on the published version any more)
//! does nothing; a duplicate fire of the same occurrence finds the run it already made.

use serde::Deserialize;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_loops_api::{LoopStatus, LoopsError, RunMode, TriggerKind};

use super::admit::{NewAdmission, admit};
use crate::repo::{self, Which};
use crate::service::unavailable;
use crate::{ENABLED, LoopsDeps, SCHEMA};

/// The arguments the schedule gives the job; `fire_at` is the occurrence instant (UTC).
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct FireArgs {
    pub(crate) trigger_id: Uuid,
    pub(crate) loop_id: Uuid,
    pub(crate) fire_at: Timestamp,
}

/// Does what a fire asks, in one transaction under the system's context.
pub(crate) async fn fire(deps: &LoopsDeps, cx: &Ctx, args: FireArgs) -> Result<(), LoopsError> {
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Ok(());
    }
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let row = match repo::lock(&mut tx, cx.principal(), Which::Id(args.loop_id)).await {
        Ok(row) => row,
        Err(LoopsError::NotFound) => return Ok(()),
        Err(other) => return Err(other),
    };
    if row.status != LoopStatus::Active.as_str() {
        return Ok(());
    }
    let Some(version_id) = row.current_version_id else {
        return Ok(());
    };
    let triggers = repo::triggers_of(&mut tx, version_id).await?;
    if !triggers
        .iter()
        .any(|t| t.id == args.trigger_id && t.kind == TriggerKind::Cron.as_str())
    {
        return Ok(());
    }
    let version = repo::version_by_id(&mut tx, version_id).await?;
    admit(
        deps,
        &mut tx,
        cx,
        &row,
        &version,
        NewAdmission {
            mode: RunMode::Normal,
            trigger_kind: TriggerKind::Cron,
            trigger_key: args.fire_at.to_string(),
            requested_by: None,
            trigger_context: None,
        },
    )
    .await?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}
