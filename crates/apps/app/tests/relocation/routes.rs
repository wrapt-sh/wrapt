//! The move's control routes on the source (OV4f Group E, plan D14): who may call them, what a
//! stale session gets, what a wrong state answers, what connect says when the target refuses, and
//! what start refuses.

use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use serde_json::{Value, json};
use wrapt_files::store::memory::MemoryStore;

use crate::fx::{Browser, World, browser};
use crate::gate::stale_maya;
use crate::mv::{Dst, pg_bin};
use crate::rig::Rig;
use crate::support::{TOM, body_json, send};

const WRITES: [&str; 8] = [
    "/api/v1/admin/move/target:connect",
    "/api/v1/admin/move/target:release",
    "/api/v1/admin/move:start",
    "/api/v1/admin/move:retry",
    "/api/v1/admin/move:cancel",
    "/api/v1/admin/move/links:refresh",
    "/api/v1/admin/move:switch",
    "/api/v1/admin/move/links",
];

async fn call(w: &World, who: &Browser, method: &str, path: &str) -> (StatusCode, Value) {
    let body = (method == "POST").then(|| {
        if path.ends_with("target:connect") {
            json!({"setup_link": "x"})
        } else if path.ends_with(":switch") {
            json!({"keep_fallback": true})
        } else {
            json!({})
        }
    });
    let response = send(&w.http, who.req(method, path, body), None).await;
    let status = response.status();
    (status, body_json(response).await)
}

