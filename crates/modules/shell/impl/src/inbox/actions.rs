//! The actions on items: done, snooze, unread, seen and their guarded lifecycle inverses.
//! Every action locks the items it changes together with the read rule (`read::lock_visible`),
//! so an item the caller cannot see is `404` and a concurrent change cannot slip in between the
//! check and the write.

use jiff::SignedDuration;
use uuid::Uuid;
use wrapt_authz::{Action, Decision, Resource, Visibility, check_batch, decide};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_shell_api::events::{
    INBOX_ITEM_DONE, INBOX_ITEM_REOPENED, INBOX_ITEM_SNOOZED, InboxItemDoneV1, InboxItemReopenedV1,
    InboxItemSnoozedV1,
};
use wrapt_shell_api::{InboxItemId, ItemState, ShellError};

use super::model::{ItemRow, ListRow, internal};
use super::{read, repo};
use crate::ShellDeps;
use crate::events::{ItemFacts, emit_item_event};

/// The most items one request changes.
pub(crate) const MAX_BATCH: usize = 200;
/// The longest snooze, in days.
pub(crate) const MAX_SNOOZE_DAYS: i64 = 90;

/// What to do to the items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change<'a> {
    Done,
    Snooze { until: Timestamp },
    Unread,
    Seen,
    Reopen { expected: &'a [(Uuid, i64)] },
    Unsnooze { expected: &'a [(Uuid, i64)] },
}

impl<'a> Change<'a> {
    fn expected(self) -> Option<&'a [(Uuid, i64)]> {
        match self {
            Self::Reopen { expected } | Self::Unsnooze { expected } => Some(expected),
            _ => None,
        }
    }
}

/// All requested views, plus precisely the lifecycle changes made by this transaction.
pub(crate) struct ChangedItems {
    pub items: Vec<ListRow>,
    pub changed: Vec<Uuid>,
}

/// Conflict details stay inside the implementation: the public shell error and HTTP problem
/// code remain `version_conflict`. The locked, freshly visible views let HTTP present `current`
/// without a racy second transaction or exposing storage history.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ChangeError {
    #[error(transparent)]
    Shell(#[from] ShellError),
    #[error("version conflict")]
    VersionConflict {
        stale: Vec<usize>,
        current: Vec<ListRow>,
    },
}

/// The caller's write access to the inbox item `id`, by the platform rule: `NotFound` when the
/// token cannot even read the inbox, `Forbidden` when it can read but not write.
fn authorize(cx: &Ctx, id: Uuid) -> Result<(), ShellError> {
    let acl = [cx.principal().user_id.as_uuid()];
    let resource = Resource {
        id,
        module: "inbox",
        visibility: Visibility::Restricted,
        acl_principals: &acl,
        data_class: None,
    };
    match decide(cx.principal(), Action::Write, &resource) {
        Decision::Allow => crate::access::require_direct_write(cx.principal(), "inbox"),
        Decision::NotFound => Err(ShellError::NotFound),
        Decision::Forbidden(_) => Err(ShellError::Forbidden),
    }
}

fn validate_until(cx: &Ctx, until: Timestamp) -> Result<(), ShellError> {
    let now = cx.now();
    let latest = now
        .as_jiff()
        .checked_add(SignedDuration::from_hours(24 * MAX_SNOOZE_DAYS))
        .map(Timestamp::from_jiff)
        .map_err(internal)?;
    if until <= now {
        return Err(ShellError::Invalid(
            "`until` must be in the future".to_owned(),
        ));
    }
    if until > latest {
        return Err(ShellError::Invalid(format!(
            "`until` must be within {MAX_SNOOZE_DAYS} days"
        )));
    }
    Ok(())
}

/// Applies `change` to the items `ids` and the open and snoozed members of `group_keys`; returns
/// the requested items as the caller sees them and which lifecycles this request changed.
pub(crate) async fn apply(
    deps: &ShellDeps,
    cx: &Ctx,
    ids: &[Uuid],
    group_keys: &[String],
    change: Change<'_>,
) -> Result<ChangedItems, ChangeError> {
    if ids.is_empty() && group_keys.is_empty() {
        return Err(ShellError::Invalid("name at least one item or group".to_owned()).into());
    }
    if let Change::Snooze { until } = change {
        validate_until(cx, until)?;
    }
    let principal = cx.principal();
    read::require_read(principal)?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let mut targets: Vec<Uuid> = ids.to_vec();
    if !group_keys.is_empty() {
        let members = read::group_members(&mut tx, principal, group_keys).await?;
        for key in group_keys {
            if !members.iter().any(|(k, _)| k == key) {
                return Err(ShellError::NotFound.into());
            }
        }
        targets.extend(members.into_iter().map(|(_, id)| id));
    }
    targets.sort_unstable();
    targets.dedup();
    if targets.len() > MAX_BATCH {
        return Err(ShellError::Invalid(format!(
            "a request changes at most {MAX_BATCH} items; this one names {}",
            targets.len()
        ))
        .into());
    }
    check_batch(principal, targets.len()).map_err(|_| ShellError::Forbidden)?;
    let rows = read::lock_visible(&mut tx, principal, &targets).await?;
    if rows.len() != targets.len() {
        return Err(ShellError::NotFound.into());
    }
    for row in &rows {
        authorize(cx, row.id)?;
    }
    if let Some(expected) = change.expected() {
        let stale: Vec<usize> = expected
            .iter()
            .enumerate()
            .filter_map(|(i, (id, version))| {
                rows.iter()
                    .find(|r| r.id == *id)
                    .filter(|row| row.version != *version)
                    .map(|_| i)
            })
            .collect();
        if !stale.is_empty() {
            let current = read::views(&mut tx, principal, &targets).await?;
            // Visibility can narrow while acquiring the item locks. A conflict's body must
            // satisfy the same fresh read rule as any response.
            if current.len() != targets.len() {
                return Err(ShellError::NotFound.into());
            }
            tx.rollback().await.map_err(internal)?;
            return Err(ChangeError::VersionConflict { stale, current });
        }
    }
    let now = cx.now();
    let mut changed = Vec::new();
    for row in &rows {
        match change_one(deps, &mut tx, row, change, now).await {
            Ok(true) => changed.push(row.id),
            Ok(false) => {}
            Err(error) => {
                // Includes an aborted restore UPDATE after a concurrent dedupe insert.
                // Nothing from an earlier batch member, including its event, may survive.
                tx.rollback().await.map_err(internal)?;
                return Err(error.into());
            }
        }
    }
    let views = read::views(&mut tx, principal, &targets).await?;
    tx.commit().await.map_err(internal)?;
    Ok(ChangedItems {
        items: views,
        changed,
    })
}

