//! Viewer-scoped filter expressions, compiled and run against the widgets fixture.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use sqlx::Row;
use support::graph::{QueryDb, Seed, member, now, user};
use uuid::Uuid;
use wrapt_core::{id::UserId, page::Page, principal::Principal, query::QueryRequest};
use wrapt_http::query::{Field, FieldRegistry, FieldType, QueryResult, RunInputs, run};

fn registry() -> FieldRegistry {
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("title", FieldType::Text, "w.title"))
        .field(Field::new("blocked", FieldType::Bool, "EXISTS (SELECT 1 FROM fx_widgets.widget x WHERE x.id <> w.id AND x.status = 'doing' AND {visible:x})"))
        .field(Field::new("mine", FieldType::Bool, "coalesce(w.assignee = {me}, false)"))
        .field(Field::new("nullable_mine", FieldType::Bool, "w.assignee = {me}").nullable())
        .build().unwrap()
}

async fn query(db: &QueryDb, viewer: &Principal, me: UserId, body: Value) -> Page<Uuid> {
    let request: QueryRequest = serde_json::from_value(body).unwrap();
    let mut tx = db.widgets_tx(me).await;
    let result = run(
        &mut tx,
        &db.graph,
        &registry(),
        &request,
        &RunInputs {
            principal: viewer,
            me,
            now: now(),
        },
        "w.id",
        |row| row.try_get("id"),
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    let QueryResult::Page(page) = result else {
        panic!("flat page");
    };
    page
}

#[tokio::test]
async fn scoped_exists_ignores_a_restricted_row_outside_the_viewers_acl() {
    let db = QueryDb::new().await;
    let (target, _) = db.widget(Seed::new("candidate")).await;
    db.widget(
        Seed::new("blocker")
            .status("doing")
            .restricted_to(&[user(2).as_uuid()]),
    )
    .await;
    for (who, blocked) in [(user(1), false), (user(2), true)] {
        for expected in [false, true] {
            let page = query(
                &db,
                &member(who),
                who,
                json!({"filter": {"and": [
                {"field": "title", "op": "eq", "value": "candidate"},
                {"field": "blocked", "op": "eq", "value": expected}
            ]}, "include_total": true}),
            )
            .await;
            assert_eq!(
                page.items,
                if blocked == expected {
                    vec![target]
                } else {
                    vec![]
                }
            );
            assert_eq!(page.total, Some(u64::from(blocked == expected)));
        }
    }
}

#[tokio::test]
async fn me_placeholder_uses_run_inputs_and_bool_negation_excludes_nulls() {
    let db = QueryDb::new().await;
    let (first, _) = db.widget(Seed::new("first").assignee(user(1))).await;
    let (second, _) = db.widget(Seed::new("second").assignee(user(2))).await;
    let (unassigned, _) = db.widget(Seed::new("unassigned")).await;
    for (who, mine, theirs) in [(user(1), first, second), (user(2), second, first)] {
        let page = query(
            &db,
            &member(who),
            who,
            json!({"filter": {"field": "mine", "op": "eq", "value": true}}),
        )
        .await;
        assert_eq!(page.items, [mine]);
        let page = query(
            &db,
            &member(who),
            who,
            json!({"filter": {"field": "nullable_mine", "op": "neq", "value": true}}),
        )
        .await;
        assert_eq!(page.items, [theirs]);
        let page = query(
            &db,
            &member(who),
            who,
            json!({"filter": {"field": "nullable_mine", "op": "is_null"}}),
        )
        .await;
        assert_eq!(page.items, [unassigned]);
    }
    // RunInputs.me is authoritative, as it is for @me in ordinary user filters.
    let page = query(
        &db,
        &member(user(1)),
        user(2),
        json!({"filter": {"field": "mine", "op": "eq", "value": true}}),
    )
    .await;
    assert_eq!(page.items, [second]);
}
