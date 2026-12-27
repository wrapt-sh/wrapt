//! PJ8d and PJ8e: the old Threads project is removed from tasks. The DTOs have no `project_id`, the
//! column is gone (PJ8e dropped it; PJ8d had stopped reading and writing it), a create or patch
//! body keeps a hidden `project_id` that is ignored when null and a 422 otherwise, the event
//! payload carries null, and a pending proposal that still has a `project_id` row applies with
//! that row skipped. Also the explicit blank description (M1).

use crate::support::{Fx, create, member};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_shell_api::{
    ApplyCall, ApplyHandler, Attempt, ProposalClass, ProposalId, ProposalState, ProposalView,
    Target,
};
use wrapt_tasks::{LateTasks, apply_handlers};
use wrapt_tasks_api::{Task, TaskPatch};

fn patch(v: Value) -> TaskPatch {
    serde_json::from_value(v).unwrap()
}
async fn old_column_exists(fx: &Fx) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns
         WHERE table_schema = 'tasks' AND table_name = 'task' AND column_name = 'project_id')",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_task_has_no_project_id_and_the_old_column_is_gone() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Plain")).await.unwrap();
    assert!(fx.task_json(&task.key).await.get("project_id").is_none());
    assert!(!old_column_exists(&fx).await);
    let renamed = fx
        .service
        .update(&cx, &task.key, patch(json!({"title": "Renamed"})), None)
        .await
        .unwrap();
    assert!(
        serde_json::to_value(&renamed)
            .unwrap()
            .get("project_id")
            .is_none()
    );
    assert!(!old_column_exists(&fx).await);
}

#[tokio::test]
async fn the_created_event_carries_a_null_project_id() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Tracked")).await.unwrap();
    let created = fx.events("tasks.task.created").await;
    let payload = sqlx::Row::get::<Value, _>(&created[0], "payload");
    assert_eq!(payload["project_id"], Value::Null, "{payload}");
    fx.service
        .update(&cx, &task.key, patch(json!({"title": "Moved on"})), None)
        .await
        .unwrap();
    let updated = fx.events("tasks.task.updated").await;
    let changes = &sqlx::Row::get::<Value, _>(&updated[0], "payload")["changes"];
    assert!(changes.get("project_id").is_none(), "{changes}");
}

#[tokio::test]
async fn an_explicit_blank_description_stays_blank_and_an_omitted_one_uses_the_template() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut blank = create("Blank on purpose");
    blank.description_md = Some(String::new());
    let blank = fx.service.create(&cx, blank).await.unwrap();
    assert_eq!(blank.description_md, "");
    assert_eq!(
        fx.service
            .get(&cx, &blank.key)
            .await
            .unwrap()
            .description_md,
        ""
    );
    let templated = fx.service.create(&cx, create("Templated")).await.unwrap();
    assert!(templated.description_md.contains("## Acceptance criteria"));
}

#[tokio::test]
async fn the_http_body_ignores_a_null_project_id_and_refuses_any_value() {
    use crate::support::http::Api;
    let api = Api::new().await;
    let r = api
        .create(
            "tok-ann",
            json!({"title": "Over HTTP", "description_md": "", "project_id": null}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["description_md"], "");
    assert!(r.body.get("project_id").is_none(), "{}", r.body);
    let key = r.body["key"].as_str().unwrap().to_owned();
    let patched = api
        .patch(
            "tok-ann",
            &key,
            &[("If-Match", "\"1\"")],
            json!({"project_id": null, "title": "Renamed"}),
        )
        .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    assert_eq!(patched.body["title"], "Renamed");
    assert!(patched.body.get("project_id").is_none());
    let before = api.fx.count().await;
    let refused = api
        .create(
            "tok-ann",
            json!({"title": "Has a project", "project_id": Uuid::now_v7()}),
        )
        .await;
    assert_eq!(refused.status, 422, "{}", refused.body);
    assert_eq!(refused.body["errors"][0]["pointer"], "/project_id");
    assert_eq!(api.fx.count().await, before);
    let refused = api
        .patch(
            "tok-ann",
            &key,
            &[("If-Match", "\"2\"")],
            json!({"title": "Never", "project_id": Uuid::now_v7()}),
        )
        .await;
    assert_eq!(refused.status, 422, "{}", refused.body);
    assert_eq!(refused.body["errors"][0]["pointer"], "/project_id");
    let again = api
        .fx
        .service
        .get(&api.fx.cx(member(1)), &key)
        .await
        .unwrap();
    assert_eq!(again.title, "Renamed");
}

// ---- review-required change (C8): preview, approval and revert ----

fn handler(fx: &Fx) -> Arc<dyn ApplyHandler> {
    let late = LateTasks::new();
    late.set(fx.deps.clone());
    apply_handlers(late)
        .into_iter()
        .find(|h| h.kind() == "tasks.update")
        .unwrap()
}
fn view(task: &Task, cx: &Ctx, payload: Value) -> ProposalView {
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: "tasks.update".into(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: task.key.parse().unwrap(),
            id: task.id.as_uuid(),
        }),
        base_version: Some(task.version),
        payload,
        edits: None,
        validated: None,
        applied: None,
        proposer: cx.actor().clone(),
        created_by: cx.actor().user_id(),
    }
}

#[tokio::test]
async fn a_pending_proposal_with_a_project_id_row_applies_with_that_row_skipped() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(&cx, create("Needs review"))
        .await
        .unwrap();
    let h = handler(&fx);
    let v = view(
        &task,
        &fx.agent_cx(false),
        json!({"base_version": task.version, "patch": {"title": "Reviewed", "project_id": Uuid::now_v7()}, "changes": []}),
    );
    let validated = h.validate(&cx, &v, None).await.unwrap();
    assert_eq!(validated.fields, vec!["title".to_owned()]);
    // A reviewer edit naming the removed field is skipped too, not refused.
    let edits = json!({"project_id": null, "title": "Edited by a reviewer"});
    assert!(h.validate(&cx, &v, Some(&edits)).await.is_ok());
    let diff = h.render_diff(&cx, &v).await.unwrap();
    let wrapt_shell_api::DiffDoc::EntityPatch { rows } = diff else {
        panic!()
    };
    assert!(rows.iter().all(|row| row.field != "project_id"));
    h.apply(
        &cx,
        &ApplyCall {
            view: &v,
            edits: None,
            attempt: Attempt(1),
        },
    )
    .await
    .unwrap();
    let after = fx.service.get(&cx, &task.key).await.unwrap();
    assert_eq!(after.title, "Reviewed");
}
