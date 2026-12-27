//! The subscription consumer keeps bookkeeping while all Tasks entry points are disabled.
use super::fixture::World;
use crate::support::{MAYA, TOM};
use serde_json::{Value, json};
use wrapt_tasks_api::*;

async fn gate(w: &World, on: bool) {
    let (status, body) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/admin/settings/{key}",
            "/api/v1/admin/settings/tasks.enabled",
            Some(json!({"value":{"all":on}})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.t.app.platform.settings.load().await.unwrap();
}
async fn subscription(w: &World) -> Vec<String> {
    sqlx::query_scalar("SELECT reason FROM tasks.subscription WHERE user_id=$1 ORDER BY task_id")
        .bind(TOM.as_uuid())
        .fetch_all(w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn disabled_tasks_reject_every_route_and_service_call_but_comments_still_subscribe() {
    let w = World::new().await;
    let task = w.create(json!({"title":"Fictional kill switch"})).await;
    w.drain().await;
    gate(&w, false).await;
    let id = "019a0000-0000-7000-8000-000000000001";
    let paths: Vec<(&str, &str, String, Option<Value>)> = vec![
        ("GET", "/api/v1/tasks", "/api/v1/tasks".into(), None),
        (
            "POST",
            "/api/v1/tasks",
            "/api/v1/tasks".into(),
            Some(json!({"title":"Fictional work"})),
        ),
        (
            "POST",
            "/api/v1/tasks:query",
            "/api/v1/tasks:query".into(),
            Some(json!({})),
        ),
        (
            "GET",
            "/api/v1/tasks/views",
            "/api/v1/tasks/views".into(),
            None,
        ),
        (
            "GET",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1".into(),
            None,
        ),
        (
            "PATCH",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1".into(),
            Some(json!({"title":"Fictional edit"})),
        ),
        (
            "DELETE",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:restore",
            "/api/v1/tasks/T-1:restore".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:archive",
            "/api/v1/tasks/T-1:archive".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:unarchive",
            "/api/v1/tasks/T-1:unarchive".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:move",
            "/api/v1/tasks/T-1:move".into(),
            Some(json!({})),
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:moveToProject",
            "/api/v1/tasks/T-1:moveToProject".into(),
            Some(json!({"project": "default"})),
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:accept",
            "/api/v1/tasks/T-1:accept".into(),
            Some(json!({})),
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:dismiss",
            "/api/v1/tasks/T-1:dismiss".into(),
            Some(json!({"reason":"dismissed"})),
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:setVisibility",
            "/api/v1/tasks/T-1:setVisibility".into(),
            Some(json!({"visibility":"restricted","principals":[MAYA]})),
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:clearSourceExcerpt",
            "/api/v1/tasks/T-1:clearSourceExcerpt".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:editDescription",
            "/api/v1/tasks/T-1:editDescription".into(),
            Some(json!({"base_rev":0,"markdown":"Fictional"})),
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:subscribe",
            "/api/v1/tasks/T-1:subscribe".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:unsubscribe",
            "/api/v1/tasks/T-1:unsubscribe".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:favourite",
            "/api/v1/tasks/T-1:favourite".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}:unfavourite",
            "/api/v1/tasks/T-1:unfavourite".into(),
            None,
        ),
        (
            "GET",
            "/api/v1/tasks:favourites",
            "/api/v1/tasks:favourites".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks:batchUpdate",
            "/api/v1/tasks:batchUpdate".into(),
            Some(json!({"items":[]})),
        ),
        (
            "GET",
            "/api/v1/tasks/{key}/relations",
            "/api/v1/tasks/T-1/relations".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}/relations",
            "/api/v1/tasks/T-1/relations".into(),
            Some(json!({"kind":"blocks","target":"T-2"})),
        ),
        (
            "DELETE",
            "/api/v1/tasks/{key}/relations/{id}",
            format!("/api/v1/tasks/T-1/relations/{id}"),
            None,
        ),
        (
            "GET",
            "/api/v1/tasks/{key}/code-links",
            "/api/v1/tasks/T-1/code-links".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/{key}/code-links",
            "/api/v1/tasks/T-1/code-links".into(),
            Some(json!({"url":"https://github.com/acme-example/app/pull/1"})),
        ),
        (
            "DELETE",
            "/api/v1/tasks/{key}/code-links/{id}",
            format!("/api/v1/tasks/T-1/code-links/{id}"),
            None,
        ),
        (
            "GET",
            "/api/v1/tasks/labels",
            "/api/v1/tasks/labels".into(),
            None,
        ),
        (
            "POST",
            "/api/v1/tasks/labels",
            "/api/v1/tasks/labels".into(),
            Some(json!({"name":"Fictional label"})),
        ),
        (
            "PATCH",
            "/api/v1/tasks/labels/{id}",
            format!("/api/v1/tasks/labels/{id}"),
            Some(json!({"color":"#abcdef"})),
        ),
        (
            "POST",
            "/api/v1/tasks/labels/{id}:merge",
            format!("/api/v1/tasks/labels/{id}:merge"),
            Some(json!({"target_id":id})),
        ),
        (
            "GET",
            "/api/v1/tasks/types",
            "/api/v1/tasks/types".into(),
            None,
        ),
        (
            "PATCH",
            "/api/v1/tasks/types/{key}",
            "/api/v1/tasks/types/dev".into(),
            Some(json!({"label":"Fictional"})),
        ),
    ];
    let doc = serde_json::to_value(wrapt_app::http::document(&w.t.app).unwrap()).unwrap();
    let declared: std::collections::BTreeSet<_> = doc["paths"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(path, _)| path.starts_with("/api/v1/tasks"))
        .flat_map(|(path, item)| {
            item.as_object()
                .unwrap()
                .keys()
                .map(|method| (method.to_ascii_uppercase(), path.clone()))
        })
        .collect();
    let tested: std::collections::BTreeSet<_> = paths
        .iter()
        .map(|(method, template, _, _)| (method.to_string(), template.to_string()))
        .collect();
    assert_eq!(
        tested, declared,
        "every Tasks operation needs a kill-switch case"
    );
    for (method, template, path, body) in paths {
        let (status, body) = w.call(&w.maya, method, template, &path, body).await;
        assert_eq!(status, 503, "{method} {path}: {body}");
        assert_eq!(
            body["detail"], "The tasks module is turned off.",
            "{method} {path}"
        );
    }
    let service = wrapt_tasks::service(w.deps());
    let cx = w.cx(MAYA);
    macro_rules! disabled {
        ($call:expr) => {
            assert_eq!($call.await.unwrap_err(), TasksError::Disabled)
        };
    }
    disabled!(service.get(&cx, "invalid"));
    disabled!(service.create(&cx, serde_json::from_value(json!({"title":""})).unwrap()));
    disabled!(service.update(&cx, "invalid", TaskPatch::default(), None));
    disabled!(service.update_suggestion(&cx, "invalid", SuggestionPatch::default(), None));
    disabled!(service.delete(&cx, "invalid", None));
    disabled!(service.restore(&cx, "invalid", None));
    disabled!(service.archive(&cx, "invalid", None));
    disabled!(service.unarchive(&cx, "invalid", None));
    disabled!(service.move_task(&cx, "invalid", MoveTask::default(), None));
    disabled!(service.accept(&cx, "invalid", AcceptSuggestion::default(), None));
    disabled!(service.dismiss(
        &cx,
        "invalid",
        DismissSuggestion {
            reason: CancelReason::Dismissed,
            merged_into: None
        },
        None
    ));
    disabled!(service.set_visibility(
        &cx,
        "invalid",
        SetVisibility {
            visibility: TaskVisibility::Org,
            principals: vec![],
            data_class: None
        },
        None
    ));
    disabled!(service.clear_source_excerpt(&cx, "invalid", None));
    disabled!(service.edit_description(
        &cx,
        "invalid",
        EditDescription {
            base_rev: 0,
            markdown: String::new()
        },
        None
    ));
    disabled!(service.add_relation(
        &cx,
        "invalid",
        NewRelation {
            kind: RelationKind::Blocks,
            target: "invalid".into()
        },
        None
    ));
    disabled!(service.remove_relation(&cx, "invalid", RelationId::new(), None));
    disabled!(service.subscribe(&cx, "invalid"));
    disabled!(service.unsubscribe(&cx, "invalid"));
    disabled!(service.batch_update(
        &cx,
        BatchUpdate {
            items: vec![],
            atomic: true
        }
    ));
    disabled!(service.validate_origin(&cx, "invalid"));
    assert_eq!(subscription(&w).await, Vec::<String>::new());
    let (status, body) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/comments",
            "/api/v1/comments",
            Some(json!({"subject":"T-1","body_md":"Fictional comment while Tasks is off"})),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    w.drain().await;
    assert_eq!(subscription(&w).await, ["commented"]);
    let unchanged: (i64, String) =
        sqlx::query_as("SELECT version,status FROM tasks.task WHERE id=$1")
            .bind(task["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(unchanged, (1, "todo".into()));
    gate(&w, true).await;
    let (status, body) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1",
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["subscribed"], true);
    assert!(service.validate_origin(&cx, "T-1").await.is_ok());
    let updated = service
        .update(
            &cx,
            "T-1",
            TaskPatch {
                priority: Some(Priority::High),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(updated.priority, Priority::High);
    w.drain().await;
    let before = subscription(&w).await;
    wrapt_testkit::events::replay(
        &w.t.app.platform.events,
        &w.t.app.platform.db,
        "tasks.subscriptions",
    )
    .await
    .unwrap();
    assert_eq!(subscription(&w).await, before);
}

#[tokio::test]
async fn a_comment_author_whose_access_was_revoked_before_delivery_is_not_subscribed() {
    let w = World::new().await;
    w.create(json!({"title":"Fictional restricted conversation"}))
        .await;
    let (status, body) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/comments",
            "/api/v1/comments",
            Some(json!({"subject":"T-1","body_md":"Fictional discussion"})),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/tasks/{key}:setVisibility",
            "/api/v1/tasks/T-1:setVisibility",
            Some(json!({"visibility":"restricted","principals":[MAYA]})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.drain().await;
    assert!(subscription(&w).await.is_empty());
    wrapt_testkit::events::replay(
        &w.t.app.platform.events,
        &w.t.app.platform.db,
        "tasks.subscriptions",
    )
    .await
    .unwrap();
    assert!(subscription(&w).await.is_empty());
}
