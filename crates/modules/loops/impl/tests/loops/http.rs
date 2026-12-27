//! The Loops REST surface (plan G3): every non-run route over the real router, with responses
//! validated against the generated OpenAPI document.

use serde_json::{Value, json};
use wrapt_core::Clock;
use wrapt_loops::Capabilities;

use super::support::fixture_body::Act;
use super::support::http::{Api, LOOPS, ONE};

const LIST: &str = "/api/v1/loops";
const QUERY: &str = "/api/v1/loops:query";
const DRAFT: &str = "/api/v1/loops/{key}:saveDraft";
const PUBLISH: &str = "/api/v1/loops/{key}:publish";
const PAUSE: &str = "/api/v1/loops/{key}:pause";
const RESUME: &str = "/api/v1/loops/{key}:resume";
const ARCHIVE: &str = "/api/v1/loops/{key}:archive";
const VERSIONS: &str = "/api/v1/loops/{key}/versions";
const VERSION: &str = "/api/v1/loops/{key}/versions/{n}";
const ACCESS: &str = "/api/v1/loops/{key}/access";
const PREVIEW: &str = "/api/v1/loops:previewSchedule";
const TEMPLATES: &str = "/api/v1/loop-templates";
const PLUGIN_TOOLS: &str = "/api/v1/loops/plugin-tools";

fn key(detail: &Value) -> String {
    detail["loop"]["key"].as_str().unwrap().to_owned()
}

fn etag(detail: &Value) -> String {
    format!("\"{}\"", detail["loop"]["version"])
}

