//! The checks before a move through the admin routes (plan D5, D7, D13, D14): the sign-in check
//! with names, deactivation, the worktree-runner check and its decisions, the key self-check, the
//! estimate and what pauses. Admin and step-up for writes; members refused.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::fx::{Browser, World, browser};
use crate::support::{TOM, body_json, send};

const NEW: &str = "https://new.wrapt.example";
const CHECKS: &str = "/api/v1/admin/move/checks";

pub fn facts(password: bool) -> Value {
    json!({"file_providers": [],
           "sign_in": {"password": password, "passkey": false, "magic_link": false}})
}

pub async fn call(
    w: &World,
    who: &Browser,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let response = send(&w.http, who.req(method, path, body), None).await;
    let status = response.status();
    (status, body_json(response).await)
}

pub async fn get(w: &World, path: &str) -> (StatusCode, Value) {
    call(w, &w.maya, "GET", path, None).await
}

pub async fn post(w: &World, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    call(w, &w.maya, "POST", path, body).await
}

async fn tom(w: &World) -> Browser {
    browser(&w.t, &w.http, TOM).await
}

fn person<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["sign_in"]["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("{name} is not in {body}"))
}

#[tokio::test]
async fn the_checks_need_a_draft_with_a_connected_target() {
    let w = World::new().await;
    let (status, body) = get(&w, CHECKS).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "not_draft");
    // A draft with no target yet (connect has not run).
    w.attempt().await;
    let (status, body) = get(&w, CHECKS).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "no_target");
}

#[tokio::test]
async fn the_sign_in_check_names_people_and_password_on_keeps_them_working() {
    let w = World::new().await;
    w.draft_with_target(NEW, facts(true)).await;
    let (status, body) = get(&w, CHECKS).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["target_origin"], NEW);
    // Names, with their role and what they sign in with: never a bare id as the label.
    let maya = person(&body, "Maya Lind");
    assert_eq!(maya["role"], "admin");
    assert_eq!(maya["way_in"], "keeps_working");
    assert_eq!(maya["method"]["kind"], "password");
    assert_eq!(person(&body, "Tom Becker")["role"], "member");
    assert_eq!(body["sign_in"]["blocks"], false);
    assert_eq!(body["sign_in"]["password_on_after_move"], true);
    assert_eq!(body["passes"], true, "{body}");

    // The estimate, what pauses and what does not move.
    let estimate = &body["estimate"];
    assert!(estimate["database_bytes"].as_u64().unwrap() > 0);
    assert_eq!(
        estimate["buckets"].as_array().unwrap().len(),
        wrapt_app::relocation::storage::suffix::MOVED.len(),
        "{estimate}"
    );
    assert!(estimate["downtime_minutes"].as_u64().unwrap() >= 2);
    assert_eq!(
        estimate["total_bytes"].as_u64().unwrap(),
        estimate["database_bytes"].as_u64().unwrap()
            + estimate["plugin_store_bytes"].as_u64().unwrap()
            + estimate["buckets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["bytes"].as_u64().unwrap())
                .sum::<u64>()
    );
    assert!(
        body["pauses"]["connected_people"].as_u64().unwrap() >= 1,
        "Maya is connected"
    );
    let not_moved: Vec<&str> = body["does_not_move"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["kind"].as_str().unwrap())
        .collect();
    assert!(not_moved.contains(&"browser_sessions") && not_moved.contains(&"file_settings"));
    // The key check carries names and statuses, never a key or a check value.
    let text = body.to_string();
    assert!(!text.contains("development-email-pepper") && !text.contains("RFQ3Yy1k"));
    assert_eq!(body["keys"]["passes"], true);
}

