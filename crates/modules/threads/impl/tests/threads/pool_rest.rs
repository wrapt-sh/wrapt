//! Seat pool REST (plan D6, D20): shapes validated against the generated OpenAPI document,
//! write-only secrets, idempotent replays that keep no body, administrators only.

use serde_json::{Value, json};

use crate::support::http::{Api, Reply, THREADS};
use crate::support::pooling::TOKEN_A;

const BUCKETS: &str = "/api/v1/threads/pool/buckets";

async fn create_bucket(api: &Api, label: &str) -> Reply {
    api.call(
        "tok-admin",
        "POST",
        BUCKETS,
        BUCKETS,
        &[],
        Some(json!({"label": label, "provider": "anthropic", "sharing": "pooled", "plan": "Claude Max"})),
    )
    .await
}

async fn set_credential(api: &Api, token: &str, id: &str, headers: &[(&str, &str)]) -> Reply {
    api.call(
        token,
        "POST",
        &format!("{BUCKETS}/{{id}}/credential"),
        &format!("{BUCKETS}/{id}/credential"),
        headers,
        Some(json!({"credential_type": "claude_oauth_token", "secret": TOKEN_A})),
    )
    .await
}

#[tokio::test]
async fn an_administrator_creates_a_bucket_and_members_cannot_list_or_summarise_it() {
    let api = Api::pooled(false).await;
    let r = create_bucket(&api, "claude-pool-01").await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_owned();
    assert_eq!(r.header("location"), format!("{BUCKETS}/{id}"));
    assert_eq!(r.header("etag"), "\"1\"");
    assert_eq!(r.body["slots"], 2);
    assert_eq!(r.body["status"], "ok");
    assert_eq!(r.body["in_use"], 0);
    // The pool is admin-only (ADR-0054, 2026-10-26): members and guests get 403 on both reads.
    for token in ["tok-bob", "tok-ann", "tok-guest"] {
        let list = api.call(token, "GET", BUCKETS, BUCKETS, &[], None).await;
        assert_eq!(list.status, 403, "{token}: {}", list.body);
        let summary = api
            .call(
                token,
                "GET",
                "/api/v1/threads/pool/summary",
                "/api/v1/threads/pool/summary",
                &[],
                None,
            )
            .await;
        assert_eq!(summary.status, 403, "{token}: {}", summary.body);
    }
    let list = api
        .call("tok-admin", "GET", BUCKETS, BUCKETS, &[], None)
        .await;
    assert_eq!(list.status, 200);
    assert_eq!(list.body[0]["label"], "claude-pool-01");
    assert_eq!(list.body[0]["credential"], Value::Null);
    let summary = api
        .call(
            "tok-admin",
            "GET",
            "/api/v1/threads/pool/summary",
            "/api/v1/threads/pool/summary",
            &[],
            None,
        )
        .await;
    assert_eq!(summary.status, 200);
    // No credential yet: nothing to serve.
    assert_eq!(summary.body["total"], 0);
    assert_eq!(summary.body["unit"], "accounts");
    // A duplicate label is a conflict; a member cannot create.
    assert_eq!(create_bucket(&api, "claude-pool-01").await.status, 409);
    let denied = api
        .call(
            "tok-ann",
            "POST",
            BUCKETS,
            BUCKETS,
            &[],
            Some(json!({"label": "x", "provider": "anthropic", "sharing": "pooled"})),
        )
        .await;
    assert_eq!(denied.status, 403);
}

#[tokio::test]
async fn the_credential_is_write_only() {
    let api = Api::pooled(false).await;
    let bucket = create_bucket(&api, "claude-pool-01").await.body;
    let id = bucket["id"].as_str().unwrap();
    let r = set_credential(&api, "tok-admin", id, &[]).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["credential"]["fingerprint"], "1111");
    assert_eq!(
        r.body["credential"]["credential_type"],
        "claude_oauth_token"
    );
    assert!(!r.body.to_string().contains("fictional-secret"));
    let list = api
        .call("tok-admin", "GET", BUCKETS, BUCKETS, &[], None)
        .await;
    assert!(!list.body.to_string().contains("fictional-secret"));
    // A member cannot set one, and a type that does not fit the provider is a 422.
    assert_eq!(set_credential(&api, "tok-ann", id, &[]).await.status, 403);
    let bad = api
        .call(
            "tok-admin",
            "POST",
            &format!("{BUCKETS}/{{id}}/credential"),
            &format!("{BUCKETS}/{id}/credential"),
            &[],
            Some(json!({"credential_type": "codex_auth_json", "secret": "{}"})),
        )
        .await;
    assert_eq!(bad.status, 422);
    // Unknown fields are refused.
    let extra = api
        .call(
            "tok-admin",
            "POST",
            &format!("{BUCKETS}/{{id}}/credential"),
            &format!("{BUCKETS}/{id}/credential"),
            &[],
            Some(json!({"credential_type": "claude_oauth_token", "secret": "x", "reveal": true})),
        )
        .await;
    assert_eq!(extra.status, 400);
    assert!(!extra.body.to_string().contains("fictional"));
}