async fn published(api: &Api, name: &str) -> String {
    let made = api.create_ok(name).await;
    let k = key(&made);
    let access = api
        .get("tok-ann", ACCESS, &format!("{LOOPS}/{k}/access"))
        .await;
    assert_eq!(access.status, 200, "{}", access.body);
    let r = api
        .post(
            "tok-ann",
            PUBLISH,
            &format!("{LOOPS}/{k}:publish"),
            json!({"access_digest": access.body["digest"]}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    k
}

// ----- create and read -----------------------------------------------------------------------

#[tokio::test]
async fn create_answers_201_with_location_etag_and_a_draft() {
    let api = Api::new().await;
    let r = api
        .post(
            "tok-ann",
            LOOPS,
            LOOPS,
            json!({"name": "Fictional digest", "definition": {"instructions": "Work."}}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.header("location"), "/api/v1/loops/L-1");
    assert_eq!(r.header("etag"), "\"1\"");
    assert_eq!(r.body["loop"]["status"], "draft");
    assert_eq!(r.body["draft"]["version"], 1);
}

#[tokio::test]
async fn create_refuses_unknown_members_and_bad_definitions_with_a_module_reason() {
    let api = Api::new().await;
    let r = api
        .post(
            "tok-ann",
            LOOPS,
            LOOPS,
            json!({"name": "x", "definition": {}, "extra": 1}),
        )
        .await;
    assert_eq!(r.status, 400, "{}", r.body);
    let r = api
        .post(
            "tok-ann",
            LOOPS,
            LOOPS,
            json!({"name": "Fictional", "definition": {"class": "workflow"}}),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.code(), "validation_failed");
    assert_eq!(r.reason(), "invalid_definition");
    assert!(!r.body["errors"].as_array().unwrap().is_empty());
    let r = api
        .post(
            "tok-ann",
            LOOPS,
            LOOPS,
            json!({"name": "  ", "definition": {}}),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.reason(), "", "plain validation has no module reason");
    assert_eq!(r.body["errors"][0]["pointer"], "/name");
}

#[tokio::test]
async fn create_by_a_guest_is_403_and_an_agent_needs_an_idempotency_key() {
    let api = Api::with_idempotency().await;
    let guest = api
        .post(
            "tok-guest",
            LOOPS,
            LOOPS,
            json!({"name": "x", "definition": {}}),
        )
        .await;
    assert_eq!(guest.status, 403, "{}", guest.body);
    let agent_without = api
        .call(
            "tok-agent",
            "POST",
            LOOPS,
            LOOPS,
            &[],
            Some(json!({"name": "x", "definition": {}})),
        )
        .await;
    assert_eq!(agent_without.status, 428, "{}", agent_without.body);
    let ok = api.create_as("tok-agent", "Fictional agent draft").await;
    assert_eq!(ok["loop"]["status"], "draft");
}

#[tokio::test]
async fn an_idempotent_create_is_replayed_once() {
    let api = Api::with_idempotency().await;
    let body = json!({"name": "Fictional once", "definition": {"instructions": "Work."}});
    let headers = [("idempotency-key", "k-create-1")];
    let first = api
        .call(
            "tok-ann",
            "POST",
            LOOPS,
            LOOPS,
            &headers,
            Some(body.clone()),
        )
        .await;
    assert_eq!(first.status, 201, "{}", first.body);
    let second = api
        .call("tok-ann", "POST", LOOPS, LOOPS, &headers, Some(body))
        .await;
    assert_eq!(second.status, 201, "{}", second.body);
    assert_eq!(second.header("idempotent-replayed"), "true");
    assert_eq!(second.body["loop"]["id"], first.body["loop"]["id"]);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM loops.loop")
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn get_has_an_etag_answers_304_and_hides_unreadable_loops() {
    let api = Api::new().await;
    api.create_ok("Fictional").await;
    let r = api.get("tok-bob", ONE, "/api/v1/loops/L-1").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.header("etag"), "\"1\"");
    let same = api
        .get_with(
            "tok-bob",
            ONE,
            "/api/v1/loops/L-1",
            &[("if-none-match", "\"1\"")],
        )
        .await;
    assert_eq!(same.status, 304);
    // A token without the module scope, a missing key, a malformed key and a UUID of nothing.
    for (token, uri) in [
        ("tok-ann-tasks", "/api/v1/loops/L-1"),
        ("tok-ann", "/api/v1/loops/L-99"),
        ("tok-ann", "/api/v1/loops/l-1"),
        ("tok-ann", "/api/v1/loops/L-01"),
        (
            "tok-ann",
            "/api/v1/loops/0192a3b4-c5d6-7e8f-9a0b-1c2d3e4f5a6b",
        ),
    ] {
        let r = api.get(token, ONE, uri).await;
        assert_eq!(r.status, 404, "{uri}: {}", r.body);
        assert_eq!(r.code(), "not_found");
    }
    let by_id = api
        .get(
            "tok-bob",
            ONE,
            &format!("/api/v1/loops/{}", r.body["loop"]["id"].as_str().unwrap()),
        )
        .await;
    assert_eq!(by_id.status, 200);
}

// ----- update, drafts ------------------------------------------------------------------------

#[tokio::test]
async fn patch_merges_honours_if_match_and_checks_the_owner() {
    let api = Api::new().await;
    let made = api.create_ok("Fictional").await;
    let uri = "/api/v1/loops/L-1";
    // Another member can read the loop but not change it.
    let other = api
        .call(
            "tok-bob",
            "PATCH",
            ONE,
            uri,
            &[],
            Some(json!({"name": "Mine"})),
        )
        .await;
    assert_eq!(other.status, 403, "{}", other.body);
    assert_eq!(other.reason(), "not_owner");
    let ok = api
        .call(
            "tok-ann",
            "PATCH",
            ONE,
            uri,
            &[("if-match", &etag(&made))],
            Some(json!({"name": "Renamed", "task_ref": "T-12"})),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert_eq!(ok.header("etag"), "\"2\"");
    assert_eq!(ok.body["name"], "Renamed");
    assert_eq!(ok.body["task_ref"], "T-12");
    // A stale tag is 412 and carries the loop as it is now.
    let stale = api
        .call(
            "tok-ann",
            "PATCH",
            ONE,
            uri,
            &[("if-match", "\"1\"")],
            Some(json!({"name": "Again"})),
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["current"]["name"], "Renamed");
    // null clears the task link; the owner change is for admins.
    let cleared = api
        .call(
            "tok-ann",
            "PATCH",
            ONE,
            uri,
            &[],
            Some(json!({"task_ref": null})),
        )
        .await;
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert!(cleared.body["task_ref"].is_null());
    let owner = api
        .call(
            "tok-ann",
            "PATCH",
            ONE,
            uri,
            &[],
            Some(json!({"owner_id": api.fx.cx(super::support::member(2)).actor().user_id()})),
        )
        .await;
    assert_eq!(owner.status, 403, "{}", owner.body);
    let by_admin = api
        .call(
            "tok-admin",
            "PATCH",
            ONE,
            uri,
            &[],
            Some(json!({"owner_id": api.fx.cx(super::support::member(2)).actor().user_id()})),
        )
        .await;
    assert_eq!(by_admin.status, 200, "{}", by_admin.body);
}

#[tokio::test]
async fn an_agent_must_send_if_match_to_overwrite() {
    let api = Api::new().await;
    let made = api.create_as("tok-agent", "Fictional agent draft").await;
    let uri = format!("{LOOPS}/{}:saveDraft", key(&made));
    let body = json!({"definition": {"instructions": "Changed."}});
    let without = api
        .call(
            "tok-agent",
            "POST",
            DRAFT,
            &uri,
            &[("idempotency-key", "k1")],
            Some(body.clone()),
        )
        .await;
    assert_eq!(without.status, 428, "{}", without.body);
    let with = api
        .call(
            "tok-agent",
            "POST",
            DRAFT,
            &uri,
            &[("idempotency-key", "k2"), ("if-match", &etag(&made))],
            Some(body),
        )
        .await;
    assert_eq!(with.status, 200, "{}", with.body);
    assert_eq!(with.body["definition"]["instructions"], "Changed.");
    let patch = api
        .call(
            "tok-agent",
            "PATCH",
            ONE,
            &format!("{LOOPS}/{}", key(&made)),
            &[],
            Some(json!({"name": "x"})),
        )
        .await;
    assert_eq!(patch.status, 428, "{}", patch.body);
}

#[tokio::test]
async fn save_draft_replaces_the_draft_and_there_is_no_put() {
    let api = Api::new().await;
    let k = published(&api, "Fictional").await;
    let uri = format!("{LOOPS}/{k}:saveDraft");
    let r = api
        .post(
            "tok-ann",
            DRAFT,
            &uri,
            json!({"definition": {"instructions": "Second."}}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["version"], 2);
    assert_eq!(r.body["state"], "draft");
    assert!(r.headers.contains_key("etag"));
    let again = api
        .post(
            "tok-ann",
            DRAFT,
            &uri,
            json!({"definition": {"instructions": "Third."}}),
        )
        .await;
    assert_eq!(
        again.body["version"], 2,
        "the draft is replaced, not stacked"
    );
    let invalid = api
        .post(
            "tok-ann",
            DRAFT,
            &uri,
            json!({"definition": {"class": "workflow"}}),
        )
        .await;
    assert_eq!(invalid.status, 422);
    assert_eq!(invalid.reason(), "invalid_definition");
    // No PUT in the document, and the server refuses one.
    for item in api.spec.document()["paths"].as_object().unwrap().values() {
        assert!(item.get("put").is_none(), "{item}");
    }
    let request = axum::http::Request::builder()
        .method("PUT")
        .uri("/api/v1/loops/L-1")
        .header("authorization", "Bearer tok-ann")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(r#"{"name":"x"}"#))
        .unwrap();
    let put = tower::ServiceExt::oneshot(api.app.clone(), request)
        .await
        .unwrap();
    let put = (put.status().as_u16(), ());
    assert!(matches!(put.0, 404 | 405), "{}", put.0);
}

#[tokio::test]
async fn versions_and_access_are_readable() {
    let api = Api::new().await;
    let k = published(&api, "Fictional").await;
    api.post(
        "tok-ann",
        DRAFT,
        &format!("{LOOPS}/{k}:saveDraft"),
        json!({"definition": {"instructions": "Second."}}),
    )
    .await;
    let list = api
        .get("tok-bob", VERSIONS, &format!("{LOOPS}/{k}/versions"))
        .await;
    assert_eq!(list.status, 200, "{}", list.body);
    let numbers: Vec<_> = list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["version"].as_u64().unwrap())
        .collect();
    assert_eq!(numbers, [2, 1]);
    let one = api
        .get("tok-bob", VERSION, &format!("{LOOPS}/{k}/versions/1"))
        .await;
    assert_eq!(one.status, 200, "{}", one.body);
    assert_eq!(one.body["state"], "published");
    for n in ["99", "0", "x"] {
        let missing = api
            .get("tok-bob", VERSION, &format!("{LOOPS}/{k}/versions/{n}"))
            .await;
        assert_eq!(missing.status, 404, "{n}: {}", missing.body);
    }
    let access = api
        .get("tok-bob", ACCESS, &format!("{LOOPS}/{k}/access"))
        .await;
    assert_eq!(access.status, 200);
    assert_eq!(access.body["version"], 2, "the draft's access");
    assert_eq!(access.body["digest"].as_str().unwrap().len(), 64);
}

// ----- lifecycle -----------------------------------------------------------------------------

#[tokio::test]
async fn publish_pause_resume_archive_and_their_reasons() {
    let api = Api::new().await;
    let made = api.create_ok("Fictional").await;
    let k = key(&made);
    let publish_uri = format!("{LOOPS}/{k}:publish");
    let wrong = api
        .post(
            "tok-ann",
            PUBLISH,
            &publish_uri,
            json!({"access_digest": "00"}),
        )
        .await;
    assert_eq!(wrong.status, 409, "{}", wrong.body);
    assert_eq!(wrong.reason(), "access_changed");
    let digest = api
        .get("tok-ann", ACCESS, &format!("{LOOPS}/{k}/access"))
        .await
        .body["digest"]
        .clone();
    let agent = api
        .call(
            "tok-agent",
            "POST",
            PUBLISH,
            &publish_uri,
            &[("idempotency-key", "k1"), ("if-match", &etag(&made))],
            Some(json!({"access_digest": digest})),
        )
        .await;
    assert_eq!(agent.status, 403, "{}", agent.body);
    let other = api
        .post(
            "tok-bob",
            PUBLISH,
            &publish_uri,
            json!({"access_digest": digest}),
        )
        .await;
    assert_eq!(other.status, 403, "{}", other.body);
    assert_eq!(other.reason(), "not_owner");
    let ok = api
        .post(
            "tok-ann",
            PUBLISH,
            &publish_uri,
            json!({"access_digest": digest}),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert_eq!(ok.body["status"], "active");
    assert!(ok.headers.contains_key("etag"));

    let pause_uri = format!("{LOOPS}/{k}:pause");
    let no_reason = api
        .post("tok-ann", PAUSE, &pause_uri, json!({"reason": " "}))
        .await;
    assert_eq!(no_reason.status, 422, "{}", no_reason.body);
    assert_eq!(no_reason.body["errors"][0]["pointer"], "/reason");
    let paused = api
        .post(
            "tok-ann",
            PAUSE,
            &pause_uri,
            json!({"reason": "Vendor outage"}),
        )
        .await;
    assert_eq!(paused.status, 200, "{}", paused.body);
    assert_eq!(paused.body["paused"]["cause"], "manual");
    let again = api
        .post("tok-ann", PAUSE, &pause_uri, json!({"reason": "Again"}))
        .await;
    assert_eq!(again.status, 409, "{}", again.body);
    assert_eq!(again.reason(), "loop_not_active");
    let resumed = api
        .post("tok-ann", RESUME, &format!("{LOOPS}/{k}:resume"), json!({}))
        .await;
    assert_eq!(resumed.status, 200, "{}", resumed.body);
    assert_eq!(resumed.body["status"], "active");
    let archived = api
        .post(
            "tok-ann",
            ARCHIVE,
            &format!("{LOOPS}/{k}:archive"),
            json!({}),
        )
        .await;
    assert_eq!(archived.status, 200, "{}", archived.body);
    assert_eq!(archived.body["status"], "archived");
}

#[tokio::test]
async fn publish_of_an_unavailable_class_names_the_reason() {
    let api = Api::with_caps(Capabilities::default()).await;
    let made = api.create_ok("Fictional").await;
    let k = key(&made);
    let digest = api
        .get("tok-ann", ACCESS, &format!("{LOOPS}/{k}/access"))
        .await
        .body["digest"]
        .clone();
    let r = api
        .post(
            "tok-ann",
            PUBLISH,
            &format!("{LOOPS}/{k}:publish"),
            json!({"access_digest": digest}),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.reason(), "class_unavailable");
}

#[tokio::test]
async fn freeze_and_unfreeze_are_for_admins_with_a_recent_sign_in() {
    let api = Api::new().await;
    let k = published(&api, "Fictional").await;
    let member = api
        .post(
            "tok-ann",
            "/api/v1/loops:freeze",
            "/api/v1/loops:freeze",
            json!({}),
        )
        .await;
    assert_eq!(member.status, 403, "{}", member.body);
    let token = api
        .post(
            "tok-admin",
            "/api/v1/loops:freeze",
            "/api/v1/loops:freeze",
            json!({}),
        )
        .await;
    assert_eq!(token.status, 403, "{}", token.body);
    assert_eq!(token.code(), "step_up_required");
    let frozen = api
        .post(
            "sess-admin",
            "/api/v1/loops:freeze",
            "/api/v1/loops:freeze",
            json!({"reason": "Incident"}),
        )
        .await;
    assert_eq!(frozen.status, 200, "{}", frozen.body);
    assert_eq!(frozen.body["changed"], 1);
    let loop_ = api.get("tok-ann", ONE, &format!("{LOOPS}/{k}")).await;
    assert_eq!(loop_.body["loop"]["paused"]["cause"], "frozen");
    let back = api
        .call(
            "sess-admin",
            "POST",
            "/api/v1/loops:unfreeze",
            "/api/v1/loops:unfreeze",
            &[("idempotency-key", "k-unfreeze")],
            None,
        )
        .await;
    assert_eq!(back.status, 200, "{}", back.body);
    assert_eq!(back.body["changed"], 1);
}

// ----- list ----------------------------------------------------------------------------------

#[tokio::test]
async fn list_carries_computed_fields_and_filters_sorts_and_pages() {
    let api = Api::new().await;
    let a = published(&api, "Alpha digest").await;
    let b = api.create_ok("Beta draft").await;
    let _ = b;
    api.create_as("tok-bob", "Gamma bob").await;
    // Give Alpha a cron trigger through its draft and publish it again.
    let uri = format!("{LOOPS}/{a}:saveDraft");
    api.post(
        "tok-ann",
        DRAFT,
        &uri,
        json!({"definition": {"instructions": "Work.", "triggers": [{"kind": "cron", "cron": "0 9 * * 1", "timezone": "Europe/Berlin"}]}}),
    )
    .await;
    let digest = api
        .get("tok-ann", ACCESS, &format!("{LOOPS}/{a}/access"))
        .await
        .body["digest"]
        .clone();
    let r = api
        .post(
            "tok-ann",
            PUBLISH,
            &format!("{LOOPS}/{a}:publish"),
            json!({"access_digest": digest}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);

    let all = api.get("tok-bob", LIST, LIST).await;
    assert_eq!(all.status, 200, "{}", all.body);
    let items = all.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let alpha = items.iter().find(|i| i["key"] == a).unwrap();
    assert_eq!(alpha["status"], "active");
    assert_eq!(alpha["class"], "sandbox");
    assert_eq!(alpha["pending_reviews"], 0);
    assert!(
        alpha["trigger_summary"]
            .as_str()
            .unwrap()
            .contains("0 9 * * 1")
    );
    assert!(alpha["next_fire"].is_string());
    let beta = items.iter().find(|i| i["name"] == "Beta draft").unwrap();
    assert!(beta["next_fire"].is_null());

    let by_status = api
        .get("tok-bob", LIST, &format!("{LIST}?q=status:active"))
        .await;
    assert_eq!(by_status.body["items"].as_array().unwrap().len(), 1);
    let by_text = api.get("tok-bob", LIST, &format!("{LIST}?q=gamma")).await;
    assert_eq!(by_text.body["items"][0]["name"], "Gamma bob");
    let sorted = api
        .get(
            "tok-bob",
            LIST,
            &format!("{LIST}?sort=name&limit=2&include_total=true"),
        )
        .await;
    assert_eq!(sorted.status, 200, "{}", sorted.body);
    assert_eq!(sorted.body["items"][0]["name"], "Alpha digest");
    assert_eq!(sorted.body["total"], 3);
    let cursor = sorted.body["next_cursor"].as_str().unwrap().to_owned();
    let next = api
        .get(
            "tok-bob",
            LIST,
            &format!("{LIST}?sort=name&limit=2&cursor={cursor}"),
        )
        .await;
    assert_eq!(next.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(next.body["items"][0]["name"], "Gamma bob");
    let bad = api.get("tok-bob", LIST, &format!("{LIST}?q=nope:1")).await;
    assert_eq!(bad.status, 400, "{}", bad.body);
    assert_eq!(bad.code(), "invalid_query");

    // The structured query filters by owner and groups by status.
    let owner = api
        .fx
        .cx(super::support::member(2))
        .actor()
        .user_id()
        .to_string();
    let q = api
        .post(
            "tok-ann",
            QUERY,
            QUERY,
            json!({"filter": {"field": "owner", "op": "eq", "value": owner}}),
        )
        .await;
    assert_eq!(q.status, 200, "{}", q.body);
    assert_eq!(q.body["items"].as_array().unwrap().len(), 1);
    let grouped = api
        .post(
            "tok-ann",
            QUERY,
            QUERY,
            json!({"group_by": {"field": "status"}}),
        )
        .await;
    assert_eq!(grouped.status, 200, "{}", grouped.body);
    assert!(grouped.body["groups"].as_array().unwrap().len() >= 2);
    // A token without the module scope sees nothing.
    let none = api.get("tok-ann-tasks", LIST, LIST).await;
    assert_eq!(none.status, 200);
    assert!(none.body["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn the_list_counts_pending_outputs_per_loop() {
    let api = Api::new().await;
    let a = published(&api, "Alpha").await;
    let _ = published(&api, "Beta").await;
    // A run with one pending and one applied output, recorded as the run engine will.
    let loop_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM loops.loop WHERE number = 1")
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
    let version_id: uuid::Uuid =
        sqlx::query_scalar("SELECT current_version_id FROM loops.loop WHERE number = 1")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    let run_id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO loops.run (id, loop_id, loop_version_id, number, trigger_kind, trigger_key, mode, status, queued_at, project_id) \
         VALUES ($1, $2, $3, 1, 'manual', 'k', 'normal', 'needs_review', now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(run_id)
    .bind(loop_id)
    .bind(version_id)
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    for (n, state) in [(1, "pending"), (2, "applied"), (3, "pending")] {
        sqlx::query(
            "INSERT INTO loops.output (id, run_id, kind, idempotency_key, state, created_at, updated_at) \
             VALUES ($1, $2, 'draft', $3, $4, now(), now())",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(run_id)
        .bind(format!("out-{n}"))
        .bind(state)
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    }
    let all = api.get("tok-ann", LIST, LIST).await;
    assert_eq!(all.status, 200, "{}", all.body);
    let by_key = |k: &str| {
        all.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["key"] == k)
            .unwrap()
            .clone()
    };
    assert_eq!(by_key(&a)["pending_reviews"], 2);
    assert_eq!(by_key("L-2")["pending_reviews"], 0);
}

// ----- templates, schedule preview -----------------------------------------------------------

#[tokio::test]
async fn templates_show_availability() {
    let api = Api::new().await;
    let r = api.get("tok-bob", TEMPLATES, TEMPLATES).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let items = r.body["items"].as_array().unwrap();
    let digest = items.iter().find(|t| t["id"] == "weekly_digest").unwrap();
    assert_eq!(digest["class"], "workflow");
    assert_eq!(digest["available"], true);
    assert!(
        digest["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["name"] == "space")
    );
    let bare = Api::with_caps(Capabilities::default()).await;
    let r = bare.get("tok-bob", TEMPLATES, TEMPLATES).await;
    let digest = r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "weekly_digest")
        .unwrap()
        .clone();
    assert_eq!(digest["available"], false);
    assert!(!digest["missing"].as_array().unwrap().is_empty());
}

fn at(s: &str) -> wrapt_core::time::Timestamp {
    s.parse().unwrap()
}

#[tokio::test]
async fn preview_schedule_follows_the_berlin_dst_rule() {
    let api = Api::new().await;
    // Fall back: 02:30 happens twice on 25 October 2026 and fires once, at the first instant.
    api.fx.clock.set(at("2026-10-24T12:00:00Z"));
    let fold = api
        .post(
            "tok-bob",
            PREVIEW,
            PREVIEW,
            json!({"cron": "30 2 * * *", "timezone": "Europe/Berlin"}),
        )
        .await;
    assert_eq!(fold.status, 200, "{}", fold.body);
    let fires: Vec<&str> = fold.body["fires"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    assert_eq!(fires.len(), 5);
    assert_eq!(fires[0], "2026-10-25T00:30:00Z");
    assert_eq!(fires[1], "2026-10-26T01:30:00Z");
    // Spring forward: 02:30 does not exist on 29 March 2026; the gap fires at the transition.
    api.fx.clock.set(at("2026-03-29T00:10:00Z"));
    let gap = api
        .post(
            "tok-bob",
            PREVIEW,
            PREVIEW,
            json!({"cron": "30 * * * *", "timezone": "Europe/Berlin"}),
        )
        .await;
    let fires: Vec<&str> = gap.body["fires"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    assert_eq!(
        fires[..3],
        [
            "2026-03-29T00:30:00Z",
            "2026-03-29T01:00:00Z",
            "2026-03-29T01:30:00Z"
        ]
    );
    let utc = api
        .post("tok-bob", PREVIEW, PREVIEW, json!({"cron": "0 9 * * 1"}))
        .await;
    assert_eq!(utc.status, 200, "{}", utc.body);
    let bad = api
        .post("tok-bob", PREVIEW, PREVIEW, json!({"cron": "nope"}))
        .await;
    assert_eq!(bad.status, 422, "{}", bad.body);
    assert_eq!(bad.body["errors"][0]["pointer"], "/cron");
    let zone = api
        .post(
            "tok-bob",
            PREVIEW,
            PREVIEW,
            json!({"cron": "0 9 * * 1", "timezone": "Nowhere/Land"}),
        )
        .await;
    assert_eq!(zone.body["errors"][0]["pointer"], "/timezone");
}

// ----- run routes -------------------------------------------------------------------------------

#[tokio::test]
async fn run_routes_start_read_and_cancel_runs_under_the_content_rules() {
    let api = Api::new().await;
    let key = api
        .fx
        .create("Fictional", super::support::digest_def())
        .await
        .loop_
        .key;
    api.fx.publish(&key).await;
    api.fx.drain().await;
    let base = format!("{LOOPS}/{key}");

    // 202 with the queued run; a member who is not the owner may not start a normal run.
    api.fx.script.then([Act::Report("Three changes".into())]);
    let run = api
        .post(
            "tok-ann",
            "/api/v1/loops/{key}:run",
            &format!("{base}:run"),
            json!({"mode": "normal", "version": "current"}),
        )
        .await;
    assert_eq!(run.status, 202, "{}", run.body);
    assert_eq!(run.body["ref"], "L-1/run-1");
    assert_eq!(run.body["status"], "queued");
    assert_eq!(run.body["trigger_kind"], "manual");
    let denied = api
        .post(
            "tok-bob",
            "/api/v1/loops/{key}:run",
            &format!("{base}:run"),
            json!({"mode": "normal", "version": "current"}),
        )
        .await;
    assert_eq!(denied.status, 403, "{}", denied.body);
    api.fx.drain().await;

    // The owner reads everything.
    let list = api
        .get(
            "tok-ann",
            "/api/v1/loops/{key}/runs",
            &format!("{base}/runs"),
        )
        .await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(list.body["items"][0]["status"], "succeeded");
    assert_eq!(list.body["items"][0]["summary"], "Three changes");
    let one = api
        .get(
            "tok-ann",
            "/api/v1/loops/{key}/runs/{n}",
            &format!("{base}/runs/1"),
        )
        .await;
    assert_eq!(one.status, 200, "{}", one.body);
    assert_eq!(one.body["run"]["content_restricted"], false);
    assert_eq!(one.body["run"]["result"], json!({"items": 3}));
    let events = api
        .get(
            "tok-ann",
            "/api/v1/loops/{key}/runs/{n}/events",
            &format!("{base}/runs/1/events"),
        )
        .await;
    assert_eq!(events.status, 200, "{}", events.body);
    assert!(events.body["items"].as_array().unwrap().len() >= 2);

    // Another member sees the status and counts, not the content; the log is a 404 for them.
    let theirs = api
        .get(
            "tok-bob",
            "/api/v1/loops/{key}/runs/{n}",
            &format!("{base}/runs/1"),
        )
        .await;
    assert_eq!(theirs.status, 200, "{}", theirs.body);
    assert_eq!(theirs.body["run"]["status"], "succeeded");
    assert_eq!(theirs.body["run"]["content_restricted"], true);
    assert!(theirs.body["run"].get("summary").is_none_or(Value::is_null));
    let their_events = api
        .get(
            "tok-bob",
            "/api/v1/loops/{key}/runs/{n}/events",
            &format!("{base}/runs/1/events"),
        )
        .await;
    assert_eq!(their_events.status, 404, "{}", their_events.body);

    // An ended run cannot be cancelled; a missing one and an unreadable loop are 404.
    let cancel = api
        .post(
            "tok-ann",
            "/api/v1/loops/{key}/runs/{n}:cancel",
            &format!("{base}/runs/1:cancel"),
            json!({}),
        )
        .await;
    assert_eq!(cancel.status, 409, "{}", cancel.body);
    let missing = api
        .get(
            "tok-ann",
            "/api/v1/loops/{key}/runs",
            "/api/v1/loops/L-99/runs",
        )
        .await;
    assert_eq!(missing.status, 404, "{}", missing.body);
    let guest = api
        .get(
            "tok-guest",
            "/api/v1/loops/{key}/runs",
            &format!("{base}/runs"),
        )
        .await;
    assert_eq!(guest.status, 404, "{}", guest.body);

    // Nothing waits for review in this loop.
    let reviews = api
        .get(
            "tok-ann",
            "/api/v1/loops/{key}/reviews",
            &format!("{base}/reviews"),
        )
        .await;
    assert_eq!(reviews.status, 200, "{}", reviews.body);
    assert_eq!(reviews.body["items"], json!([]));
}

#[tokio::test]
async fn a_running_run_is_cancelled_through_the_route() {
    let api = Api::new().await;
    let key = api
        .fx
        .create("Fictional", super::support::digest_def())
        .await
        .loop_
        .key;
    api.fx.publish(&key).await;
    api.fx.drain().await;
    let base = format!("{LOOPS}/{key}");
    api.fx
        .script
        .then([Act::Sleep(std::time::Duration::from_secs(3_600))]);
    let run = api
        .post(
            "tok-ann",
            "/api/v1/loops/{key}:run",
            &format!("{base}:run"),
            json!({"mode": "normal", "version": "current"}),
        )
        .await;
    assert_eq!(run.status, 202, "{}", run.body);
    api.fx.drain_now().await;
    let cancel = api
        .post(
            "tok-ann",
            "/api/v1/loops/{key}/runs/{n}:cancel",
            &format!("{base}/runs/1:cancel"),
            json!({}),
        )
        .await;
    assert_eq!(cancel.status, 200, "{}", cancel.body);
    api.fx.drain_now().await;
    let after = api
        .get(
            "tok-ann",
            "/api/v1/loops/{key}/runs/{n}",
            &format!("{base}/runs/1"),
        )
        .await;
    assert_eq!(after.body["run"]["status"], "cancelled");
}

#[tokio::test]
async fn every_operation_id_is_unique_and_prefixed() {
    let api = Api::new().await;
    let ids = api.spec.operation_ids();
    let mut unique = ids.clone();
    unique.dedup();
    assert_eq!(ids, unique);
    assert!(ids.iter().all(|i| i.starts_with("loops_")), "{ids:?}");
    for expected in [
        "loops_list",
        "loops_query",
        "loops_create",
        "loops_get",
        "loops_update",
        "loops_save_draft",
        "loops_versions_list",
        "loops_versions_get",
        "loops_access",
        "loops_publish",
        "loops_pause",
        "loops_resume",
        "loops_archive",
        "loops_freeze",
        "loops_unfreeze",
        "loops_templates_list",
        "loops_preview_schedule",
        "loops_run",
        "loops_runs_list",
        "loops_runs_get",
        "loops_runs_events",
        "loops_runs_cancel",
        "loops_reviews_list",
    ] {
        assert!(
            ids.iter().any(|i| i == expected),
            "missing {expected}: {ids:?}"
        );
    }
}

#[tokio::test]
async fn detail_carries_stats_and_the_list_runs_7d_over_normal_runs_of_the_last_week() {
    let api = Api::new().await;
    let a = published(&api, "Alpha").await;
    let b = published(&api, "Beta").await;
    // (loop number, run number, mode, status, started days ago, seconds to finish, usage).
    let runs = [
        (
            1,
            1,
            "normal",
            "succeeded",
            1.0,
            Some(30.0),
            json!({"input_tokens": 10, "output_tokens": 5}),
        ),
        (1, 2, "normal", "failed", 2.0, Some(10.0), json!({})),
        (
            1,
            3,
            "normal",
            "running",
            0.1,
            None,
            json!({"input_tokens": 1}),
        ),
        (1, 4, "normal", "skipped", 0.1, Some(0.0), json!({})),
        (1, 5, "test", "test", 0.1, Some(1.0), json!({})),
        (1, 6, "normal", "succeeded", 8.0, Some(1.0), json!({})),
        (
            2,
            1,
            "normal",
            "needs_review",
            3.0,
            Some(5.0),
            json!({"output_tokens": 2}),
        ),
    ];
    for (l, n, mode, status, ago, secs, usage) in runs {
        sqlx::query(
            "INSERT INTO loops.run (id, loop_id, loop_version_id, number, trigger_kind, trigger_key, \
             mode, status, queued_at, started_at, finished_at, usage, project_id) \
             SELECT $1, l.id, l.current_version_id, $3, 'manual', $4, $5, $6, $10::timestamptz, \
               $10::timestamptz - make_interval(secs => $7::float8 * 86400), \
               $10::timestamptz - make_interval(secs => $7::float8 * 86400) + make_interval(secs => $8::float8), $9, l.project_id \
             FROM loops.loop l WHERE l.number = $2",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(l)
        .bind(n)
        .bind(format!("k-{l}-{n}"))
        .bind(mode)
        .bind(status)
        .bind(ago)
        .bind(secs)
        .bind(usage)
        .bind(api.fx.clock.now())
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    }
    let one = api.get("tok-bob", ONE, &format!("{LOOPS}/{a}")).await;
    assert_eq!(one.status, 200, "{}", one.body);
    assert_eq!(
        one.body["stats"],
        json!({"runs": 3, "finished": 2, "succeeded": 1, "median_duration_ms": 20000, "tokens": 16})
    );
    let two = api.get("tok-bob", ONE, &format!("{LOOPS}/{b}")).await;
    assert_eq!(two.body["stats"]["runs"], 1);
    assert_eq!(two.body["stats"]["succeeded"], 1);
    let all = api.get("tok-ann", LIST, LIST).await;
    assert_eq!(all.status, 200, "{}", all.body);
    let runs_7d = |k: &str| {
        all.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["key"] == k)
            .unwrap()["runs_7d"]
            .clone()
    };
    assert_eq!(runs_7d(&a), 3);
    assert_eq!(runs_7d(&b), 1);
}

/// HL4 (home-launchpad plan E10): the `running` query field and the list item's `running_run`.
#[tokio::test]
async fn the_list_finds_loops_with_a_run_in_progress_and_names_the_run_to_open() {
    let api = Api::new().await;
    let busy = published(&api, "Busy").await;
    let idle = published(&api, "Idle").await;
    let insert = |loop_key: String, n: i64, status: &'static str| {
        let api = &api;
        async move {
            let number: i64 = loop_key.trim_start_matches("L-").parse().unwrap();
            sqlx::query(
                "INSERT INTO loops.run (id, loop_id, loop_version_id, number, trigger_kind, \
                 trigger_key, mode, status, queued_at, started_at, project_id) \
                 SELECT $1, l.id, l.current_version_id, $3, 'manual', $4, 'normal', $5, \
                   $6::timestamptz, $6::timestamptz, l.project_id \
                 FROM loops.loop l WHERE l.number = $2",
            )
            .bind(uuid::Uuid::now_v7())
            .bind(number)
            .bind(n)
            .bind(format!("k-{loop_key}-{n}"))
            .bind(status)
            .bind(api.fx.clock.now())
            .execute(api.fx.test.admin())
            .await
            .unwrap();
        }
    };
    // The idle loop only has a finished run; the busy one has one finished and one running.
    insert(idle.clone(), 1, "succeeded").await;
    insert(busy.clone(), 1, "succeeded").await;
    insert(busy.clone(), 2, "running").await;
    let keys = |body: &Value| -> Vec<String> {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["key"].as_str().unwrap().to_owned())
            .collect()
    };
    let running = api
        .get("tok-ann", LIST, &format!("{LIST}?q=running:true"))
        .await;
    assert_eq!(running.status, 200, "{}", running.body);
    assert_eq!(keys(&running.body), vec![busy.clone()]);
    assert_eq!(
        running.body["items"][0]["running_run"],
        json!(format!("{busy}/run-2"))
    );
    let not_running = api
        .get("tok-ann", LIST, &format!("{LIST}?q=running:false"))
        .await;
    assert_eq!(keys(&not_running.body), vec![idle.clone()]);
    assert_eq!(not_running.body["items"][0]["running_run"], Value::Null);
    // The structured query takes the field too.
    let posted = api
        .post(
            "tok-ann",
            QUERY,
            QUERY,
            json!({"filter": {"field": "running", "op": "eq", "value": true}}),
        )
        .await;
    assert_eq!(posted.status, 200, "{}", posted.body);
    assert_eq!(keys(&posted.body), vec![busy.clone()]);
    // The run ends: the loop is no longer running and names no run.
    sqlx::query("UPDATE loops.run SET status = 'succeeded', finished_at = now() WHERE number = 2")
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let after = api
        .get("tok-ann", LIST, &format!("{LIST}?q=running:true"))
        .await;
    assert_eq!(after.status, 200, "{}", after.body);
    assert!(keys(&after.body).is_empty());
    let all = api.get("tok-ann", LIST, LIST).await;
    for item in all.body["items"].as_array().unwrap() {
        assert_eq!(item["running_run"], Value::Null, "{item}");
    }
    let done = api
        .get("tok-ann", LIST, &format!("{LIST}?q=running:false"))
        .await;
    assert_eq!(keys(&done.body).len(), 2);
}

// ----- the `project` parameter (ADR-0112) ------------------------------------------------------

#[tokio::test]
async fn the_list_and_create_take_a_project_and_a_project_the_caller_cannot_reach_is_not_found() {
    let api = Api::new().await;
    let alpha = api.fx.pproject("Alpha").await;
    // The body and the query parameter both name the project; the query wins.
    let in_body = api
        .post(
            "tok-ann",
            LIST,
            LIST,
            json!({"name": "By body", "project": "alpha", "definition": {"instructions": "Work."}}),
        )
        .await;
    assert_eq!(in_body.status, 201, "{}", in_body.body);
    assert_eq!(in_body.body["loop"]["project_id"], json!(alpha));
    let in_query = api
        .post(
            "tok-ann",
            LIST,
            &format!("{LIST}?project=alpha"),
            json!({"name": "By query", "definition": {"instructions": "Work."}}),
        )
        .await;
    assert_eq!(in_query.status, 201, "{}", in_query.body);
    api.create_ok("In Default").await;
    let names = |r: &super::support::http::Reply| -> Vec<String> {
        let mut n: Vec<String> = r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["name"].as_str().unwrap().to_owned())
            .collect();
        n.sort();
        n
    };
    let one = api
        .get("tok-ann", LIST, &format!("{LIST}?project=alpha"))
        .await;
    assert_eq!(one.status, 200, "{}", one.body);
    assert_eq!(names(&one), ["By body", "By query"]);
    let all = api
        .get("tok-ann", LIST, &format!("{LIST}?project=all"))
        .await;
    assert_eq!(names(&all).len(), 3);
    let none = api.get("tok-ann", LIST, LIST).await;
    assert_eq!(names(&none).len(), 3, "isolation off: no filter");
    let query = api
        .post(
            "tok-ann",
            QUERY,
            &format!("{QUERY}?project=default"),
            json!({}),
        )
        .await;
    assert_eq!(query.status, 200, "{}", query.body);
    assert_eq!(names(&query), ["In Default"]);
    let missing = api
        .get("tok-ann", LIST, &format!("{LIST}?project=nowhere"))
        .await;
    assert_eq!(missing.status, 404, "{}", missing.body);
}

#[tokio::test]
async fn plugin_tools_list_the_catalog_by_plugin_with_what_each_needs() {
    use wrapt_core::principal::DataClass;
    use wrapt_loops_api::PluginToolAccess::{Read, Write};
    let api = Api::new().await;
    api.fx
        .catalog
        .offer("lookup", Read, &["crm:read"], &[DataClass::CrmPii]);
    api.fx
        .catalog
        .offer("push", Write, &["plugins:write", "review:write"], &[]);
    let r = api.get("tok-ann", PLUGIN_TOOLS, PLUGIN_TOOLS).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // The caller's classes without `secrets`: this caller holds none.
    assert_eq!(r.body["held_classes"], json!([]));
    let groups = r.body["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["plugin"], "acme-sync");
    assert_eq!(groups[0]["name"], "Acme Sync");
    let tools = groups[0]["tools"].as_array().unwrap();
    assert_eq!(tools[0]["name"], "acme-sync.lookup");
    assert_eq!(tools[0]["access"], "read");
    assert_eq!(tools[0]["scopes"], json!(["crm:read"]));
    assert_eq!(tools[0]["data_classes"], json!(["crm.pii"]));
    assert_eq!(tools[1]["name"], "acme-sync.push");
    assert_eq!(tools[1]["access"], "write");
}

#[tokio::test]
async fn plugin_tools_need_write_on_loops_and_a_failing_catalog_is_unavailable() {
    let api = Api::new().await;
    api.fx
        .catalog
        .offer("lookup", wrapt_loops_api::PluginToolAccess::Read, &[], &[]);
    for token in ["tok-guest", "tok-ann-tasks", "tok-runagent"] {
        let r = api.get(token, PLUGIN_TOOLS, PLUGIN_TOOLS).await;
        assert_eq!(r.status, 403, "{token}: {}", r.body);
    }
    api.fx.catalog.set_failing(true);
    let r = api.get("tok-ann", PLUGIN_TOOLS, PLUGIN_TOOLS).await;
    assert_eq!(r.status, 503, "{}", r.body);
}
