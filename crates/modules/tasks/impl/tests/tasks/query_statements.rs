//! PF-06: the viewer's time zone is resolved only for a query that uses a local date, and a
//! zone-independent query reads in one transaction with no identity or preference lookup.

use crate::support::{
    http::Api,
    query::{create, keys, ok, query},
    user,
};
use serde_json::{Value, json};

/// Runs the query and returns the statements it issued.
async fn statements_of(app: &Api, body: Value) -> Vec<String> {
    let capture = wrapt_testkit::statements::capture();
    let reply = query(app, "tok-ann", body).await;
    let statements = capture.finish();
    assert_eq!(reply.status, 200, "{}", reply.body);
    statements
}

fn touches_zone_sources(statements: &[String]) -> bool {
    statements
        .iter()
        .any(|s| s.contains("identity.\"user\"") || s.contains("shell.user_pref"))
}

#[tokio::test]
async fn a_zone_independent_query_reads_in_one_transaction_without_the_zone() {
    let app = Api::new().await;
    create(&app, json!({"title":"One"})).await;
    let before = app.fx.zones.lookups(user(1));
    let statements = statements_of(&app, json!({"completed_window":"all"})).await;
    assert_eq!(app.fx.zones.lookups(user(1)), before);
    assert!(!touches_zone_sources(&statements), "{statements:#?}");
    assert_eq!(
        wrapt_testkit::statements::begin_count(&statements),
        1,
        "{statements:#?}"
    );
}

#[tokio::test]
async fn queries_that_use_a_local_date_resolve_the_zone() {
    let app = Api::new().await;
    create(&app, json!({"title":"One","due_date":"2026-10-24"})).await;
    for (name, body) in [
        ("the default completed window", json!({})),
        (
            "a relative filter",
            json!({"completed_window":"all","filter":
                {"field":"due","op":"lt","value":{"relative":"today"}}}),
        ),
        (
            "a relative filter inside a group",
            json!({"completed_window":"all","filter":{"or":[
                {"field":"title","op":"eq","value":"x"},
                {"and":[{"field":"due","op":"gte","value":{"relative":"start_of_week"}}]}]}}),
        ),
        (
            "due buckets",
            json!({"completed_window":"all","group_by":{"field":"due"}}),
        ),
        ("a built-in view", json!({"view":"overdue"})),
        ("a completed window", json!({"completed_window":"7d"})),
    ] {
        let before = app.fx.zones.lookups(user(1));
        ok(&app, "tok-ann", body).await;
        assert_eq!(app.fx.zones.lookups(user(1)), before + 1, "{name}");
    }
    let before = app.fx.zones.lookups(user(1));
    ok(
        &app,
        "tok-ann",
        json!({"completed_window":"all","group_by":{"field":"status"}}),
    )
    .await;
    assert_eq!(app.fx.zones.lookups(user(1)), before, "group by status");
}

#[tokio::test]
async fn statement_counts_do_not_grow_with_the_number_of_tasks() {
    let mut counts = Vec::new();
    for n in [1, 100] {
        let app = Api::new().await;
        for i in 0..n {
            create(&app, json!({"title":format!("Task {i}")})).await;
        }
        let statements = statements_of(&app, json!({"completed_window":"all","limit":200})).await;
        let body = ok(
            &app,
            "tok-ann",
            json!({"completed_window":"all","limit":200}),
        )
        .await;
        assert_eq!(keys(&body).len(), n);
        counts.push(statements.len());
    }
    assert_eq!(counts[0], counts[1]);
}
