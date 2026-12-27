//! Writing the module's events (plan D20): one outbox row in the caller's transaction. Revenue has
//! no graph entities, so a subject is an external reference `revenue:<kind>-<key>` with the row's
//! id; every event is for readers of the `revenue` data class.

use std::collections::HashMap;

use serde::Serialize;
use uuid::Uuid;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Events, Subject};
use wrapt_revenue_api::RevenueError;

use crate::service::unavailable;

/// The subject of an event about a source, build or other row.
fn subject(kind: &str, key: &str, id: Uuid) -> Result<Subject, RevenueError> {
    let reference = ExternalRef::new("revenue", &format!("{kind}-{key}")).map_err(unavailable)?;
    Ok(Subject {
        reference: Ref::External(reference),
        id,
        version: None,
    })
}

/// Emits `event_type` about the row `kind`/`key` (`id`) in `tx`.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the type is not registered or the write fails.
pub(crate) async fn emit(
    events: &Events,
    tx: &mut Tx,
    event_type: &str,
    kind: &str,
    key: &str,
    id: Uuid,
    payload: &impl Serialize,
) -> Result<(), RevenueError> {
    // ADR-0112 decision 14: an event about a source carries the source's project. Events with no
    // source (builds, methodology) are workspace-level and stay unstamped.
    let source_id = serde_json::to_value(payload)
        .ok()
        .and_then(|v| {
            v.get("source_id")
                .and_then(|s| s.as_str().map(str::to_owned))
        })
        .and_then(|s| s.parse::<Uuid>().ok());
    let project = match source_id {
        Some(source) => crate::service::Service::source_project(tx, source).await?,
        None => None,
    };
    let acl = AclSnapshot::org()
        .with_classes(DataClassSet::from_iter([DataClass::Revenue]))
        .in_project(project);
    let draft =
        EventDraft::new(event_type, subject(kind, key, id)?, payload, acl).map_err(unavailable)?;
    events.emit(tx, draft).await.map_err(unavailable)?;
    Ok(())
}

/// One event of a batch for [`emit_many`].
pub(crate) struct Pending {
    event_type: &'static str,
    kind: &'static str,
    key: String,
    id: Uuid,
    payload: serde_json::Value,
}

impl Pending {
    /// An event `event_type` about the row `kind`/`key` (`id`), as for [`emit`].
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the payload does not serialize.
    pub(crate) fn new(
        event_type: &'static str,
        kind: &'static str,
        key: &str,
        id: Uuid,
        payload: &impl Serialize,
    ) -> Result<Self, RevenueError> {
        Ok(Self {
            event_type,
            kind,
            key: key.to_owned(),
            id,
            payload: serde_json::to_value(payload).map_err(unavailable)?,
        })
    }

    fn source_id(&self) -> Option<Uuid> {
        self.payload
            .get("source_id")
            .and_then(|s| s.as_str())
            .and_then(|s| s.parse::<Uuid>().ok())
    }
}

/// Emits `items` in order in `tx` with one project lookup (`WHERE id = ANY($1)`, the set form of
/// `Service::source_project`) and one outbox insert, whatever the number of events and sources.
/// Rows, order and payloads are those of [`emit`] called per item.
///
/// # Errors
/// [`RevenueError::Unavailable`] when a type is not registered or a write fails.
pub(crate) async fn emit_many(
    events: &Events,
    tx: &mut Tx,
    items: Vec<Pending>,
) -> Result<(), RevenueError> {
    if items.is_empty() {
        return Ok(());
    }
    let mut sources: Vec<Uuid> = items.iter().filter_map(Pending::source_id).collect();
    sources.sort_unstable();
    sources.dedup();
    let mut projects: HashMap<Uuid, Option<Uuid>> = HashMap::new();
    if !sources.is_empty() {
        let rows: Vec<(Uuid, Option<Uuid>)> =
            sqlx::query_as("SELECT id, project_id FROM revenue.source WHERE id = ANY($1)")
                .bind(&sources)
                .fetch_all(&mut **tx)
                .await
                .map_err(unavailable)?;
        projects.extend(rows);
    }
    let mut drafts = Vec::with_capacity(items.len());
    for item in items {
        // ADR-0112 decision 14, as in `emit`: an event about a source carries its project.
        let project = item
            .source_id()
            .and_then(|s| projects.get(&s).copied().flatten());
        let acl = AclSnapshot::org()
            .with_classes(DataClassSet::from_iter([DataClass::Revenue]))
            .in_project(project);
        drafts.push(
            EventDraft::new(
                item.event_type,
                subject(item.kind, &item.key, item.id)?,
                &item.payload,
                acl,
            )
            .map_err(unavailable)?,
        );
    }
    events.emit_many(tx, drafts).await.map_err(unavailable)?;
    Ok(())
}
