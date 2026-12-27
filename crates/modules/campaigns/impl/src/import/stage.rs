//! Staging: a day item is written to `ad_stage_day` as it arrives; nothing in `ad_spend_day` or
//! `spend_entry` changes until the run's authoritative completion promotes it (plan D6). Items of
//! an account that is not `active` are dropped without storing; so are items of a run that is
//! unknown or no longer open.

use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_integrations_api::ads::{AdObjectKind, AdReportDayV1};

use super::repo;
use crate::service::Failure;

/// What became of a day item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Staged {
    Stored,
    Dropped,
}

/// Stages one day item of `project` (the project stamp of its event).
pub(crate) async fn stage_item(
    tx: &mut Tx,
    project: Uuid,
    item: &AdReportDayV1,
    now: Timestamp,
) -> Result<Staged, Failure> {
    if item.amount_minor < 0 || item.impressions < 0 || item.clicks < 0 {
        return Ok(Staged::Dropped);
    }
    let Some(account) =
        repo::account_by_platform(tx, project, &item.platform, &item.ad_account_id, false).await?
    else {
        return Ok(Staged::Dropped);
    };
    if account.status != "active" {
        return Ok(Staged::Dropped);
    }
    let Some(run) = repo::run_by_id(tx, item.run_id, false).await? else {
        return Ok(Staged::Dropped);
    };
    if run.ad_account_id != account.id || !matches!(run.status.as_str(), "requested" | "running") {
        return Ok(Staged::Dropped);
    }
    repo::mark_running(tx, run.id, now).await?;
    let kind = match item.object_kind {
        AdObjectKind::Campaign => "campaign",
        AdObjectKind::Adset => "adset",
    };
    let object = repo::upsert_object(
        tx,
        account.id,
        &item.object_id,
        kind,
        &item.object_name,
        item.parent_object_id.as_deref(),
        &item.utm_values,
        now,
    )
    .await?;
    repo::stage_day(
        tx,
        run.id,
        object.id,
        item.date,
        item.amount_minor,
        &item.currency,
        item.impressions,
        item.clicks,
        now,
    )
    .await?;
    Ok(Staged::Stored)
}