#[tokio::test]
async fn without_a_seat_key_the_credential_route_answers_503() {
    let api = Api::pooled_without_key().await;
    let bucket = create_bucket(&api, "claude-pool-01").await.body;
    let r = set_credential(&api, "tok-admin", bucket["id"].as_str().unwrap(), &[]).await;
    assert_eq!(r.status, 503);
    assert_eq!(r.reason(), "seat_store_unconfigured");
}

#[tokio::test]
async fn an_idempotent_replay_of_the_credential_route_stores_no_body() {
    let api = Api::pooled(true).await;
    let bucket = create_bucket(&api, "claude-pool-01").await.body;
    let id = bucket["id"].as_str().unwrap();
    let key = [("Idempotency-Key", "cred-1")];
    let first = set_credential(&api, "tok-admin", id, &key).await;
    assert_eq!(first.status, 200);
    let again = set_credential(&api, "tok-admin", id, &key).await;
    assert_eq!(again.status, 409, "an omitted body is never replayed");
    assert!(!again.body.to_string().contains("fictional-secret"));
    let stored: Vec<String> = sqlx::query_scalar("SELECT i::text FROM api.idempotency i")
        .fetch_all(api.fx.test.admin())
        .await
        .unwrap();
    assert!(stored.iter().all(|row| !row.contains("fictional-secret")));
    assert!(
        stored.iter().all(|row| !row.contains("fingerprint")),
        "the response body of the credential route is not kept at all"
    );
}

#[tokio::test]
async fn updates_take_if_match_and_actions_change_the_status() {
    let api = Api::pooled(false).await;
    let bucket = create_bucket(&api, "claude-pool-01").await.body;
    let id = bucket["id"].as_str().unwrap();
    let one = format!("{BUCKETS}/{{id}}");
    let uri = format!("{BUCKETS}/{id}");
    let ok = api
        .call(
            "tok-admin",
            "PATCH",
            &one,
            &uri,
            &[("If-Match", "\"1\"")],
            Some(json!({"slots": 3})),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert_eq!(ok.body["slots"], 3);
    assert_eq!(ok.header("etag"), "\"2\"");
    let stale = api
        .call(
            "tok-admin",
            "PATCH",
            &one,
            &uri,
            &[("If-Match", "\"1\"")],
            Some(json!({"slots": 4})),
        )
        .await;
    assert_eq!(stale.status, 412);
    for (verb, status) in [
        ("drain", "draining"),
        ("disable", "disabled"),
        ("enable", "ok"),
    ] {
        let r = api
            .call(
                "tok-admin",
                "POST",
                &format!("{BUCKETS}/{{id}}:{verb}"),
                &format!("{BUCKETS}/{id}:{verb}"),
                &[],
                None,
            )
            .await;
        assert_eq!(r.status, 200, "{verb}: {}", r.body);
        assert_eq!(r.body["status"], status);
    }
    let denied = api
        .call(
            "tok-ann",
            "POST",
            &format!("{BUCKETS}/{{id}}:disable"),
            &format!("{BUCKETS}/{id}:disable"),
            &[],
            None,
        )
        .await;
    assert_eq!(denied.status, 403);
    let missing = api
        .call(
            "tok-admin",
            "POST",
            &format!("{BUCKETS}/{{id}}:drain"),
            &format!("{BUCKETS}/{}:drain", uuid::Uuid::now_v7()),
            &[],
            None,
        )
        .await;
    assert_eq!(missing.status, 404);
    // The probe route needs the seat key and a credential; with the fake probe it answers.
    set_credential(&api, "tok-admin", id, &[]).await;
    let checked = api
        .call(
            "tok-admin",
            "POST",
            &format!("{BUCKETS}/{{id}}:check"),
            &format!("{BUCKETS}/{id}:check"),
            &[],
            None,
        )
        .await;
    assert_eq!(checked.status, 200, "{}", checked.body);
    assert!(checked.body["last_checked_at"].is_string());
}

#[tokio::test]
async fn recording_the_acceptance_needs_step_up() {
    let api = Api::pooled(false).await;
    let path = "/api/v1/threads/pool/pooled-acceptance";
    // A token is never a recent sign-in.
    let pat = api
        .call(
            "tok-admin",
            "POST",
            path,
            path,
            &[],
            Some(json!({"note": "n", "reference": "N-1"})),
        )
        .await;
    assert_eq!(pat.status, 403);
    assert_eq!(pat.code(), "step_up_required");
    let member = api
        .call("tok-ann", "POST", path, path, &[], Some(json!({})))
        .await;
    assert_eq!(member.status, 403);
    assert_eq!(member.code(), "forbidden");
    let list = api.call("tok-admin", "GET", path, path, &[], None).await;
    assert_eq!(list.status, 200);
    assert_eq!(list.body, json!([]));
    let denied = api.call("tok-ann", "GET", path, path, &[], None).await;
    assert_eq!(denied.status, 403);
    let _ = THREADS;
}

#[tokio::test]
async fn a_bucket_lists_the_sessions_holding_it_as_the_viewer_sees_them() {
    use wrapt_core::principal::DataClass;
    use wrapt_threads_api::BucketSharing;

    use crate::support::*;
    let api = Api::pooled(false).await;
    api.fx
        .seat("claude-pool-01", BucketSharing::Pooled, None, 2, TOKEN_A)
        .await;
    api.fx.accept_pooled().await;
    let t = api
        .fx
        .service
        .create(
            &api.fx.cx(with_classes(member(1), &[DataClass::Revenue])),
            input(json!({"goal": "rotate the staging keys"})),
        )
        .await
        .unwrap();
    let key = t.summary.key.clone();
    // Only administrators list buckets now. An administrator who cannot read the thread (it holds
    // revenue data, Dana holds none) sees the key and no title.
    let admin = api
        .call("tok-admin", "GET", BUCKETS, BUCKETS, &[], None)
        .await;
    assert_eq!(admin.status, 200, "{}", admin.body);
    let holders = admin.body[0]["holders"].as_array().expect("holders");
    assert_eq!(holders.len(), 1, "{}", admin.body);
    assert_eq!(holders[0]["ref"], key.as_str());
    assert_eq!(holders[0]["title"], Value::Null, "{}", admin.body);
    assert!(!admin.body.to_string().contains("rotate the staging keys"));
    // A bucket nobody holds has an empty list.
    api.fx
        .seat("claude-pool-02", BucketSharing::Pooled, None, 2, TOKEN_A)
        .await;
    let all = api
        .call("tok-admin", "GET", BUCKETS, BUCKETS, &[], None)
        .await;
    let empty = all
        .body
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["holders"].as_array().is_some_and(Vec::is_empty))
        .count();
    assert_eq!(empty, 1, "{}", all.body);
}

