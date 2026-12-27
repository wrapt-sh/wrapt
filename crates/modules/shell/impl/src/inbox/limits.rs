//! The hourly noise limit (plan D7): per recipient and type at most `rate_limit_per_hour`
//! items are created in a rolling hour. An occurrence over the limit creates no item; it is
//! folded into the newest open item of its group about the same subject, or else into the
//! recipient's single overflow item of the type. Counts are never stored: a list computes them
//! from the occurrences the caller can read (`read.rs`).

use jiff::SignedDuration;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_shell_api::{Lifecycle, PrimaryAction, ShellError};

use super::model::internal;
use super::repo::{self, NewItem};
use super::service::{Occurrence, Prepared, created};
use crate::ShellDeps;
use crate::mcp::inbox_types::{DECISION, FYI};

/// Count both notice kinds together, for this grant and UTC calendar day. The grant lock
/// serializes different request keys, recipients and types before any new notice is inserted.
async fn grant_limit_reached(
    tx: &mut Tx,
    occ: &Occurrence<'_>,
    type_id: &str,
) -> Result<bool, ShellError> {
    let wrapt_core::Actor::Agent { agent, .. } = occ.actor else {
        return Ok(false);
    };
    if type_id != FYI && type_id != DECISION {
        return Ok(false);
    }
    let grant = agent.grant_id.to_string();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("shell.inbox.notify:{grant}"))
        .execute(&mut **tx)
        .await
        .map_err(internal)?;
    let day =
        jiff::Timestamp::from_second(occ.now.as_jiff().as_second().div_euclid(86_400) * 86_400)
            .map(Timestamp::from_jiff)
            .map_err(internal)?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE type_id IN ('inbox.agent_fyi','inbox.agent_decision') AND NOT overflow AND actor->'agent'->>'grant_id'=$1 AND created_at >= $2")
        .bind(grant).bind(day).fetch_one(&mut **tx).await.map_err(internal)?;
    Ok(count >= 10)
}

/// The key of the overflow item of a type; reserved by the shell.
pub(crate) fn overflow_key(type_id: &str) -> String {
    format!("overflow:{type_id}")
}

fn an_hour_before(now: Timestamp) -> Timestamp {
    now.as_jiff()
        .checked_sub(SignedDuration::from_hours(1))
        .map_or(now, Timestamp::from_jiff)
}

/// `None` while the recipient is under the limit; otherwise the item the occurrence folds into.
pub(crate) async fn fold_target(
    deps: &ShellDeps,
    tx: &mut Tx,
    occ: &Occurrence<'_>,
    recipient: UserId,
    prep: &Prepared<'_>,
) -> Result<Option<Uuid>, ShellError> {
    let type_id = prep.spec.id;
    let grant_limited = grant_limit_reached(tx, occ, type_id).await?;
    let recent =
        repo::count_created_since(tx, recipient.as_uuid(), type_id, an_hour_before(occ.now))
            .await
            .map_err(internal)?;
    if !grant_limited && recent < i64::from(prep.spec.rate_limit_per_hour) {
        return Ok(None);
    }
    if let Some(target) = repo::fold_target(
        tx,
        recipient.as_uuid(),
        type_id,
        prep.subject_id,
        prep.group_key.as_deref(),
    )
    .await
    .map_err(internal)?
    {
        return Ok(Some(target));
    }
    let key = overflow_key(type_id);
    if let Some(existing) = repo::lock_by_dedupe(tx, recipient.as_uuid(), type_id, &key)
        .await
        .map_err(internal)?
    {
        return Ok(Some(existing));
    }
    let actor = serde_json::to_value(occ.actor).map_err(internal)?;
    let title = format!("More notifications: {type_id}");
    let item = NewItem {
        id: Uuid::now_v7(),
        recipient_id: recipient.as_uuid(),
        type_id,
        class: prep.spec.class.as_str(),
        severity: prep.spec.severity.as_str(),
        subject_ref: None,
        subject_id: None,
        source_ref: None,
        source_event_id: occ.source_event_id,
        actor: &actor,
        title: &title,
        body_md: "More notifications of this type arrived in the last hour.",
        group_key: None,
        dedupe_key: Some(&key),
        primary_action: PrimaryAction::Open.as_str(),
        // an overflow item only says "more": the user ends it, whatever the type's lifecycle
        lifecycle: Lifecycle::Event.as_str(),
        due_at: None,
        overflow: true,
        // an overflow item says "more" about a type, not about a project
        project_id: None,
        now: occ.now,
    };
    if let Some(id) = created(deps, tx, recipient, &prep.spec, &item).await? {
        return Ok(Some(id));
    }
    // a concurrent producer created the overflow item first
    repo::lock_by_dedupe(tx, recipient.as_uuid(), type_id, &key)
        .await
        .map_err(internal)?
        .map(Some)
        .ok_or_else(|| internal("the overflow conflict left no item"))
}
