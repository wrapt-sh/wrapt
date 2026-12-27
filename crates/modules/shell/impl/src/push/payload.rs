//! The Web Push payload (ADR-0116 D9): `{v, title, body, url, tag}`. The body is always generic.
//! The title is "Wrapt" unless the person chose `item`, and then it is the item's frozen
//! title, except for a subject with a restricted data class, where it is "An item in {Module}"
//! (the email path's rule, reused). The URL is only the `/r/<ref>` link. A recipient who cannot
//! read the item gets no push at all.

use serde::Serialize;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::ActorKind;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_db::Tx;
use wrapt_shell_api::ShellError;

use super::push_title_in;
use crate::email::freeze_title;
use crate::inbox::{ITEM_COLUMNS, ItemRow, internal, push_visible};
use crate::{SCHEMA, ShellDeps};

const GENERIC_TITLE: &str = "Wrapt";
const GENERIC_BODY: &str = "New activity in Wrapt";

/// What the service worker displays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushPayload {
    /// The payload version.
    pub v: u8,
    /// The notification title.
    pub title: String,
    /// The notification body, always generic.
    pub body: String,
    /// An absolute-path link on the app's own origin.
    pub url: String,
    /// Replaces an earlier notification for the same item.
    pub tag: String,
}

/// Whether a push goes out for an item, and what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayloadOutcome {
    /// Send this.
    Ready(PushPayload),
    /// Send nothing, for this reason: `gone`, `recipient_inactive`, `not_open`, `not_readable`.
    Skipped(&'static str),
}

/// The payload for `item_id` to `user`, checked against the item's current state, the person's
/// read rights (the Inbox read rule, as the email path uses it) and their title setting.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn payload_for(
    deps: &ShellDeps,
    user: UserId,
    item_id: Uuid,
) -> Result<PayloadOutcome, ShellError> {
    let Some(principal) = deps
        .identity
        .principal_for(user, PrincipalKind::Session)
        .await
        .map_err(internal)?
    else {
        return Ok(PayloadOutcome::Skipped("recipient_inactive"));
    };
    let cx = Ctx::system("shell.push", deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx).await.map_err(internal)?;
    let outcome = build(deps, &mut tx, &principal, user, item_id).await;
    tx.rollback().await.map_err(internal)?;
    outcome
}

async fn build(
    deps: &ShellDeps,
    tx: &mut Tx,
    principal: &wrapt_core::principal::Principal,
    user: UserId,
    item_id: Uuid,
) -> Result<PayloadOutcome, ShellError> {
    let item: Option<ItemRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ITEM_COLUMNS} FROM shell.inbox_item i WHERE i.id = $1"
    )))
    .bind(item_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    let Some(item) = item else {
        return Ok(PayloadOutcome::Skipped("gone"));
    };
    if item.state != "open" {
        return Ok(PayloadOutcome::Skipped("not_open"));
    }
    let mut qb = QueryBuilder::<Postgres>::new("SELECT i.id FROM shell.inbox_item i WHERE i.id = ");
    qb.push_bind(item_id);
    qb.push(" AND ");
    push_visible(&mut qb, principal)?;
    let visible: Option<(Uuid,)> = qb
        .build_query_as()
        .fetch_optional(&mut **tx)
        .await
        .map_err(internal)?;
    if visible.is_none() {
        return Ok(PayloadOutcome::Skipped("not_readable"));
    }
    let title = title_in(deps, tx, principal, user, &item).await?;
    let url = match &item.subject_ref {
        Some(r) => format!("/r/{r}"),
        None => "/inbox".to_owned(),
    };
    Ok(PayloadOutcome::Ready(PushPayload {
        v: 1,
        title,
        body: GENERIC_BODY.to_owned(),
        url,
        tag: item_id.to_string(),
    }))
}

/// The title the person's setting asks for: "Wrapt" unless they chose `item`, and then the
/// item's frozen title, or "An item in {Module}" when the subject carries any data class.
async fn title_in(
    deps: &ShellDeps,
    tx: &mut Tx,
    principal: &Principal,
    user: UserId,
    item: &ItemRow,
) -> Result<String, ShellError> {
    if push_title_in(tx, user).await? != "item" {
        return Ok(GENERIC_TITLE.to_owned());
    }
    let module = restricted_module(deps, tx, principal, item.subject_id).await?;
    Ok(freeze_title(&item.title, item.class()?, module.as_deref()).0)
}

/// The module of the item's subject when the subject carries any data class: the primary class or
/// any class of its set (ADR-0009 multi-class entities), looked up under `principal`.
async fn restricted_module(
    deps: &ShellDeps,
    tx: &mut Tx,
    principal: &Principal,
    subject: Option<Uuid>,
) -> Result<Option<String>, ShellError> {
    let Some(subject) = subject else {
        return Ok(None);
    };
    let acl = deps
        .graph
        .entity_acl(tx, principal, &[subject])
        .await
        .map_err(internal)?;
    Ok(acl
        .get(&subject)
        .filter(|e| e.acl.data_class.is_some() || !e.classes.is_empty())
        .map(|e| e.module.clone()))
}

/// The notification title of one of the caller's own Inbox items, for a client that shows its own
/// notifications (the desktop shell, ADR-0116 D9). The same title rule as the web push, with the
/// caller's own principal: the Inbox read scope (as the list route checks it), the item's
/// recipient and the subject's readability, so a narrower token never sees more than its own list
/// shows. `None` when the item does not exist or the caller cannot read it. No state changes.
///
/// # Errors
/// [`ShellError::Forbidden`] for an agent or a token without Inbox `read`;
/// [`ShellError::Internal`] for a storage failure.
pub(crate) async fn notification_title_for(
    deps: &ShellDeps,
    cx: &Ctx,
    item_id: Uuid,
) -> Result<Option<String>, ShellError> {
    let principal = cx.principal();
    if principal.kind == PrincipalKind::Agent
        || principal.agent.is_some()
        || principal.plugin_id.is_some()
        || cx.actor().kind() == ActorKind::Agent
    {
        return Err(ShellError::Forbidden);
    }
    crate::inbox::require_read(principal)?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(internal)?;
    let result = async {
        let item: Option<ItemRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {ITEM_COLUMNS} FROM shell.inbox_item i WHERE i.id = $1"
        )))
        .bind(item_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(internal)?;
        let Some(item) = item else {
            return Ok(None);
        };
        let mut qb =
            QueryBuilder::<Postgres>::new("SELECT i.id FROM shell.inbox_item i WHERE i.id = ");
        qb.push_bind(item_id);
        qb.push(" AND ");
        push_visible(&mut qb, principal)?;
        let visible: Option<(Uuid,)> = qb
            .build_query_as()
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal)?;
        if visible.is_none() {
            return Ok(None);
        }
        title_in(deps, &mut tx, principal, principal.user_id, &item)
            .await
            .map(Some)
    }
    .await;
    tx.rollback().await.map_err(internal)?;
    result
}
