//! Tasks REST contract through the standard HTTP stack and generated OpenAPI schemas.
use crate::support::{
    http::{Api, ONE, TASKS},
    user,
};
use serde_json::json;

fn attachment(owner: &str, n: u128, agent: Option<&str>) -> wrapt_files_api::FileMeta {
    use wrapt_files_api::{FileMeta, FileStatus, Purpose};
    FileMeta {
        id: uuid::Uuid::from_u128(n),
        owner_ref: owner.into(),
        purpose: Purpose::Attachment,
        filename: format!("guide-{n}.txt"),
        content_type: "text/plain".into(),
        size_bytes: 19,
        sha256: None,
        status: FileStatus::Ready,
        legal_hold: false,
        created_at: if n == 2 {
            "2026-10-23T09:00:00Z"
        } else {
            "2026-10-24T09:00:00Z"
        }
        .parse()
        .unwrap(),
        created_by: user(2).as_uuid(),
        agent_ref: agent.map(str::to_owned),
        content_url: format!("/api/v1/files/{}/content", uuid::Uuid::from_u128(n)),
    }
}

fn attachment_json(file: &wrapt_files_api::FileMeta) -> serde_json::Value {
    json!({
        "id": file.id, "filename": file.filename, "content_type": file.content_type,
        "size_bytes": file.size_bytes, "created_at": file.created_at, "created_by": file.created_by,
        "created_by_name": "Fictional person",
        "agent_ref": file.agent_ref, "content_url": file.content_url,
    })
}

#[tokio::test]
async fn task_http_attachments_resolve_other_uploaders_and_preserve_unknown_as_null_m4() {
    let api = Api::new().await;
    api.create_ok("Fictional attachment owner").await;
    let known = attachment("T-1", 2, None);
    let repeated = attachment("T-1", 3, Some("TH-1"));
    let mut unknown = attachment("T-1", 4, None);
    unknown.created_by = user(999).as_uuid();
    api.fx.files.set("T-1", vec![known, repeated, unknown]);
    let response = api.get("tok-ann", "T-1").await;
    assert_eq!(response.status, 200, "{}", response.body);
    let files = response.body["attachments"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(
        files[0].get("created_by_name"),
        Some(&json!("Fictional person"))
    );
    assert_eq!(
        files[1].get("created_by_name"),
        Some(&json!("Fictional person"))
    );
    assert_eq!(
        files[2].get("created_by_name"),
        Some(&serde_json::Value::Null)
    );
}

#[tokio::test]
async fn task_http_get_lists_attachments_oldest_first_for_the_callers_principal() {
    use wrapt_core::principal::{Principal, PrincipalKind, Role};
    let api = Api::new().await;
    let task = api.create_ok("Fictional attachment owner").await;
    // IDs deliberately run opposite to creation time; preserve the files service's order.
    let files = vec![
        attachment("T-1", 2, None),
        attachment("T-1", 1, Some("TH-1")),
    ];
    api.fx.files.set("T-1", files.clone());
    api.fx.files.set("T-2", vec![attachment("T-2", 3, None)]);
    let before = api.fx.files.calls().len();
    let r = api.get("tok-ann-tasks", task["id"].as_str().unwrap()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.body["attachments"],
        json!(files.iter().map(attachment_json).collect::<Vec<_>>())
    );
    let expected = Principal::new(user(1), Role::Member, PrincipalKind::Pat)
        .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect());
    assert_eq!(
        api.fx.files.calls()[before..],
        [(expected, "T-1".parse().unwrap())]
    );
}

#[tokio::test]
async fn task_http_writes_include_attachments() {
    let api = Api::new().await;
    let file = attachment("T-1", 2, None);
    api.fx.files.set("T-1", vec![file.clone()]);
    let created = api.create_ok("Fictional owner").await;
    assert_eq!(created["attachments"], json!([attachment_json(&file)]));
    let patched = api
        .patch("tok-ann", "T-1", &[], json!({"title":"Renamed owner"}))
        .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    assert_eq!(patched.body["attachments"], created["attachments"]);
    let command = api.call("tok-ann", "POST", &format!("{ONE}:editDescription"),
        &format!("{TASKS}/T-1:editDescription"), &[],
        Some(json!({"base_rev":created["description_rev"], "markdown":"Fictional updated description."}))).await;
    assert_eq!(command.status, 200, "{}", command.body);
    assert_eq!(command.body["attachments"], created["attachments"]);
}

