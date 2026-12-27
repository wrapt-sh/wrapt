//! `product.annotation.created` (plan DT6 D2, C13): emitted in the creating transaction. The
//! subject is the external reference `annotation:<id>`; the ACL is the organisation. A change
//! whose source task is not visible to the whole organisation travels as a placeholder.

use wrapt_analytics_api::events::{ANNOTATION_CREATED, AnnotationCreatedV1};
use wrapt_analytics_api::{ANNOTATION_NAMESPACE, AnalyticsError, RESTRICTED_LABEL};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Events, Subject};

use super::store::AnnotationRow;
use crate::service::unavailable;

/// The payload of the created event for `row`.
pub(crate) fn created_payload(row: &AnnotationRow, restricted: bool) -> AnnotationCreatedV1 {
    AnnotationCreatedV1 {
        id: row.id.to_string(),
        namespace: row.namespace.clone(),
        kind: row.kind,
        at: row.at.to_string(),
        ends_at: row.ends_at.map(|t| t.to_string()),
        reference: if restricted {
            None
        } else {
            row.reference.clone()
        },
        label: if restricted {
            RESTRICTED_LABEL.to_owned()
        } else {
            row.label.clone()
        },
        source: row.source,
        origin: row.origin,
        restricted,
    }
}

/// The subject of an annotation event.
pub(crate) fn subject(row: &AnnotationRow) -> Result<Subject, AnalyticsError> {
    let external =
        ExternalRef::new(ANNOTATION_NAMESPACE, &row.id.to_string()).map_err(unavailable)?;
    Ok(Subject {
        reference: Ref::External(external),
        id: row.id,
        version: None,
    })
}

/// Emits `product.annotation.created` in `tx`.
pub(crate) async fn emit_created(
    events: &Events,
    tx: &mut Tx,
    row: &AnnotationRow,
    restricted: bool,
) -> Result<(), AnalyticsError> {
    let draft = EventDraft::new(
        ANNOTATION_CREATED,
        subject(row)?,
        &created_payload(row, restricted),
        AclSnapshot::org(),
    )
    .map_err(unavailable)?
    .in_project(row.project_id);
    events.emit(tx, draft).await.map_err(unavailable)?;
    Ok(())
}

/// The payload of `product.impact.computed` (plan DT6 D2): no estimate, interval or label. For a
/// restricted source the metric fields are absent.
pub(crate) fn impact_payload(
    annotation_id: uuid::Uuid,
    metric_key: &str,
    metric_version: u32,
    status: wrapt_analytics_api::ImpactStatus,
    is_final: bool,
    restricted: bool,
) -> wrapt_analytics_api::events::ImpactComputedV1 {
    wrapt_analytics_api::events::ImpactComputedV1 {
        annotation_id: annotation_id.to_string(),
        metric_key: (!restricted).then(|| metric_key.to_owned()),
        metric_version: (!restricted).then_some(metric_version),
        status,
        is_final,
        restricted,
    }
}

/// Emits `product.impact.computed` in `tx`, about the annotation `row`.
pub(crate) async fn emit_impact(
    events: &Events,
    tx: &mut Tx,
    row: &AnnotationRow,
    payload: &wrapt_analytics_api::events::ImpactComputedV1,
) -> Result<(), AnalyticsError> {
    let draft = EventDraft::new(
        wrapt_analytics_api::events::IMPACT_COMPUTED,
        subject(row)?,
        payload,
        AclSnapshot::org(),
    )
    .map_err(unavailable)?
    .in_project(row.project_id);
    events.emit(tx, draft).await.map_err(unavailable)?;
    Ok(())
}
