//! Group C command routes, including problem details and replay resource declarations.
use crate::support::http::{Api, ONE, TASKS};
use serde_json::json;

#[tokio::test]
async fn move_and_relation_routes_return_versions_and_hide_unreadable_endpoints() {
    let api = Api::new().await;
    api.create_ok("Source").await;
    api.create_ok("Target").await;
    let moved = api
        .call(
            "tok-ann",
            "POST",
            &format!("{ONE}:move"),
            &format!("{TASKS}/T-1:move"),
            &[],
            Some(json!({"after":"T-2"})),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.body);
    assert_eq!(moved.header("etag"), "\"2\"");
    let template = format!("{ONE}/relations");
    let path = format!("{TASKS}/T-1/relations");
    let added = api
        .call(
            "tok-ann",
            "POST",
            &template,
            &path,
            &[],
            Some(json!({"kind":"relates_to","target":"T-2"})),
        )
        .await;
    assert_eq!(added.status, 201, "{}", added.body);
    let id = added.body["id"].as_str().unwrap();
    let listed = api
        .call("tok-bob", "GET", &template, &path, &[], None)
        .await;
    assert_eq!(listed.body.as_array().unwrap().len(), 1);
    let restricted = api
        .create(
            "tok-ann",
            json!({"title":"Restricted","visibility":"restricted"}),
        )
        .await;
    assert_eq!(restricted.status, 201);
    let added = api
        .call(
            "tok-ann",
            "POST",
            &template,
            &path,
            &[],
            Some(json!({"kind":"blocks","target":"T-3"})),
        )
        .await;
    assert_eq!(added.status, 201, "{}", added.body);
    let listed = api
        .call("tok-bob", "GET", &template, &path, &[], None)
        .await;
    assert_eq!(listed.body.as_array().unwrap().len(), 1);
    let removed = api
        .call(
            "tok-ann",
            "DELETE",
            &format!("{ONE}/relations/{{id}}"),
            &format!("{path}/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(removed.status, 204, "{}", removed.body);
    let invalid = api
        .call(
            "tok-ann",
            "POST",
            &format!("{ONE}:move"),
            &format!("{TASKS}/T-1:move"),
            &[],
            Some(json!({"status":"backlog","after":"T-2"})),
        )
        .await;
    assert_eq!((invalid.status, invalid.code()), (422, "validation_failed"));
    let no_write = api
        .call(
            "tok-ann-tasks",
            "POST",
            &template,
            &path,
            &[],
            Some(json!({"kind":"blocks","target":"T-2"})),
        )
        .await;
    assert_eq!(no_write.status, 403);
}

#[tokio::test]
async fn description_conflicts_carry_current_theirs_mine_and_markers_and_unknown_base_has_no_merge()
{
    let api = Api::new().await;
    let task = api
        .create(
            "tok-ann",
            json!({"title":"Merge","description_md":"Original paragraph.\n"}),
        )
        .await;
    assert_eq!(task.status, 201);
    let template = format!("{ONE}:editDescription");
    let path = format!("{TASKS}/T-1:editDescription");
    let save = api
        .call(
            "tok-ann",
            "POST",
            &template,
            &path,
            &[],
            Some(json!({"base_rev":0,"markdown":"Their paragraph.\n"})),
        )
        .await;
    assert_eq!(save.status, 200, "{}", save.body);
    assert_eq!(save.header("etag"), "\"2\"");
    let conflict = api
        .call(
            "tok-ann",
            "POST",
            &template,
            &path,
            &[],
            Some(json!({"base_rev":0,"markdown":"My paragraph.\n"})),
        )
        .await;
    assert_eq!(
        (conflict.status, conflict.code()),
        (412, "version_conflict"),
        "{}",
        conflict.body
    );
    let mut current = save.body.clone();
    // The locked conflict snapshot is an in-process DTO; HTTP success listings are loaded later.
    current["attachments"] = serde_json::Value::Null;
    assert_eq!(conflict.body["current"], current);
    assert_eq!(conflict.body["current_version"], save.body["version"]);
    assert_eq!(conflict.body["theirs"], "Their paragraph.\n");
    assert_eq!(conflict.body["mine"], "My paragraph.\n");
    let merged = conflict.body["merged_with_markers"].as_str().unwrap();
    assert!(
        merged.contains("<<<<<<<")
            && merged.contains("Their paragraph.")
            && merged.contains("My paragraph.")
    );
    let missing = api
        .call(
            "tok-ann",
            "POST",
            &template,
            &path,
            &[],
            Some(json!({"base_rev":99,"markdown":"No base"})),
        )
        .await;
    assert_eq!((missing.status, missing.code()), (412, "version_conflict"));
    assert_eq!(missing.body["current"], current);
    assert_eq!(missing.body["mine"], "No base");
    assert!(missing.body["merged_with_markers"].is_null());
    let large = api
        .call(
            "tok-ann",
            "POST",
            &template,
            &path,
            &[],
            Some(json!({"base_rev":1,"markdown":"🦀".repeat(25601)})),
        )
        .await;
    assert_eq!((large.status, large.code()), (422, "validation_failed"));
}

#[tokio::test]
async fn visibility_and_clear_excerpt_routes_enforce_sharing_and_emit_boolean_changes() {
    let api = Api::new().await;
    api.create_ok("Visibility").await;
    let template = format!("{ONE}:setVisibility");
    let path = format!("{TASKS}/T-1:setVisibility");
    let restricted = api
        .call(
            "tok-ann",
            "POST",
            &template,
            &path,
            &[],
            Some(json!({"visibility":"restricted","principals":[]})),
        )
        .await;
    assert_eq!(restricted.status, 200, "{}", restricted.body);
    assert_eq!(
        restricted.body["principals"],
        json!([crate::support::user(1)])
    );
    assert_eq!(api.get("tok-bob", "T-1").await.status, 404);
    let denied = api
        .call(
            "tok-agent",
            "POST",
            &template,
            &path,
            &[("If-Match", "\"2\"")],
            Some(json!({"visibility":"restricted","principals":[]})),
        )
        .await;
    assert_eq!(denied.status, 403);
    let clear_template = format!("{ONE}:clearSourceExcerpt");
    let clear_path = format!("{TASKS}/T-1:clearSourceExcerpt");
    let denied = api
        .call("tok-ann", "POST", &clear_template, &clear_path, &[], None)
        .await;
    assert_eq!(denied.status, 403);
    let cleared = api
        .call("tok-admin", "POST", &clear_template, &clear_path, &[], None)
        .await;
    // Admins still require read access; their role does not bypass a restricted ACL.
    assert_eq!(cleared.status, 404);
}