#[tokio::test]
async fn task_http_files_failures_return_null_without_failing_the_task() {
    use wrapt_files_api::FilesError;
    let api = Api::new().await;
    api.create_ok("Fictional owner").await;
    let empty = api.get("tok-ann", "T-1").await;
    assert_eq!(empty.status, 200);
    assert_eq!(empty.body.get("attachments"), Some(&json!([])));
    for error in [
        FilesError::Unavailable,
        FilesError::NotFound,
        FilesError::Forbidden,
        FilesError::Conflict("Fictional file detail".into()),
        FilesError::Invalid(vec![]),
        FilesError::Internal,
    ] {
        api.fx.files.fail(error.clone());
        let r = api
            .get_with("tok-ann", "T-1", &[("If-None-Match", "\"1\"")])
            .await;
        assert_eq!(r.status, 200, "{error:?}: {}", r.body);
        assert_eq!(
            r.body.get("attachments"),
            Some(&serde_json::Value::Null),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn task_service_get_leaves_attachments_unloaded() {
    use crate::support::{create, member};
    let fx = crate::support::Fx::new().await;
    let cx = fx.cx(member(1));
    let created = fx
        .service
        .create(&cx, create("Fictional owner"))
        .await
        .unwrap();
    fx.files
        .set(&created.key, vec![attachment(&created.key, 2, None)]);
    let task = fx.service.get(&cx, &created.key).await.unwrap();
    assert_eq!(
        serde_json::to_value(task).unwrap().get("attachments"),
        Some(&serde_json::Value::Null)
    );
    assert!(
        fx.files.calls().is_empty(),
        "in-process calls never load files"
    );
}

#[tokio::test]
async fn create_location_etag_full_dto_defaults_and_versioned_web_origin() {
    let api = Api::new().await;
    let r = api
        .create_with(
            "tok-ann",
            &[("Harness-Client", "web/2026.10.24-abc")],
            json!({"title":"  Write the guide  "}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.header("location"), "/api/v1/tasks/T-1");
    assert_eq!(r.header("etag"), "\"1\"");
    let task: wrapt_tasks_api::Task = serde_json::from_value(r.body.clone()).unwrap();
    assert_eq!(task.key, "T-1");
    assert_eq!(task.title, "Write the guide");
    assert_eq!(task.type_key, "dev");
    assert_eq!(task.origin_channel, wrapt_tasks_api::OriginChannel::Ui);
    assert_eq!(r.body["created_by"]["user_id"], json!(user(1)));
    assert!(task.description_md.contains("## Problem"));
    assert_eq!(api.get("tok-ann", &task.id.to_string()).await.body, r.body);
    let r = api
        .create_with(
            "tok-ann",
            &[("Harness-Client", "cli/1")],
            json!({"title":"Other client"}),
        )
        .await;
    assert_eq!(r.body["origin_channel"], "api");
}

#[tokio::test]
async fn stale_if_match_and_expected_version_have_current_from_the_locked_row() {
    let api = Api::new().await;
    api.create_ok("Original").await;
    let r = api
        .patch(
            "tok-ann",
            "T-1",
            &[("If-Match", "\"1\"")],
            json!({"title":"Renamed"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    for (headers, body) in [
        (vec![("If-Match", "\"1\"")], json!({"status":"done"})),
        (vec![], json!({"status":"done","expected_version":1})),
    ] {
        let r = api.patch("tok-bob", "T-1", &headers, body).await;
        assert_eq!(
            (r.status, r.code()),
            (412, "version_conflict"),
            "{}",
            r.body
        );
        assert_eq!(r.body["current_version"], 2);
        assert_eq!(r.body["current"]["title"], "Renamed");
    }
    let r = api
        .patch(
            "tok-ann",
            "T-1",
            &[],
            json!({"status":"done","expected_version":2}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["version"], 3);
}

#[tokio::test]
async fn agent_precondition_policy_and_delete_refusals() {
    let api = Api::new().await;
    api.create_ok("Agent target").await;
    let r = api
        .patch("tok-agent", "T-1", &[], json!({"status":"done"}))
        .await;
    assert_eq!((r.status, r.code()), (428, "precondition_required"));
    let r = api
        .patch(
            "tok-review",
            "T-1",
            &[("If-Match", "\"1\"")],
            json!({"status":"done"}),
        )
        .await;
    assert_eq!((r.status, r.code()), (403, "forbidden"));
    assert!(r.body["detail"].as_str().unwrap().contains("MCP proposals"));
    let r = api
        .patch(
            "tok-agent",
            "T-1",
            &[],
            json!({"status":"done","expected_version":1}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = api
        .delete("tok-agent", "T-1", &[("If-Match", "\"2\"")])
        .await;
    assert_eq!((r.status, r.code()), (403, "forbidden"));
}

#[tokio::test]
async fn validation_problems_have_json_pointers_and_merge_patch_clears_values() {
    let api = Api::new().await;
    for (field, value, pointer) in [
        ("title", json!(" "), "/title"),
        ("type", json!("missing"), "/type"),
        ("status", json!("suggested"), "/status"),
        ("status", json!("canceled"), "/cancel_reason"),
        ("custom", json!({"kind":"odd"}), "/custom/kind"),
        ("assignee_id", json!(user(99)), "/assignee_id"),
        ("parent", json!("T-999"), "/parent"),
    ] {
        let mut body = json!({"title":"Valid"});
        body[field] = value;
        let r = api.create("tok-ann", body).await;
        assert_eq!(
            (r.status, r.code()),
            (422, "validation_failed"),
            "{}",
            r.body
        );
        assert!(
            r.body["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["pointer"] == pointer),
            "{}",
            r.body
        );
    }
    let r = api
        .create(
            "tok-ann",
            json!({"title":"Canceled","status":"canceled","cancel_reason":"duplicate"}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["cancel_reason"], "duplicate");
    let r = api
        .patch("tok-ann", "T-1", &[], json!({"parent":"T-1"}))
        .await;
    assert_eq!(r.status, 422);
    assert_eq!(r.body["errors"][0]["pointer"], "/parent");
    let r = api
        .patch(
            "tok-ann",
            "T-1",
            &[],
            json!({"status":"todo","due_date":null,"assignee_id":null,"custom":{"kind":null}}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body["cancel_reason"].is_null());
    let r = api
        .create("tok-ann", json!({"title":"Unknown","not_a_field":true}))
        .await;
    assert_eq!((r.status, r.code()), (400, "unknown_field"));
}

#[tokio::test]
async fn current_if_none_match_always_gets_200_and_refreshes_derived_fields() {
    let api = Api::new().await;
    api.create_ok("Parent").await;
    let c = api
        .create("tok-ann", json!({"title":"Child","parent":"T-1"}))
        .await;
    assert_eq!(c.status, 201, "{}", c.body);
    let r = api
        .get_with("tok-ann", "T-1", &[("If-None-Match", "\"1\"")])
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["children"], json!({"total":1,"done":0}));
    api.patch("tok-ann", "T-2", &[], json!({"status":"done"}))
        .await;
    let r = api
        .get_with("tok-ann", "T-1", &[("If-None-Match", "\"1\"")])
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["children"]["done"], 1);
}

#[tokio::test]
async fn creator_and_admin_delete_restore_and_archive_routes() {
    let api = Api::new().await;
    api.create_ok("Lifecycle").await;
    let r = api.delete("tok-bob", "T-1", &[]).await;
    assert_eq!((r.status, r.code()), (403, "forbidden"));
    for verb in ["archive", "unarchive"] {
        let r = api
            .call(
                "tok-ann",
                "POST",
                &format!("{ONE}:{verb}"),
                &format!("{TASKS}/T-1:{verb}"),
                &[],
                None,
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
    }
    assert_eq!(api.delete("tok-ann", "T-1", &[]).await.status, 204);
    assert_eq!(api.get("tok-ann", "T-1").await.status, 404);
    let r = api
        .call(
            "tok-ann",
            "POST",
            &format!("{ONE}:restore"),
            &format!("{TASKS}/T-1:restore"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(api.delete("tok-admin", "T-1", &[]).await.status, 204);
    api.fx
        .clock
        .advance(jiff::SignedDuration::from_secs(30 * 86400 + 1));
    let r = api
        .call(
            "tok-ann",
            "POST",
            &format!("{ONE}:restore"),
            &format!("{TASKS}/T-1:restore"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn create_replays_with_http_idempotency_key_without_a_second_write() {
    let api = Api::with_idempotency().await;
    let r = api
        .create_with(
            "tok-ann",
            &[("Idempotency-Key", "fictional-create-1")],
            json!({"title":"Once"}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let again = api
        .create_with(
            "tok-ann",
            &[("Idempotency-Key", "fictional-create-1")],
            json!({"title":"Once"}),
        )
        .await;
    assert_eq!(again.status, 201, "{}", again.body);
    assert_eq!(again.body, r.body);
    assert_eq!(again.header("idempotent-replayed"), "true");
    assert_eq!(api.fx.count().await, 1);
}

#[tokio::test]
async fn disabled_routes_return_the_detail_then_work_when_reenabled() {
    let api = Api::new().await;
    api.fx.gate(false).await;
    for (method, template, uri, body) in [
        ("POST", TASKS, TASKS, Some(json!({"title":"Valid"}))),
        ("GET", ONE, "/api/v1/tasks/T-1", None),
        (
            "PATCH",
            ONE,
            "/api/v1/tasks/T-1",
            Some(json!({"title":"Valid"})),
        ),
        ("DELETE", ONE, "/api/v1/tasks/T-1", None),
        (
            "POST",
            "/api/v1/tasks/{key}:restore",
            "/api/v1/tasks/T-1:restore",
            None,
        ),
    ] {
        let r = api.call("tok-ann", method, template, uri, &[], body).await;
        assert_eq!(
            (r.status, r.code()),
            (503, "service_unavailable"),
            "{}",
            r.body
        );
        assert_eq!(r.body["detail"], "The tasks module is turned off.");
    }
    api.fx.gate(true).await;
    assert_eq!(
        api.create("tok-ann", json!({"title":"On"})).await.status,
        201
    );
}

#[tokio::test]
async fn labels_create_list_update_and_refusals() {
    let api = Api::new().await;
    let path = "/api/v1/tasks/labels";
    let r = api
        .call(
            "tok-ann",
            "POST",
            path,
            path,
            &[],
            Some(json!({"name":"Backend","color":"#123456"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap();
    let duplicate = api
        .call(
            "tok-ann",
            "POST",
            path,
            path,
            &[],
            Some(json!({"name":"BACKEND","color":"#654321"})),
        )
        .await;
    assert_eq!((duplicate.status, duplicate.code()), (409, "conflict"));
    let uri = format!("{path}/{id}");
    let template = "/api/v1/tasks/labels/{id}";
    let r = api
        .call(
            "tok-ann",
            "PATCH",
            template,
            &uri,
            &[],
            Some(json!({"name":"New"})),
        )
        .await;
    assert_eq!(r.status, 403);
    let r = api
        .call(
            "tok-admin",
            "PATCH",
            template,
            &uri,
            &[],
            Some(json!({"name":"Platform","color":"#abcdef"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["name"], "Platform");
    let listed = api.call("tok-ann", "GET", path, path, &[], None).await;
    assert_eq!(listed.status, 200);
    assert_eq!(listed.body.as_array().unwrap().len(), 1);
    let r = api
        .call(
            "tok-guest",
            "POST",
            path,
            path,
            &[],
            Some(json!({"name":"No","color":"#123456"})),
        )
        .await;
    assert_eq!(r.status, 403);
    let r = api
        .call(
            "tok-admin",
            "PATCH",
            template,
            &format!("{path}/{}", uuid::Uuid::now_v7()),
            &[],
            Some(json!({"name":"Missing"})),
        )
        .await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn labels_merge_replaces_membership_bumps_versions_and_emits_changes() {
    let api = Api::new().await;
    let made = api
        .create(
            "tok-ann",
            json!({"title":"Tagged","labels":["Old","Target"]}),
        )
        .await;
    assert_eq!(made.status, 201, "{}", made.body);
    let labels = made.body["labels"].as_array().unwrap();
    let old = labels.iter().find(|l| l["name"] == "Old").unwrap()["id"]
        .as_str()
        .unwrap();
    let target = labels.iter().find(|l| l["name"] == "Target").unwrap()["id"]
        .as_str()
        .unwrap();
    let template = "/api/v1/tasks/labels/{id}:merge";
    let uri = format!("/api/v1/tasks/labels/{old}:merge");
    let r = api
        .call(
            "tok-ann",
            "POST",
            template,
            &uri,
            &[],
            Some(json!({"target_id":target})),
        )
        .await;
    assert_eq!(r.status, 403);
    let r = api
        .call(
            "tok-admin",
            "POST",
            template,
            &uri,
            &[],
            Some(json!({"target_id":target})),
        )
        .await;
    assert_eq!(r.status, 204, "{}", r.body);
    let now = api.get("tok-ann", "T-1").await;
    assert_eq!(now.body["version"], 2);
    assert_eq!(now.body["labels"].as_array().unwrap().len(), 1);
    assert_eq!(now.body["labels"][0]["name"], "Target");
    let events = api.fx.events("tasks.task.updated").await;
    assert_eq!(events.len(), 1);
    let r = api
        .call(
            "tok-admin",
            "POST",
            template,
            &format!("/api/v1/tasks/labels/{}:merge", uuid::Uuid::now_v7()),
            &[],
            Some(json!({"target_id":target})),
        )
        .await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn types_include_fields_templates_admin_update_and_unknown_id() {
    let api = Api::new().await;
    let path = "/api/v1/tasks/types";
    let r = api.call("tok-ann", "GET", path, path, &[], None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let types = r.body.as_array().unwrap();
    assert_eq!(types.len(), 6);
    assert_eq!(types[0]["key"], "dev");
    assert_eq!(types[0]["fields"].as_array().unwrap().len(), 3);
    assert!(
        types[0]["template_md"]
            .as_str()
            .unwrap()
            .contains("## Problem")
    );
    let template = "/api/v1/tasks/types/{key}";
    let uri = "/api/v1/tasks/types/dev";
    let r = api
        .call(
            "tok-ann",
            "PATCH",
            template,
            uri,
            &[],
            Some(json!({"label":"Code"})),
        )
        .await;
    assert_eq!(r.status, 403);
    let r = api
        .call(
            "tok-admin",
            "PATCH",
            template,
            uri,
            &[],
            Some(json!({"label":"Code","color":"#123456","archived":true})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["label"], "Code");
    assert!(r.body["archived_at"].is_string());
    let r = api
        .create("tok-ann", json!({"title":"Archived type"}))
        .await;
    assert_eq!(r.status, 422);
    assert_eq!(r.body["errors"][0]["pointer"], "/type");
    let r = api
        .call(
            "tok-admin",
            "PATCH",
            template,
            "/api/v1/tasks/types/missing",
            &[],
            Some(json!({"label":"Missing"})),
        )
        .await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn catalog_routes_obey_the_kill_switch_and_module_scopes() {
    let api = Api::new().await;
    api.fx.gate(false).await;
    for suffix in ["labels", "types"] {
        let path = format!("/api/v1/tasks/{suffix}");
        let r = api.call("tok-ann", "GET", &path, &path, &[], None).await;
        assert_eq!(r.status, 503);
        assert_eq!(r.body["detail"], "The tasks module is turned off.");
    }
    api.fx.gate(true).await;
    let r = api
        .call(
            "tok-other-module",
            "GET",
            "/api/v1/tasks/types",
            "/api/v1/tasks/types",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 403);
}

#[tokio::test]
async fn create_replay_checks_parent_access_after_its_acl_narrows() {
    let api = Api::with_idempotency().await;
    let parent = api.create_ok("Parent").await;
    let body = json!({"title":"Child","parent":"T-1"});
    let first = api
        .create_with(
            "tok-ann",
            &[("Idempotency-Key", "fictional-child")],
            body.clone(),
        )
        .await;
    assert_eq!(first.status, 201, "{}", first.body);
    assert_eq!(first.body["parent"], "T-1");
    let id: uuid::Uuid = parent["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("UPDATE tasks.task SET visibility='restricted',acl_principals=$2 WHERE id=$1")
        .bind(id)
        .bind(vec![user(2).as_uuid()])
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET visibility='restricted',acl_principals=$2 WHERE id=$1")
        .bind(id)
        .bind(vec![user(2).as_uuid()])
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let replay = api
        .create_with("tok-ann", &[("Idempotency-Key", "fictional-child")], body)
        .await;
    assert_eq!(
        (replay.status, replay.code()),
        (409, "conflict"),
        "a cached parent key cannot outlive access: {}",
        replay.body
    );
}

#[tokio::test]
async fn merged_labels_cannot_be_reintroduced_by_inline_creation() {
    let api = Api::new().await;
    let made = api
        .create(
            "tok-ann",
            json!({"title":"Tagged","labels":["Old","Target"]}),
        )
        .await;
    assert_eq!(made.status, 201, "{}", made.body);
    let labels = made.body["labels"].as_array().unwrap();
    let source = labels.iter().find(|l| l["name"] == "Old").unwrap()["id"]
        .as_str()
        .unwrap();
    let target = labels.iter().find(|l| l["name"] == "Target").unwrap()["id"]
        .as_str()
        .unwrap();
    let r = api
        .call(
            "tok-admin",
            "POST",
            "/api/v1/tasks/labels/{id}:merge",
            &format!("/api/v1/tasks/labels/{source}:merge"),
            &[],
            Some(json!({"target_id":target})),
        )
        .await;
    assert_eq!(r.status, 204, "{}", r.body);
    let r = api
        .create(
            "tok-ann",
            json!({"title":"Cannot revive the source","labels":["OLD"]}),
        )
        .await;
    assert_eq!(
        (r.status, r.code()),
        (422, "validation_failed"),
        "{}",
        r.body
    );
    assert_eq!(r.body["errors"][0]["pointer"], "/labels");
    assert_eq!(
        api.fx.count().await,
        1,
        "the failed create rolls back its task and graph writes"
    );
}