async fn change_one(
    deps: &ShellDeps,
    tx: &mut Tx,
    row: &ItemRow,
    change: Change<'_>,
    now: Timestamp,
) -> Result<bool, ShellError> {
    let state = row.state()?;
    let class = row.class()?;
    let recipient = UserId::from_uuid(row.recipient_id);
    let facts = ItemFacts {
        id: row.id,
        recipient,
        type_id: &row.type_id,
        class,
    };
    let id = InboxItemId::from_uuid(row.id);
    match change {
        Change::Done => {
            if matches!(state, ItemState::Done | ItemState::Resolved) {
                return Ok(false);
            }
            let allowed = row.overflow
                || deps
                    .registry
                    .spec(&row.type_id)
                    .is_none_or(|spec| spec.done_allowed);
            if !allowed {
                return Err(ShellError::Conflict(
                    "this kind of item is ended by what it is about, not by the user".to_owned(),
                ));
            }
            if repo::mark_done(tx, row.id, now)
                .await
                .map_err(internal)?
                .is_some()
            {
                emit_item_event(
                    &deps.events,
                    tx,
                    INBOX_ITEM_DONE,
                    &facts,
                    &InboxItemDoneV1 {
                        id,
                        recipient_id: recipient,
                        type_id: row.type_id.clone(),
                        class,
                    },
                )
                .await
                .map_err(internal)?;
                return Ok(true);
            }
        }
        Change::Snooze { until } => {
            if matches!(state, ItemState::Done | ItemState::Resolved) {
                return Err(ShellError::Conflict(
                    "a closed item cannot be snoozed".to_owned(),
                ));
            }
            if repo::mark_snoozed(tx, row.id, until, now)
                .await
                .map_err(internal)?
                .is_some()
            {
                emit_item_event(
                    &deps.events,
                    tx,
                    INBOX_ITEM_SNOOZED,
                    &facts,
                    &InboxItemSnoozedV1 {
                        id,
                        recipient_id: recipient,
                        type_id: row.type_id.clone(),
                        class,
                        until,
                    },
                )
                .await
                .map_err(internal)?;
                return Ok(true);
            }
        }
        Change::Unread => repo::clear_seen(tx, row.id, now).await.map_err(internal)?,
        Change::Seen => repo::set_seen(tx, row.id, now).await.map_err(internal)?,
        Change::Reopen { .. } | Change::Unsnooze { .. } => {
            if state == ItemState::Open {
                return Ok(false);
            }
            if !matches!(
                (change, state),
                (Change::Reopen { .. }, ItemState::Done)
                    | (Change::Unsnooze { .. }, ItemState::Snoozed)
            ) {
                return Err(ShellError::Conflict(
                    "this item's state cannot be restored by this action".to_owned(),
                ));
            }
            if state == ItemState::Done && repo::dedupe_holder(tx, row).await.map_err(internal)? {
                return Err(repo::replaced());
            }
            let until = row
                .prior_snoozed_until
                .filter(|until| row.prior_state.as_deref() == Some("snoozed") && *until > now);
            let to_state = if until.is_some() { "snoozed" } else { "open" };
            let seen_at = if row.prior_state.is_some() {
                row.prior_seen_at
            } else {
                row.seen_at
            };
            if repo::restore(tx, row.id, to_state, until, seen_at, now).await? {
                if let Some(until) = until {
                    emit_item_event(
                        &deps.events,
                        tx,
                        INBOX_ITEM_SNOOZED,
                        &facts,
                        &InboxItemSnoozedV1 {
                            id,
                            recipient_id: recipient,
                            type_id: row.type_id.clone(),
                            class,
                            until,
                        },
                    )
                    .await
                    .map_err(internal)?;
                } else {
                    emit_item_event(
                        &deps.events,
                        tx,
                        INBOX_ITEM_REOPENED,
                        &facts,
                        &InboxItemReopenedV1 {
                            id,
                            recipient_id: recipient,
                            type_id: row.type_id.clone(),
                            class,
                        },
                    )
                    .await
                    .map_err(internal)?;
                }
                return Ok(true);
            }
        }
    }
    Ok(false)
}