#[tokio::test]
async fn password_off_at_the_target_blocks_everyone_and_deactivating_unblocks_one_person() {
    let w = World::new().await;
    w.draft_with_target(NEW, facts(false)).await;
    let (_, body) = get(&w, CHECKS).await;
    assert_eq!(person(&body, "Tom Becker")["way_in"], "blocked");
    assert_eq!(person(&body, "Maya Lind")["way_in"], "blocked");
    assert_eq!(body["sign_in"]["blocks"], true);
    assert_eq!(body["sign_in"]["admin_has_way_in"], false);
    assert_eq!(body["passes"], false);

    // The route takes the person's id (the page holds it, the label is the name).
    let tom_id = person(&body, "Tom Becker")["user_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, done) = post(
        &w,
        &format!("/api/v1/admin/move/people/{tom_id}:deactivate"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "deactivated");
    let (_, body) = get(&w, CHECKS).await;
    assert!(
        body["sign_in"]["people"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["name"] != "Tom Becker")
    );

    // Identity refuses the last admin.
    let maya_id = person(&body, "Maya Lind")["user_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, refused) = post(
        &w,
        &format!("/api/v1/admin/move/people/{maya_id}:deactivate"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (_, body) = get(&w, CHECKS).await;
    assert_eq!(person(&body, "Maya Lind")["way_in"], "blocked");
}

#[tokio::test]
async fn members_are_refused_and_a_write_needs_a_recent_sign_in() {
    let w = World::new().await;
    w.draft_with_target(NEW, facts(true)).await;
    let tom = tom(&w).await;
    let someone = Uuid::now_v7();
    for (method, path, body) in [
        ("GET", CHECKS.to_owned(), None),
        (
            "POST",
            format!("/api/v1/admin/move/providers/{someone}:test"),
            None,
        ),
        (
            "POST",
            "/api/v1/admin/move/threads/TH-1:decide".to_owned(),
            Some(json!({"decision": "end"})),
        ),
        (
            "POST",
            format!("/api/v1/admin/move/people/{someone}:deactivate"),
            None,
        ),
    ] {
        let (status, body) = call(&w, &tom, method, &path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }
    // An admin whose sign-in is old gets the step-up answer on every write, and may still read.
    w.t.clock.advance(jiff::SignedDuration::from_secs(3 * 3600));
    let (status, body) = post(
        &w,
        &format!("/api/v1/admin/move/people/{someone}:deactivate"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "step_up_required");
    let (status, _) = post(
        &w,
        "/api/v1/admin/move/threads/TH-1:decide",
        Some(json!({"decision": "end"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = get(&w, CHECKS).await;
    assert_eq!(status, StatusCode::OK);
}

/// A thread of Maya's on a worktree runner: a thread on the default runner whose profile is
/// then pointed at a `host` profile (creating a host profile needs the server file's switch).
async fn host_thread(w: &World, goal: &str) -> String {
    sqlx::query(
        "WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), \
              p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) \
         INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.runner_profile (name, kind, enabled, backend_identity) \
         VALUES ('hostp', 'host', true, 'host:laptop.example') ON CONFLICT DO NOTHING",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    // A Claude account: a thread for a person with none is refused (OS5b-1).
    crate::support::claude_account(&w.t).await;
    let (status, thread) = post(
        w,
        "/api/v1/threads",
        Some(json!({"goal": goal, "project": "default"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{thread}");
    let key = thread["key"].as_str().unwrap().to_owned();
    sqlx::query("UPDATE threads.thread SET requested_runner = 'hostp' WHERE number = $1")
        .bind(key.trim_start_matches("TH-").parse::<i64>().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    // The account was only needed to start the thread; its sealed credential would fail the
    // move's key check of a server with no seat key.
    crate::support::remove_claude_account(&w.t).await;
    key
}

async fn thread_status(w: &World, key: &str) -> String {
    sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
        .bind(key.trim_start_matches("TH-").parse::<i64>().unwrap())
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_open_host_thread_blocks_the_start_until_decided_and_the_freeze_ends_or_leaves_it() {
    let w = World::new().await;
    let attempt = w.draft_with_target(NEW, facts(true)).await;
    let ended = host_thread(&w, "ship the worktree change").await;
    let kept = host_thread(&w, "keep the notes branch").await;

    let (_, body) = get(&w, CHECKS).await;
    let threads = body["worktree"]["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 2, "{body}");
    assert_eq!(threads[0]["owner_name"], "Maya Lind");
    assert!(!threads[0]["title"].as_str().unwrap().is_empty());
    assert_eq!(body["worktree"]["undecided"], 2);
    assert_eq!(body["worktree"]["passes"], false);
    assert_eq!(
        body["passes"], false,
        "the start is refused until every thread has a decision"
    );

    // Decisions: unknown thread, bad decision, then the two real ones.
    let (status, _) = post(
        &w,
        "/api/v1/admin/move/threads/TH-999:decide",
        Some(json!({"decision": "end"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = post(
        &w,
        &format!("/api/v1/admin/move/threads/{ended}:decide"),
        Some(json!({"decision": "burn"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, done) = post(
        &w,
        &format!("/api/v1/admin/move/threads/{ended}:decide"),
        Some(json!({"decision": "end"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let (_, body) = get(&w, CHECKS).await;
    assert_eq!(body["worktree"]["undecided"], 1);
    assert_eq!(body["passes"], false);
    post(
        &w,
        &format!("/api/v1/admin/move/threads/{kept}:decide"),
        Some(json!({"decision": "leave_suspended"})),
    )
    .await;
    let (_, body) = get(&w, CHECKS).await;
    assert_eq!(body["worktree"]["passes"], true);
    assert_eq!(body["passes"], true, "{body}");
    assert_eq!(body["worktree"]["threads"][0]["decision"], "end");

    // "End" ends it at the freeze; "leave" leaves it suspended; Cancel changes neither back.
    assert_ne!(thread_status(&w, &ended).await, "done");
    w.freeze(attempt).await;
    assert_eq!(thread_status(&w, &ended).await, "done");
    assert_eq!(thread_status(&w, &kept).await, "suspended");
    w.cancel(attempt).await;
    assert_eq!(thread_status(&w, &ended).await, "done");
    assert_eq!(thread_status(&w, &kept).await, "suspended");
}

#[tokio::test]
async fn a_key_that_cannot_open_its_store_blocks_the_start() {
    let w = World::with_config(&[], |c| c.integrations.local_master_key = None).await;
    w.draft_with_target(NEW, facts(true)).await;
    let mut conn = w.t.test.admin().acquire().await.unwrap();
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO integrations.credential (id, connection_id, kind, version, active, ciphertext, nonce, \
         wrapped_dek, kms_key_arn, enc_version, created_at) \
         VALUES ($1, $2, 'api_key', 1, true, $3, $4, $5, 'local:00000000', 1, now())",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(vec![1_u8; 32])
    .bind(vec![2_u8; 12])
    .bind(vec![3_u8; 60])
    .execute(&mut *conn)
    .await
    .unwrap();
    drop(conn);
    let (status, body) = get(&w, CHECKS).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["keys"]["passes"], false);
    assert_eq!(body["passes"], false);
    let failed: Vec<&Value> = body["keys"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|k| k["stores"].as_array().unwrap())
        .filter(|s| s["status"] == "failed")
        .collect();
    assert_eq!(failed.len(), 1, "{body}");
    assert_eq!(failed[0]["name"], "integrations.credential");
    assert!(
        failed[0]["reason"]
            .as_str()
            .unwrap()
            .contains("no key is configured")
    );
}

#[tokio::test]
async fn a_copy_that_does_not_fit_on_the_new_server_is_refused_before_anything_stops() {
    let w = World::new().await;
    let mut says = facts(true);
    says["computer"] = json!({"platform": "x86_64-unknown-linux-gnu", "protocol": 0,
                              "files": {"id": 1, "free": 900_000_000}});
    w.draft_with_target(NEW, says).await;
    // The files of this server are in an object store.
    let (_, estimate) = get(&w, CHECKS).await;
    assert_eq!(estimate["estimate"]["space_unknown"], true);
    assert_eq!(estimate["estimate"]["database_space_unknown"], true);
    let (status, body) = post(&w, "/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "no_space");
    let detail = body["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("The new server has 900 MB free where its files are"),
        "{detail}"
    );

    // There is room for the copy, and for the database, but not for both.
    let size = &estimate["estimate"]["database_bytes"];
    let free = 1_000_000_000 + size.as_u64().unwrap() * 3 / 2;
    let disk = json!({"id": 1, "free": free});
    let computer = json!({"platform": "x86_64-unknown-linux-gnu", "protocol": 0,
                          "files": disk, "database": disk});
    sqlx::query(
        "UPDATE relocation.attempt \
         SET target_facts = jsonb_set(target_facts, '{computer}', $1)",
    )
    .bind(computer)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let (_, body) = get(&w, CHECKS).await;
    assert_eq!(body["estimate"]["database_space_unknown"], false, "{body}");
    let (status, body) = post(&w, "/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "no_space");
    let detail = body["detail"].as_str().unwrap();
    assert!(detail.contains("the copy and the database"), "{detail}");
    let (_, body) = get(&w, "/api/v1/admin/move").await;
    assert_eq!(body["attempt"]["state"], "draft", "{body}");
}