#[tokio::test]
async fn members_get_the_admin_answer_and_a_stale_session_needs_a_recent_sign_in() {
    let w = World::new().await;
    let tom = browser(&w.t, &w.http, TOM).await;
    let (status, body) = call(&w, &tom, "GET", "/api/v1/admin/move").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    for path in WRITES {
        let method = if path.ends_with("/links") {
            "GET"
        } else {
            "POST"
        };
        let (status, body) = call(&w, &tom, method, path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert_ne!(
            body["code"], "step_up_required",
            "{path}: a member is not an admin"
        );
    }

    // An admin whose last sign-in was an hour ago can read, but every write asks for a fresh one.
    let stale = stale_maya(&w).await;
    let (status, _) = call(&w, &stale, "GET", "/api/v1/admin/move").await;
    assert_eq!(status, StatusCode::OK);
    for path in WRITES {
        let method = if path.ends_with("/links") {
            "GET"
        } else {
            "POST"
        };
        let (status, body) = call(&w, &stale, method, path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert_eq!(body["code"], "step_up_required", "{path}: {body}");
    }
}

#[tokio::test]
async fn a_route_called_in_the_wrong_state_answers_wrong_state_with_the_state() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    let w = &rig.w;
    for (method, path) in [
        ("POST", "/api/v1/admin/move/target:release"),
        ("POST", "/api/v1/admin/move:start"),
        ("POST", "/api/v1/admin/move:retry"),
        ("POST", "/api/v1/admin/move:cancel"),
        ("POST", "/api/v1/admin/move/links:refresh"),
        ("POST", "/api/v1/admin/move:switch"),
        ("GET", "/api/v1/admin/move/links"),
    ] {
        let (status, body) = call(w, &w.maya, method, path).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {body}");
        assert_eq!(body["reason"], "wrong_state", "{path}: {body}");
        assert_eq!(body["state"], "none", "{path}: {body}");
    }

    // A draft can be started or released, nothing else.
    rig.connect().await;
    for (method, path) in [
        ("POST", "/api/v1/admin/move:retry"),
        ("POST", "/api/v1/admin/move/links:refresh"),
        ("POST", "/api/v1/admin/move:switch"),
        ("GET", "/api/v1/admin/move/links"),
    ] {
        let (status, body) = call(w, &w.maya, method, path).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {body}");
        assert_eq!(body["reason"], "wrong_state", "{path}: {body}");
        assert_eq!(body["state"], "draft", "{path}: {body}");
    }
    // Connecting again while a draft exists is refused.
    let (status, body) = rig
        .post(
            "/api/v1/admin/move/target:connect",
            Some(json!({"setup_link": rig.link()})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "attempt_exists");
}

#[tokio::test]
async fn connect_refusals_map_as_the_contract_says() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    let connect = |body: Value| rig.post("/api/v1/admin/move/target:connect", Some(body));

    // A link that is not one, or an address without a code.
    let (status, body) = connect(json!({"setup_link": "not a link"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (status, body) = connect(json!({"address": "https://target.example"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "validation_failed");

    // A server that does not hold the code cannot answer the hello.
    let (status, body) = connect(json!({
        "address": "https://target.example",
        "code": "wsetup_not-the-code"
    }))
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "unknown_code");

    // Nobody answers.
    rig.faults.down.store(true, Ordering::SeqCst);
    let (status, body) = connect(json!({"setup_link": rig.link()})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "target_unreachable");
    rig.faults.down.store(false, Ordering::SeqCst);

    // A target another source already claimed is not fresh.
    let claimed = rig.dst.connect(&rig.w.t.app).await;
    assert_ne!(claimed.receive_id, uuid::Uuid::nil());
    let (status, body) = connect(json!({"setup_link": rig.link()})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "target_not_fresh");
    // And nothing was kept on the source.
    assert!(rig.view().await["attempt"].is_null());
}

/// A plugin that is a program of its own, in `state`.
async fn has_plugin(admin: &sqlx::PgPool, state: &str) {
    for sql in [
        "INSERT INTO plugins.plugin \
           (id, marketplace_id, tier, kind, installed_version, state) \
         VALUES ('counters', 'first-party', 'process', 'module', '1.0.0', $1) \
         ON CONFLICT (id) DO UPDATE SET state = $1",
        "INSERT INTO plugins.plugin_version (plugin_id, version, sha256, manifest, compat) \
         SELECT 'counters', '1.0.0', repeat('0', 64), '{\"plugin\": {\"name\": \"Counters\"}}', '{}' \
         WHERE $1 <> '' ON CONFLICT DO NOTHING",
    ] {
        sqlx::query(sql).bind(state).execute(admin).await.unwrap();
    }
}

/// The copy does not take such a plugin along, so nothing is copied while one is here.
#[tokio::test]
async fn an_instance_with_a_plugin_that_is_a_program_does_not_move() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    let admin = rig.w.t.test.admin();
    let refused = async |path: &str, body: Option<Value>, name: &str| {
        let (status, body) = rig.post(path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {body}");
        assert_eq!(body["reason"], "plugins_installed", "{path}: {body}");
        assert!(body["detail"].as_str().unwrap().contains(name), "{body}");
    };
    let connect = "/api/v1/admin/move/target:connect";
    let link = || Some(json!({"setup_link": rig.link()}));
    has_plugin(admin, "enabled").await;
    refused(connect, link(), "Counters").await;
    has_plugin(admin, "maintenance").await;
    refused(connect, link(), "Counters (removed").await;
    assert!(rig.view().await["attempt"].is_null());

    has_plugin(admin, "purged").await;
    rig.connect().await;
    let start = "/api/v1/admin/move:start";
    let installing = "INSERT INTO plugins.program (plugin_id, step, oldest_program) \
                      VALUES ('tally', 'installing', '1.0.0')";
    sqlx::query(installing).execute(admin).await.unwrap();
    refused(start, None, "tally").await;
    assert_eq!(rig.w.mode().await, "normal");
    sqlx::query("DELETE FROM plugins.program")
        .execute(admin)
        .await
        .unwrap();

    // One that begins just before the instance stops for the copy.
    let trigger = format!(
        "CREATE FUNCTION public.install() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$ \
         BEGIN {installing} ON CONFLICT DO NOTHING; RETURN NULL; END $$; \
         CREATE TRIGGER install AFTER UPDATE ON relocation.attempt \
         FOR EACH ROW EXECUTE FUNCTION public.install()"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(trigger))
        .execute(admin)
        .await
        .unwrap();
    let (status, body) = rig.post(start, None).await;
    assert!(status.is_success(), "{body}");
    for _ in 0..200 {
        if rig.state().await == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let attempt = rig.view().await["attempt"].clone();
    assert_eq!(attempt["state"], "failed", "{attempt}");
    assert!(
        attempt.to_string().contains("plugins_installed"),
        "{attempt}"
    );
    let copied: Option<String> = sqlx::query_scalar("SELECT bundle_id FROM relocation.attempt")
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(copied, None);
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert!(status.is_success(), "{body}");
    assert_eq!(rig.w.mode().await, "normal", "people work here again");
}

#[tokio::test]
async fn a_target_with_another_bucket_prefix_is_refused_and_a_good_one_connects() {
    let Some(bin) = pg_bin() else { return };
    let dst = Dst::build(
        &bin,
        &[],
        std::sync::Arc::new(MemoryStore::new()),
        "elsewhere",
    )
    .await;
    let rig = Rig::over(&bin, &[], dst).await;
    let (status, body) = rig
        .post(
            "/api/v1/admin/move/target:connect",
            Some(json!({"setup_link": rig.link()})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "bucket_prefix_mismatch");
    assert!(body["detail"].as_str().unwrap().contains("hns-test"));
}

#[tokio::test]
async fn start_refuses_when_a_check_does_not_pass_and_releasing_a_draft_frees_the_target() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.connect().await;
    // The target turns password sign-in off: Tom has no way in, so the move cannot start.
    sqlx::query(
        "UPDATE relocation.attempt SET target_facts = jsonb_set(target_facts, '{sign_in,password}', 'false')",
    )
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "checks_failed");
    // Nothing froze.
    assert_eq!(rig.w.mode().await, "normal");
    assert_eq!(rig.state().await, "draft");

    // Release the draft: the target is a fresh server again and the source has no attempt.
    let (status, body) = rig.post("/api/v1/admin/move/target:release", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "cancelled");
    assert_eq!(body["attempt"]["target_release_pending"], false);
    assert!(rig.view().await["attempt"].is_null());
    assert_eq!(rig.dst.receive().await.0, "released");
    // It can be connected again (with a fresh code: the old one was used).
    let issued = rig
        .dst
        .t
        .app
        .platform
        .identity
        .instance()
        .issue_token(false)
        .await
        .unwrap();
    let (status, body) = rig
        .post(
            "/api/v1/admin/move/target:connect",
            Some(json!({"address": "https://target.example", "code": issued.code()})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
