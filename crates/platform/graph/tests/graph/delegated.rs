//! Graph writes inside a delegated scope belong to the foundation (ADR-0126, section 2; ADR-0008).
//! Needs `WRAPT_TEST_DATABASE_URL`.
//!
//! `fx_widgets` plays the foundation (it owns the `WG` prefix) and `fx_gadgets` the dependent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query_as;
use support::write::{new_widget, widget};
use support::{GADGETS, WIDGETS, gadgets_tx, graph_db};
use uuid::Uuid;
use wrapt_db::{Delegation, Tx};
use wrapt_graph::{EntityMetaPatch, GraphError};

fn delegation() -> Delegation {
    Delegation::issue("fxgadgets", [GADGETS], WIDGETS)
}

fn retitle(title: &str) -> EntityMetaPatch {
    EntityMetaPatch {
        title: Some(title.to_owned()),
        ..Default::default()
    }
}

#[tokio::test]
async fn graph_write_in_scope_is_foundations() {
    let g = graph_db().await;
    let (existing, _) = widget(&g, "Existing").await;
    let created = new_widget("Created in scope");
    let created_id = created.id;
    let mut tx = gadgets_tx(&g, "alice").await;

    // Outside the scope the dependent's transaction owns no `WG` key and no widget.
    let err = g
        .graph
        .register_entity(&mut tx, new_widget("Refused"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    let err = g
        .graph
        .update_entity(&mut tx, existing, retitle("Refused"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");

    // Inside it, creating and updating under the foundation's prefix works, as the foundation.
    let key = tx
        .delegated(
            &delegation(),
            async |tx: &mut Tx| -> Result<_, GraphError> {
                // The scope is the foundation's, but the actor is the caller's (`register_entity`
                // needs one for the row's audit trail).
                assert!(tx.actor().is_some());
                let key = g.graph.register_entity(tx, created).await?;
                g.graph
                    .update_entity(tx, created_id, retitle("Renamed in scope"))
                    .await?;
                g.graph
                    .update_entity(tx, existing, retitle("Existing, renamed"))
                    .await?;
                Ok(key)
            },
        )
        .await
        .unwrap();
    assert_eq!(key.prefix(), support::WG);

    // And outside again, the same transaction is refused as before.
    let err = g
        .graph
        .update_entity(&mut tx, created_id, retitle("Refused again"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    let err = g
        .graph
        .register_entity(&mut tx, new_widget("Refused again"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    tx.commit().await.unwrap();

    // The rows belong to the foundation's module.
    let rows: Vec<(Uuid, String, String)> =
        query_as("SELECT id, module, title FROM graph.entity WHERE id = ANY($1) ORDER BY title")
            .bind([created_id, existing])
            .fetch_all(g.test.admin())
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                existing,
                "widgets".to_owned(),
                "Existing, renamed".to_owned()
            ),
            (
                created_id,
                "widgets".to_owned(),
                "Renamed in scope".to_owned()
            ),
        ]
    );
}
