//! Meetings storage helpers shared by the service, jobs and the registry source.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::HumanKey;
use wrapt_db::Tx;
use wrapt_graph::{Acl, Graph, GraphError, NewEntity};
use wrapt_meetings_api::{MeetingId, PREFIX};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

/// Where a meeting row came from (`meetings.meeting.created_from`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreatedFrom {
    /// A calendar event (G6).
    Calendar,
    /// A Granola note.
    Granola,
}

impl CreatedFrom {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Calendar => "calendar",
            Self::Granola => "granola",
        }
    }
}

/// The columns a meeting is created with; everything else takes the table defaults and is set by
/// later steps of the import (plan D3 to D11).
#[derive(Debug, Clone)]
pub struct NewMeeting {
    /// The title, 1 to 255 characters.
    pub title: String,
    /// Where the row came from.
    pub created_from: CreatedFrom,
    /// The Google event id, when known (identity key of plan D4).
    pub source_event_id: Option<String>,
    /// Who can see the meeting (plan D11).
    pub acl: Acl,
    /// The meeting's project (ADR-0112, PJ4). `None` stores the Default project, the home of
    /// every legacy row, so a caller that does not know projects writes what isolation off reads.
    pub project_id: Option<Uuid>,
}

/// Inserts a meeting and registers its graph entity in the caller's transaction, so the row and
/// its `M-n` key commit together. `cx` supplies the actor columns and the clock.
///
/// # Errors
/// [`GraphError`] when the title is not valid for the graph or a store call fails; a duplicate
/// live `source_event_id` is a database conflict.
pub async fn create_meeting(
    graph: &Graph,
    tx: &mut Tx,
    cx: &Ctx,
    input: NewMeeting,
) -> Result<(MeetingId, HumanKey), GraphError> {
    let id = Uuid::now_v7();
    let status = "awaiting_notes";
    let project = input.project_id.unwrap_or(DEFAULT_PROJECT_ID);
    let key = graph
        .register_entity_in_project(
            tx,
            NewEntity {
                id,
                prefix: PREFIX,
                title: input.title.clone(),
                chip_state: Some(status.to_owned()),
                acl: input.acl.clone(),
            },
            Some(project),
        )
        .await?;
    let number = i64::try_from(key.number()).map_err(|_| GraphError::Invalid("bad key".into()))?;
    let actor = cx.actor();
    let user = actor.user_id().as_uuid();
    let via = serde_json::to_value(actor).map_err(|e| GraphError::Invalid(e.to_string()))?;
    let now = cx.now();
    sqlx::query(
        "INSERT INTO meetings.meeting
         (id, number, visibility, acl_principals, data_class, title, source_event_id,
          created_from, status, created_at, updated_at, created_by, updated_by,
          created_via, updated_via, project_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10, $11, $11, $12, $12, $13)",
    )
    .bind(id)
    .bind(number)
    .bind(input.acl.visibility.as_str())
    .bind(&input.acl.principals)
    .bind(
        input
            .acl
            .data_class
            .map(wrapt_core::principal::DataClass::as_str),
    )
    .bind(&input.title)
    .bind(&input.source_event_id)
    .bind(input.created_from.as_str())
    .bind(status)
    .bind(now)
    .bind(user)
    .bind(via)
    .bind(project)
    .execute(&mut **tx)
    .await
    .map_err(GraphError::from)?;
    Ok((MeetingId::from_uuid(id), key))
}
