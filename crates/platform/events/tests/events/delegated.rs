//! Events emitted inside a delegated scope belong to the foundation (ADR-0126, section 2;
//! ADR-0006). Needs `WRAPT_TEST_DATABASE_URL`.
//!
//! `fx_widgets` plays the foundation (it owns `widgets.widget.created`) and `fx_gadgets` the
//! dependent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::Value;
use sqlx::Row;
use support::{GADGETS, WIDGET_CREATED, WIDGETS, ctx, fixture_events, widget_draft};
use uuid::Uuid;
use wrapt_db::{Delegation, Tx};
use wrapt_events::{EventId, EventsError};
use wrapt_testkit::TestDb;

#[tokio::test]
async fn event_emit_in_scope_is_foundations() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let cx = ctx();
    let delegation = Delegation::issue("fxgadgets", [GADGETS], WIDGETS);
    let mut tx = Tx::begin(test.db(), GADGETS, &cx).await.unwrap();

    // Outside the scope the dependent does not own the foundation's event type.
    let err = events.emit(&mut tx, widget_draft()).await.unwrap_err();
    assert!(
        matches!(&err, EventsError::NotOwner { event_type, schema }
            if event_type == WIDGET_CREATED && schema == "fx_gadgets"),
        "{err}"
    );

    // Inside it the event is accepted, as the foundation's.
    let id: EventId = tx
        .delegated(&delegation, async |tx: &mut Tx| -> Result<_, EventsError> {
            events.emit(tx, widget_draft()).await
        })
        .await
        .unwrap();

    // And outside again it is refused as before.
    let err = events.emit(&mut tx, widget_draft()).await.unwrap_err();
    assert!(matches!(err, EventsError::NotOwner { .. }), "{err}");
    tx.commit().await.unwrap();

    // One row: the foundation's module and type, the caller's actor and correlation id.
    let rows = sqlx::query("SELECT id, type, module, actor, correlation_id FROM events.outbox")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.get::<Uuid, _>("id"), id.as_uuid());
    assert_eq!(r.get::<String, _>("type"), WIDGET_CREATED);
    assert_eq!(r.get::<String, _>("module"), "widgets");
    assert_eq!(
        r.get::<Value, _>("actor"),
        serde_json::to_value(cx.actor()).unwrap()
    );
    assert_eq!(
        r.get::<Uuid, _>("correlation_id"),
        cx.correlation_id().as_uuid()
    );
}
