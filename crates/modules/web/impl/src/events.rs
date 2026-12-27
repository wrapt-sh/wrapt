//! The web domain events (plan DT5 D2): `web.goal.created|updated|archived`, written in the
//! changing transaction.

use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};
use wrapt_web_api::events::{
    COMPANY_BUYING_SIGNAL, COMPANY_VISITED, CompanyBuyingSignalV1, CompanyVisitedV1, GOAL_ARCHIVED,
    GOAL_CREATED, GOAL_UPDATED, GoalEventV1, TRACKING_ANOMALY_DETECTED, TrackingAnomalyV1,
    VISITOR_IDENTIFIED, VisitorIdentifiedV1,
};
use wrapt_web_api::{Goal, GoalDefinition, MODULE, WebError};

use crate::SCHEMA;
use crate::service::unavailable;

/// Registers the module's events. Pass to `AppBuilder::events`.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(GOAL_CREATED).version::<GoalEventV1>(1),
            EventSpec::new(GOAL_UPDATED).version::<GoalEventV1>(1),
            EventSpec::new(GOAL_ARCHIVED).version::<GoalEventV1>(1),
            EventSpec::new(TRACKING_ANOMALY_DETECTED).version::<TrackingAnomalyV1>(1),
            EventSpec::new(VISITOR_IDENTIFIED).version::<VisitorIdentifiedV1>(1),
            EventSpec::new(COMPANY_VISITED).version::<CompanyVisitedV1>(1),
            EventSpec::new(COMPANY_BUYING_SIGNAL).version::<CompanyBuyingSignalV1>(1),
        ],
        describer: None,
    }
}

/// Writes a goal event for `goal` (as it is after the change).
pub(crate) async fn emit_goal(
    events: &Events,
    tx: &mut Tx,
    event_type: &str,
    property: &str,
    project: Option<Uuid>,
    id: Uuid,
    goal: &Goal,
) -> Result<(), WebError> {
    let (definition, virtual_event) = match &goal.definition {
        GoalDefinition::VirtualEvent(v) => (None, Some(v.virtual_event.clone())),
        other => (
            Some(serde_json::to_value(other).map_err(unavailable)?),
            None,
        ),
    };
    let payload = GoalEventV1 {
        property: property.to_owned(),
        slug: goal.slug.clone(),
        name: goal.name.clone(),
        kind: goal.kind.as_str().to_owned(),
        definition,
        virtual_event,
        version: goal.version.get(),
    };
    let reference = ExternalRef::new(MODULE, &format!("goal:{property}:{}", goal.slug))
        .map(Ref::External)
        .map_err(unavailable)?;
    let subject = Subject {
        reference,
        id,
        version: Some(Version::try_from(goal.version.get()).map_err(unavailable)?),
    };
    // ADR-0112 decision 14: the event carries the property's project, so only that project's
    // members are delivered it and it is read back in its activity.
    let draft = EventDraft::new(event_type, subject, &payload, AclSnapshot::org())
        .map_err(unavailable)?
        .in_project(project);
    events.emit(tx, draft).await.map_err(unavailable)?;
    Ok(())
}
