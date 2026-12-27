//! `links_sync` (plan D9): each mention that resolves and is visible to the meeting's audience
//! becomes a `discussed_in` link (entity to meeting) written by the system; mentions a
//! regeneration no longer supports lose their links. Both directions are idempotent.

use std::collections::BTreeSet;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_graph::{Access, LinkKey, LinkSource, NewLink};
use wrapt_jobs::{Next, StepError};

use super::facts::resolve_refs;
use super::{Cx, Gate, fail, gate, guard, stop_private};
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::meeting;

const KIND: &str = "discussed_in";

pub(crate) async fn run(deps: &MeetingsDeps, cx: &mut Cx) -> Result<Next, StepError> {
    let data = cx.data().clone();
    let ctx = cx.ctx().clone();
    match gate(deps, &ctx, &data).await? {
        Gate::Stale => return Ok(Next::Complete),
        Gate::Private => return stop_private(cx).await,
        Gate::Go(_) => {}
    }
    if let Some(next) = guard(cx, &ctx, &data).await? {
        return Ok(next);
    }
    let tx = cx.tx().await?;
    sync(deps, tx, data.meeting_id).await.map_err(fail)?;
    Ok(Next::Goto("tasks_suggest"))
}

async fn sync(deps: &MeetingsDeps, tx: &mut Tx, meeting_id: Uuid) -> Result<(), Failure> {
    let row = meeting::load(tx, meeting_id, true).await?;
    let acl = meeting::acl_from_db(tx, &row).await?;
    let mentions: Vec<(Uuid, String, bool, bool)> = sqlx::query_as(
        "SELECT entity_id, ref, current, linked FROM meetings.mention WHERE meeting_id = $1 \
         ORDER BY ref",
    )
    .bind(meeting_id)
    .fetch_all(&mut **tx)
    .await?;
    let wanted: BTreeSet<String> = mentions
        .iter()
        .filter(|(_, _, current, _)| *current)
        .map(|(_, r, _, _)| r.clone())
        .collect();
    let visible = resolve_refs(deps, tx, meeting_id, &acl, &wanted).await?;
    for (entity, r, current, linked) in mentions {
        let usable = current && visible.get(&r).is_some_and(|v| v.id == entity);
        if usable {
            deps.graph
                .link(
                    tx,
                    Access::System,
                    NewLink {
                        from: entity,
                        to: meeting_id,
                        kind: KIND.to_owned(),
                        source: LinkSource::System,
                        anchor: None,
                    },
                )
                .await?;
            sqlx::query("UPDATE meetings.mention SET linked = true WHERE meeting_id = $1 AND entity_id = $2")
                .bind(meeting_id)
                .bind(entity)
                .execute(&mut **tx)
                .await?;
        } else if linked || !current {
            deps.graph
                .unlink(
                    tx,
                    Access::System,
                    LinkKey {
                        from: entity,
                        to: meeting_id,
                        kind: KIND.to_owned(),
                        source: LinkSource::System,
                        anchor: None,
                    },
                )
                .await?;
            if current {
                sqlx::query("UPDATE meetings.mention SET linked = false WHERE meeting_id = $1 AND entity_id = $2")
                    .bind(meeting_id)
                    .bind(entity)
                    .execute(&mut **tx)
                    .await?;
            } else {
                sqlx::query(
                    "DELETE FROM meetings.mention WHERE meeting_id = $1 AND entity_id = $2",
                )
                .bind(meeting_id)
                .bind(entity)
                .execute(&mut **tx)
                .await?;
            }
        }
    }
    Ok(())
}
