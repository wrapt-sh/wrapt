//! `graph.link.created_by` and `graph.user_mention.user_id` reference `identity."user"`
//! (ADR-0009 D14, ADR-0008). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query_scalar;
use support::write::widget;
use support::{WIDGETS, graph_db};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_db::{DbError, Tx};
use wrapt_graph::{Access, GraphError, LinkSource, NewLink};

/// A context for a user that is not in `identity."user"`.
fn unknown_user_ctx() -> Ctx {
    let id = UserId::new();
    let principal = Principal::new(id, Role::Member, PrincipalKind::Session);
    Ctx::builder(
        Actor::User { user_id: id },
        principal,
        wrapt_testkit::manual_clock(),
    )
    .build()
    .unwrap()
}

fn assert_fk_violation<T: std::fmt::Debug>(result: Result<T, GraphError>) {
    match result {
        Err(GraphError::Db(DbError::Internal { sqlstate, .. })) => {
            assert_eq!(sqlstate.as_deref(), Some("23503"));
        }
        other => panic!("expected a foreign key violation (23503), got {other:?}"),
    }
}

#[tokio::test]
async fn a_link_by_an_unknown_user_is_rejected() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "From").await;
    let (b, _) = widget(&g, "To").await;
    let mut tx = Tx::begin(g.test.db(), WIDGETS, &unknown_user_ctx())
        .await
        .unwrap();
    let out = g
        .graph
        .link(
            &mut tx,
            Access::System,
            NewLink {
                from: a,
                to: b,
                kind: "about".into(),
                source: LinkSource::User,
                anchor: None,
            },
        )
        .await;
    assert_fk_violation(out);
}

#[tokio::test]
async fn a_mention_of_an_unknown_user_is_rejected() {
    let g = graph_db().await;
    let (e, _) = widget(&g, "Doc").await;
    let mut tx = support::widgets_tx(&g, "alice").await;
    let out = g
        .graph
        .sync_user_mentions(&mut tx, e, "body", &[UserId::new()])
        .await;
    assert_fk_violation(out);
}

#[tokio::test]
async fn both_constraints_exist_and_are_validated() {
    let g = graph_db().await;
    for (table, name) in [
        ("link", "link_created_by_fkey"),
        ("user_mention", "user_mention_user_id_fkey"),
    ] {
        let validated: Option<bool> = query_scalar(
            "SELECT c.convalidated FROM pg_constraint c \
             JOIN pg_class t ON t.oid = c.conrelid JOIN pg_namespace n ON n.oid = t.relnamespace \
             WHERE n.nspname = 'graph' AND t.relname = $1 AND c.conname = $2 AND c.contype = 'f' \
             AND c.confrelid = 'identity.\"user\"'::regclass",
        )
        .bind(table)
        .bind(name)
        .fetch_optional(g.test.admin())
        .await
        .unwrap();
        assert_eq!(validated, Some(true), "{name}");
    }
}