#[tokio::test]
async fn removing_a_bucket_answers_204_then_404_and_guards_use_and_roles() {
    let api = Api::pooled(false).await;
    let bucket = create_bucket(&api, "claude-pool-01").await.body;
    let id = bucket["id"].as_str().unwrap();
    let one = format!("{BUCKETS}/{{id}}");
    let uri = format!("{BUCKETS}/{id}");
    // A member and a guest session get 403; a token (never a recent sign-in) is asked to step up.
    for session in ["sess-bob", "sess-ann"] {
        let denied = api
            .call_as_session(session, "DELETE", &one, &uri, &[], None)
            .await;
        assert_eq!(denied.status, 403, "{session}: {}", denied.body);
        assert_eq!(denied.code(), "forbidden");
    }
    let pat = api.call("tok-admin", "DELETE", &one, &uri, &[], None).await;
    assert_eq!(pat.status, 403, "{}", pat.body);
    assert_eq!(pat.code(), "step_up_required");
    // A stale If-Match is a 412 and removes nothing.
    let stale = api
        .call_as_session(
            "sess-admin",
            "DELETE",
            &one,
            &uri,
            &[("If-Match", "\"9\"")],
            None,
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    // A live lease: 409 bucket_in_use.
    api.fx
        .seat(
            "aaa-held",
            wrapt_threads_api::BucketSharing::Pooled,
            None,
            1,
            TOKEN_A,
        )
        .await;
    api.fx.accept_pooled().await;
    let held = api
        .fx
        .service
        .create(
            &api.fx.cx(crate::support::member(1)),
            crate::support::start_input("holds the seat"),
        )
        .await
        .unwrap();
    assert_eq!(
        held.summary.status,
        wrapt_threads_api::ThreadStatus::Provisioning
    );
    let all = api
        .call("tok-admin", "GET", BUCKETS, BUCKETS, &[], None)
        .await;
    let in_use = all
        .body
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["in_use"] == 1)
        .expect("a held bucket");
    let held_id = in_use["id"].as_str().unwrap();
    let busy = api
        .call_as_session(
            "sess-admin",
            "DELETE",
            &one,
            &format!("{BUCKETS}/{held_id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(busy.status, 409, "{}", busy.body);
    assert_eq!(busy.reason(), "bucket_in_use");
    // The free bucket goes: 204 with no body, then 404.
    let removed = api
        .call_as_session(
            "sess-admin",
            "DELETE",
            &one,
            &uri,
            &[("If-Match", "\"1\"")],
            None,
        )
        .await;
    assert_eq!(removed.status, 204, "{}", removed.body);
    let again = api
        .call_as_session("sess-admin", "DELETE", &one, &uri, &[], None)
        .await;
    assert_eq!(again.status, 404, "{}", again.body);
    let unknown = api
        .call_as_session(
            "sess-admin",
            "DELETE",
            &one,
            &format!("{BUCKETS}/{}", uuid::Uuid::now_v7()),
            &[],
            None,
        )
        .await;
    assert_eq!(unknown.status, 404);
    let list = api
        .call("tok-admin", "GET", BUCKETS, BUCKETS, &[], None)
        .await;
    assert_eq!(list.body.as_array().unwrap().len(), 1, "{}", list.body);
}
