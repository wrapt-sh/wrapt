//! The ACL of a board and its mirrors (ADR-0101 section 1): `acl_principals` on the row, the
//! `graph.entity` row and the ACL snapshot of every event are computed from the same facts and
//! written in the same transaction as the change.

use uuid::Uuid;
use wrapt_boards_api::{BoardSharedV1, BoardVisibility, MemberAccess};
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject, Visibility};
use wrapt_graph::Acl;

use crate::events::BOARD_SHARED;
use crate::repo::{self, BoardRow, MemberRow};
use crate::service::{Failure, Service, unavailable};

/// The ACL principals of a board: the owner and every member row, sorted and distinct.
pub(crate) fn acl_principals(owner: Uuid, members: &[MemberRow]) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = std::iter::once(owner)
        .chain(members.iter().map(|m| m.principal))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The data classes of a board as a set (none, or the one class the owner set).
pub(crate) fn class_set(row: &BoardRow) -> DataClassSet {
    row.data_class
        .as_deref()
        .and_then(|c| c.parse::<DataClass>().ok())
        .into_iter()
        .collect()
}

/// The graph entity's ACL.
pub(crate) fn graph_acl(row: &BoardRow) -> Acl {
    Acl {
        visibility: row.authz_visibility(),
        principals: row.acl_principals.clone(),
        data_class: class_set(row).iter().next(),
    }
}

/// The snapshot every event of the board carries.
pub(crate) fn snapshot(row: &BoardRow) -> AclSnapshot {
    AclSnapshot {
        // A board the backfill has not reached has none: it is read as the first project.
        project_id: row.project_id,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        visibility: match row.visibility {
            BoardVisibility::Org => Visibility::Org,
            BoardVisibility::Restricted => Visibility::Restricted,
        },
        principals: row.acl_principals.clone(),
        data_class: None,
        data_classes: Vec::new(),
    }
    .with_classes(class_set(row))
}

/// Emits `event_type` about `row` through `events` in `tx` (also used inside the document actor,
/// which has no [`Service`]).
pub(crate) async fn emit_in(
    events: &wrapt_events::Events,
    tx: &mut Tx,
    event_type: &str,
    row: &BoardRow,
    payload: &impl serde::Serialize,
    client_key: Option<&str>,
) -> Result<(), Failure> {
    let reference: Ref = row.key().parse().map_err(unavailable)?;
    let subject = Subject {
        reference,
        id: row.id,
        version: Some(row.version),
    };
    let mut draft =
        EventDraft::new(event_type, subject, payload, snapshot(row)).map_err(unavailable)?;
    if let Some(key) = client_key {
        draft = draft.client_key(key);
    }
    events.emit(tx, draft).await?;
    Ok(())
}

impl Service {
    /// Mirrors the row's visibility, principals and class set to its graph entity.
    pub(crate) async fn sync_graph_acl(&self, tx: &mut Tx, row: &BoardRow) -> Result<(), Failure> {
        self.deps
            .graph
            .set_acl(tx, row.id, &graph_acl(row), class_set(row))
            .await?;
        Ok(())
    }

    /// Emits `event_type` about `row` (its version is the one after the change) in `tx`.
    pub(crate) async fn emit(
        &self,
        tx: &mut Tx,
        event_type: &str,
        row: &BoardRow,
        payload: &impl serde::Serialize,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        emit_in(&self.deps.events, tx, event_type, row, payload, client_key).await
    }

    /// The access state change: mirrors the ACL to the graph, tells the collaboration leaders
    /// and writes `boards.board.shared`, all in `tx`.
    pub(crate) async fn publish_acl(
        &self,
        tx: &mut Tx,
        row: &BoardRow,
        reason: &str,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        self.publish_acl_for(tx, row, reason, None, client_key)
            .await
    }

    /// [`Self::publish_acl`] for a change that is about one member.
    pub(crate) async fn publish_acl_for(
        &self,
        tx: &mut Tx,
        row: &BoardRow,
        reason: &str,
        member: Option<Uuid>,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        self.sync_graph_acl(tx, row).await?;
        repo::notify_access(tx, row.id).await?;
        let members = repo::members(tx, row.id)
            .await?
            .into_iter()
            .map(|m| MemberAccess {
                principal: m.principal,
                role: m.role,
            })
            .collect();
        let payload = BoardSharedV1 {
            reason: reason.to_owned(),
            visibility: row.visibility,
            org_role: row.org_role,
            data_class: row.data_class.clone(),
            members,
            member,
        };
        self.emit(tx, BOARD_SHARED, row, &payload, client_key).await
    }
}
