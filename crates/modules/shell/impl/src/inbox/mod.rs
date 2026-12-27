//! The Inbox (plan D4 to D8): service, consumer, job and the reads and actions behind the API.

mod actions;
mod consumer;
mod limits;
mod model;
mod project_backfill;
mod read;
mod repo;
mod service;
mod unsnooze;

pub(crate) use actions::{Change, ChangeError, ChangedItems};
pub use consumer::inbox_consumers;
pub(crate) use model::{ITEM_COLUMNS, ItemRow, ListRow};
pub use project_backfill::{
    BackfillBatch, InboxProjectBackfill, PROJECT_BACKFILL_KIND, project_backfill_job,
    project_backfill_schedule,
};
pub(crate) use read::{Counts, DigestRow, ReadError, Tab, digest_rows, push_visible, require_read};
pub use unsnooze::{unsnooze_job, unsnooze_schedule};

use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_shell_api::{InboxService, ShellError};

use crate::ShellDeps;
pub(crate) use model::internal;
pub(crate) use service::{raise_in, raise_known_in, resolve_in};

/// The [`InboxService`] other modules and agents call.
#[must_use]
pub fn inbox_service(deps: ShellDeps) -> Arc<dyn InboxService> {
    service::service(deps)
}

/// One page of `tab` for the caller.
pub(crate) async fn list_items(
    deps: &ShellDeps,
    cx: &Ctx,
    tab: Tab,
    cursor: Option<&str>,
    limit: u16,
) -> Result<(Vec<ListRow>, Option<String>), ReadError> {
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let page = read::list(&mut tx, cx.principal(), tab, cursor, limit).await?;
    tx.rollback().await.map_err(internal)?;
    Ok((page.rows, page.next_cursor))
}

/// The counts of the caller's tabs.
pub(crate) async fn count_items(deps: &ShellDeps, cx: &Ctx) -> Result<Counts, ShellError> {
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let counts = read::counts(&mut tx, cx.principal()).await?;
    tx.rollback().await.map_err(internal)?;
    Ok(counts)
}

/// Applies `change` to the named items and groups; returns their views and changed lifecycles.
pub(crate) async fn change_items(
    deps: &ShellDeps,
    cx: &Ctx,
    ids: &[Uuid],
    group_keys: &[String],
    change: Change<'_>,
) -> Result<ChangedItems, ChangeError> {
    actions::apply(deps, cx, ids, group_keys, change).await
}
