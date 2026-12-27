//! PJ3 T4 (ADR-0112): `POST /tasks/{key}:moveToProject`. Two fictional projects (`alpha`, `beta`).
//! `tok-pa` reaches alpha, `tok-pb` beta, `tok-pab` both.

use crate::support::http::{Api, Reply};
use serde_json::{Value, json};
use uuid::Uuid;

const TEMPLATE: &str = "/api/v1/tasks/{key}:moveToProject";

async fn mv(api: &Api, token: &str, key: &str, body: Value) -> Reply {
    api.call(
        token,
        "POST",
        TEMPLATE,
        &format!("/api/v1/tasks/{key}:moveToProject"),
        &[],
        Some(body),
    )
    .await
}

async fn made(api: &Api, token: &str, body: Value) -> String {
    let r = api.create(token, body).await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body["key"].as_str().unwrap().to_owned()
}

async fn project_of(api: &Api, key: &str) -> (Option<Uuid>, Option<Uuid>) {
    let number: i64 = key.trim_start_matches("T-").parse().unwrap();
    let row: Option<Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM tasks.task WHERE number=$1")
            .bind(number)
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    let graph: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE prefix='T' AND number=$1")
            .bind(number)
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    (row, graph)
}

async fn updates(api: &Api) -> Vec<(String, Value)> {
    sqlx::query_as::<_, (String, Value)>(
        "SELECT subject_ref, acl FROM events.outbox WHERE type='tasks.task.updated' ORDER BY occurred_at, id",
    )
    .fetch_all(api.fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_move_needs_membership_in_both_projects() {
    let api = Api::new().await;
    let key = made(
        &api,
        "tok-pab",
        json!({"title": "Moving", "project": "alpha"}),
    )
    .await;
    // a member of the source only cannot reach the target: the same 404 as an unknown project
    for (token, target) in [("tok-pa", "beta"), ("tok-pa", "nowhere")] {
        let r = mv(&api, token, &key, json!({"project": target})).await;
        assert_eq!(r.status, 404, "{token} {target}: {}", r.body);
    }
    // a member of the target only cannot see the task
    let r = mv(&api, "tok-pb", &key, json!({"project": "beta"})).await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(project_of(&api, &key).await.0, Some(api.alpha));
    // a member of both moves it, by slug or by id
    let r = mv(&api, "tok-pab", &key, json!({"project": "beta"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["project"]["slug"], "beta");
    assert_eq!(r.body["key"], json!(key), "the key is kept");
    assert_eq!(
        project_of(&api, &key).await,
        (Some(api.beta), Some(api.beta))
    );
    let r = mv(&api, "tok-pab", &key, json!({"project": api.alpha})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["project"]["slug"], "alpha");
}

#[tokio::test]
async fn a_destination_only_member_reads_and_edits_the_moved_task() {
    let api = Api::new().await;
    let key = made(&api, "tok-pa", json!({"title": "Moving"})).await;
    assert_eq!(api.get("tok-pb", &key).await.status, 404);
    let r = mv(&api, "tok-padmin", &key, json!({"project": "beta"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(api.get("tok-pb", &key).await.status, 200);
    assert_eq!(api.get("tok-pa", &key).await.status, 404);
    let version = api.get("tok-pb", &key).await.body["version"].to_string();
    let r = api
        .patch(
            "tok-pb",
            &key,
            &[("If-Match", &format!("\"{version}\""))],
            json!({"title": "Edited in beta"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn the_acl_is_kept_and_a_principal_outside_the_target_loses_sight() {
    let api = Api::new().await;
    // user 1 (alpha only) and user 2 (both) are on the restricted task
    let key = made(
        &api,
        "tok-pab",
        json!({"title": "Secret", "project": "alpha", "visibility": "restricted",
               "principals": [crate::support::user(1), crate::support::user(2)]}),
    )
    .await;
    assert_eq!(api.get("tok-pa", &key).await.status, 200);
    let before: Vec<Uuid> = sqlx::query_scalar(
        "SELECT unnest(acl_principals) FROM tasks.task WHERE number=1 ORDER BY 1",
    )
    .fetch_all(api.fx.test.admin())
    .await
    .unwrap();
    let r = mv(&api, "tok-pab", &key, json!({"project": "beta"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let after: Vec<Uuid> = sqlx::query_scalar(
        "SELECT unnest(acl_principals) FROM tasks.task WHERE number=1 ORDER BY 1",
    )
    .fetch_all(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(before, after, "ACL entries stay");
    assert_eq!(api.get("tok-pab", &key).await.status, 200);
    assert_eq!(
        api.get("tok-pa", &key).await.status,
        404,
        "an ACL principal who is not a member of the target loses sight"
    );
    // the beta-only member is not on the ACL either
    assert_eq!(api.get("tok-pb", &key).await.status, 404);
}

#[tokio::test]
async fn the_subtree_moves_together_and_only_a_root_task_moves() {
    let api = Api::new().await;
    let root = made(
        &api,
        "tok-pab",
        json!({"title": "Root", "project": "alpha"}),
    )
    .await;
    let child = made(&api, "tok-pab", json!({"title": "Child", "parent": root})).await;
    let other = made(
        &api,
        "tok-pab",
        json!({"title": "Other", "project": "alpha"}),
    )
    .await;
    let r = mv(&api, "tok-pab", &child, json!({"project": "beta"})).await;
    assert_eq!(
        (r.status, r.code()),
        (422, "validation_failed"),
        "{}",
        r.body
    );
    assert_eq!(r.body["errors"][0]["code"], "tasks.move_root_only");
    assert_eq!(project_of(&api, &child).await.0, Some(api.alpha));
    let r = mv(&api, "tok-pab", &root, json!({"project": "beta"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    for key in [&root, &child] {
        assert_eq!(
            project_of(&api, key).await,
            (Some(api.beta), Some(api.beta)),
            "{key}"
        );
    }
    assert_eq!(project_of(&api, &other).await.0, Some(api.alpha));
    // the sub-task still hangs under its parent
    let c = api.get("tok-pab", &child).await;
    assert_eq!(c.body["project"]["slug"], "beta");
    assert_eq!(c.body["parent"], json!(root));
}

#[tokio::test]
async fn the_task_lands_on_top_of_the_target_column_and_keeps_its_relations() {
    let api = Api::new().await;
    let blocker = made(
        &api,
        "tok-pab",
        json!({"title": "Blocker", "project": "alpha"}),
    )
    .await;
    let moving = made(
        &api,
        "tok-pab",
        json!({"title": "Moving", "project": "alpha"}),
    )
    .await;
    let resident = made(
        &api,
        "tok-pab",
        json!({"title": "Resident", "project": "beta"}),
    )
    .await;
    let r = api
        .call(
            "tok-pab",
            "POST",
            "/api/v1/tasks/{key}/relations",
            &format!("/api/v1/tasks/{blocker}/relations"),
            &[],
            Some(json!({"kind": "blocks", "target": moving})),
        )
        .await;
    assert!(r.status < 300, "{}", r.body);
    let rank = |key: &str| {
        let n: i64 = key.trim_start_matches("T-").parse().unwrap();
        let api = &api;
        async move {
            sqlx::query_scalar::<_, String>("SELECT rank FROM tasks.task WHERE number=$1")
                .bind(n)
                .fetch_one(api.fx.test.admin())
                .await
                .unwrap()
        }
    };
    let r = mv(&api, "tok-pab", &moving, json!({"project": "beta"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        rank(&moving).await < rank(&resident).await,
        "top of the column"
    );
    let relations: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.relation")
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(relations, 1, "relations are kept");
    assert_eq!(r.body["version"], json!(2));
}

#[tokio::test]
async fn a_catalog_mismatch_is_a_409_naming_it_and_drop_labels_removes_only_labels() {
    let api = Api::new().await;
    let key = made(
        &api,
        "tok-pab",
        json!({"title": "Labelled", "project": "alpha", "labels": ["bug"]}),
    )
    .await;
    let r = mv(&api, "tok-pab", &key, json!({"project": "beta"})).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["errors"][0]["code"], "tasks.move_catalog_mismatch");
    assert!(
        r.body["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("bug")
    );
    assert_eq!(
        project_of(&api, &key).await.0,
        Some(api.alpha),
        "nothing moved"
    );
    let r = mv(
        &api,
        "tok-pab",
        &key,
        json!({"project": "beta", "drop_labels": true}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["labels"], json!([]));
    assert_eq!(project_of(&api, &key).await.0, Some(api.beta));
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.label WHERE name='bug'")
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(kept, 1, "the label of the source project stays there");
}

#[tokio::test]
async fn a_type_that_belongs_to_another_project_is_a_mismatch_even_with_drop_labels() {
    let api = Api::new().await;
    // Alpha is seeded by its first task; the extra type is added to its own catalog afterwards.
    let seeded = made(&api, "tok-pab", json!({"title": "Dev", "project": "alpha"})).await;
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,project_id) VALUES ('design','Design','#111111','pen',50,$1)")
        .bind(api.alpha)
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let key = made(
        &api,
        "tok-pab",
        json!({"title": "Typed", "project": "alpha", "type": "design"}),
    )
    .await;
    let r = mv(
        &api,
        "tok-pab",
        &key,
        json!({"project": "beta", "drop_labels": true}),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["errors"][0]["code"], "tasks.move_catalog_mismatch");
    assert!(
        r.body["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("design")
    );
    // every project has its own copy of the seed catalog (beta is seeded by the move): a plain
    // `dev` task moves
    assert_eq!(
        mv(&api, "tok-pab", &seeded, json!({"project": "beta"}))
            .await
            .status,
        200
    );
}

#[tokio::test]
async fn the_event_is_stamped_with_the_destination_only_and_a_repeat_is_a_no_op() {
    let api = Api::new().await;
    let root = made(
        &api,
        "tok-pab",
        json!({"title": "Root", "project": "alpha"}),
    )
    .await;
    let child = made(&api, "tok-pab", json!({"title": "Child", "parent": root})).await;
    let before = updates(&api).await.len();
    let r = mv(&api, "tok-pab", &root, json!({"project": "beta"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let all = updates(&api).await;
    let fresh = &all[before..];
    assert_eq!(fresh.len(), 2, "one updated event per moved task");
    for (subject, acl) in fresh {
        assert!([&root, &child].contains(&subject), "{subject}");
        assert_eq!(acl["project_id"], json!(api.beta), "{acl}");
        assert!(
            acl["also_projects"].as_array().is_none_or(Vec::is_empty),
            "no also_projects: {acl}"
        );
    }
    let changes: Value = sqlx::query_scalar(
        "SELECT payload->'changes' FROM events.outbox WHERE type='tasks.task.updated' AND subject_ref=$1 ORDER BY occurred_at DESC, id DESC LIMIT 1",
    )
    .bind(&root)
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(changes["project"]["from"], json!(api.alpha), "{changes}");
    assert_eq!(changes["project"]["to"], json!(api.beta), "{changes}");
    // the same target is a no-op: the same version, no new event
    let version = r.body["version"].clone();
    let again = mv(&api, "tok-pab", &root, json!({"project": "beta"})).await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.body["version"], version);
    assert_eq!(updates(&api).await.len(), all.len());
}

#[tokio::test]
async fn an_archived_target_and_a_module_off_in_the_target_are_refused() {
    let api = Api::new().await;
    let key = made(
        &api,
        "tok-pab",
        json!({"title": "Moving", "project": "alpha"}),
    )
    .await;
    let r = mv(&api, "tok-pab-boff", &key, json!({"project": "beta"})).await;
    assert_eq!(
        (r.status, r.code()),
        (404, "project.module_disabled"),
        "{}",
        r.body
    );
    api.fx.directory.archive(api.beta);
    let r = mv(&api, "tok-pab", &key, json!({"project": "beta"})).await;
    assert_eq!(
        (r.status, r.code()),
        (409, "project.archived"),
        "{}",
        r.body
    );
    assert_eq!(project_of(&api, &key).await.0, Some(api.alpha));
}

#[tokio::test]
async fn while_isolation_is_off_a_person_moves_between_projects() {
    let api = Api::new().await;
    let r = api.create("tok-ann", json!({"title": "Plain"})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let key = r.body["key"].as_str().unwrap().to_owned();
    let r = mv(&api, "tok-ann", &key, json!({"project": "beta"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["project"]["slug"], "beta");
    // an agent needs its expected version, as for every other write
    let r = mv(&api, "tok-agent", &key, json!({"project": "alpha"})).await;
    assert_eq!(r.status, 428, "{}", r.body);
    // a project is required
    let r = mv(&api, "tok-ann", &key, json!({})).await;
    assert!(r.status == 400 || r.status == 422, "{}", r.body);
}

/// A sub-task the caller cannot write stops the whole move, and nothing moves.
#[tokio::test]
async fn a_sub_task_the_caller_cannot_write_rejects_the_whole_move() {
    let api = Api::new().await;
    let root = made(
        &api,
        "tok-pab",
        json!({"title": "Root", "project": "alpha", "labels": []}),
    )
    .await;
    let open = made(&api, "tok-pab", json!({"title": "Open", "parent": root})).await;
    // the other person's restricted sub-task (user 1 only; the mover is user 2)
    let secret = made(
        &api,
        "tok-pa",
        json!({"title": "Secret", "parent": root, "visibility": "restricted",
               "principals": [crate::support::user(1)]}),
    )
    .await;
    assert_eq!(api.get("tok-pab", &secret).await.status, 404);
    let r = mv(&api, "tok-pab", &root, json!({"project": "beta"})).await;
    assert!(
        r.status == 403 || r.status == 404,
        "rejected, got {}: {}",
        r.status,
        r.body
    );
    for key in [&root, &open, &secret] {
        assert_eq!(
            project_of(&api, key).await,
            (Some(api.alpha), Some(api.alpha)),
            "{key} did not move"
        );
    }
}
