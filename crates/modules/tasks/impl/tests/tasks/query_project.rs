//! PJ8d and PJ8e: the old Threads `project` query field is gone. A query naming it is an unknown field
//! (400 `invalid_query`), a summary has no `project_id`, and the search document has no `project`
//! facet. The workspace project scope is covered by `project_scope.rs`.
use crate::support::{
    http::Api,
    query::{create, keys, ok, query},
};
use serde_json::json;
use wrapt_core::Ctx;

#[tokio::test]
async fn a_filter_or_group_by_on_the_removed_project_field_is_an_invalid_query() {
    let app = Api::new().await;
    create(&app, json!({"title": "Alone"})).await;
    let filtered = query(
        &app,
        "tok-ann",
        json!({"filter": {"field": "project", "op": "is_null"}}),
    )
    .await;
    assert_eq!((filtered.status, filtered.code()), (400, "invalid_query"));
    let grouped = query(
        &app,
        "tok-ann",
        json!({"group_by": {"field": "project", "per_group_limit": 50}}),
    )
    .await;
    assert_eq!((grouped.status, grouped.code()), (400, "invalid_query"));
    assert_eq!(keys(&ok(&app, "tok-ann", json!({})).await), ["T-1"]);
}

#[tokio::test]
async fn summaries_carry_no_project_id() {
    let app = Api::new().await;
    create(&app, json!({"title": "Alone"})).await;
    let body = ok(&app, "tok-ann", json!({})).await;
    let item = &body["items"][0];
    assert!(item.get("project_id").is_none(), "{item}");
    assert!(item.get("project").is_some(), "{item}");
}

#[tokio::test]
async fn the_search_document_has_no_project_facet_and_the_old_column_is_gone() {
    let app = Api::new().await;
    let task = create(&app, json!({"title": "Legacy"})).await;
    let old: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'tasks' AND table_name = 'task' AND column_name = 'project_id'",
    )
    .fetch_one(app.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(old, 0);
    let system = Ctx::system("tasks.search.tests", app.fx.clock.clone());
    let provider = wrapt_tasks::search_provider(app.fx.test.db().clone());
    let doc = provider
        .documents(&system, task.id.as_uuid())
        .await
        .unwrap()
        .unwrap()
        .docs
        .remove(0);
    assert!(!doc.facets.contains_key("project"));
}
