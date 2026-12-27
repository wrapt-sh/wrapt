//! System endpoint access control and response contracts.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use support::admin::{audit_count, check, post};
use support::settings::SettingsApi;
#[tokio::test]
async fn reads_are_admin_only_and_match_openapi() {
    let api = SettingsApi::new().await;
    check(
        &api,
        support::get("/api/v1/admin/events/consumers"),
        "/api/v1/admin/events/consumers",
        401,
    )
    .await;
    check(
        &api,
        api.tom
            .request("GET", "/api/v1/admin/events/consumers", None),
        "/api/v1/admin/events/consumers",
        403,
    )
    .await;
    let body = check(
        &api,
        api.maya
            .request("GET", "/api/v1/admin/events/consumers", None),
        "/api/v1/admin/events/consumers",
        200,
    )
    .await;
    assert!(body["items"].is_array());
    check(
        &api,
        support::get("/api/v1/admin/events/dead-letters"),
        "/api/v1/admin/events/dead-letters",
        401,
    )
    .await;
    check(
        &api,
        api.tom
            .request("GET", "/api/v1/admin/events/dead-letters", None),
        "/api/v1/admin/events/dead-letters",
        403,
    )
    .await;
    let body = check(
        &api,
        api.maya
            .request("GET", "/api/v1/admin/events/dead-letters", None),
        "/api/v1/admin/events/dead-letters",
        200,
    )
    .await;
    assert!(body["items"].is_array());
}

#[tokio::test]
async fn unknown_consumers_and_dead_letters_and_reset_step_up() {
    let api = SettingsApi::new().await;
    for verb in ["unblock", "reset", "replay"] {
        let path = format!("/api/v1/admin/events/consumers/unknown:{verb}");
        let template = format!("/api/v1/admin/events/consumers/{{name}}:{verb}");
        check(
            &api,
            post(
                &api,
                &path,
                if verb == "reset" {
                    Some(json!({"to_feed_seq":0}))
                } else {
                    None
                },
            ),
            &template,
            404,
        )
        .await;
    }
    for verb in ["retry", "skip"] {
        let path = format!(
            "/api/v1/admin/events/dead-letters/{}:{verb}",
            uuid::Uuid::from_u128(1)
        );
        let template = format!("/api/v1/admin/events/dead-letters/{{id}}:{verb}");
        check(&api, post(&api, &path, None), &template, 404).await;
    }
    assert_eq!(audit_count(&api, "events.consumer.reset").await, 0);
    support::admin::advance(&api);
    let path = "/api/v1/admin/events/consumers/unknown:reset";
    let body = check(
        &api,
        post(&api, path, Some(json!({"to_feed_seq":0}))),
        "/api/v1/admin/events/consumers/{name}:reset",
        403,
    )
    .await;
    assert_eq!(body["code"], "step_up_required");
}

async fn parked(api: &SettingsApi, n: u128, acl: serde_json::Value, retained: bool) {
    let id = uuid::Uuid::from_u128(n);
    if retained {
        sqlx::query("INSERT INTO events.outbox(id,type,schema_version,module,actor,subject_ref,subject_id,payload,acl,correlation_id,feed_seq) VALUES($1,'tasks.task.updated',1,'tasks',$2,'T-1',$1,'{\"changes\":{}}',$3,$1,$4)")
            .bind(id).bind(json!({"type":"user","user_id":support::MAYA})).bind(acl).bind(i64::try_from(n).unwrap()).execute(api.t.test.admin()).await.unwrap();
    }
    sqlx::query("INSERT INTO events.dead_letter(id,consumer,event_id,feed_seq,reason,error,attempts,parked_at) VALUES($1,'audit.domain_writes',$1,$2,'failed','fictional-secret',2,'2026-10-25T12:00:00Z')")
        .bind(id).bind(i64::try_from(n).unwrap()).execute(api.t.test.admin()).await.unwrap();
}
#[tokio::test]
async fn errors_follow_event_acl_snapshots_for_dead_letters_and_blocked_consumers() {
    let api = SettingsApi::new().await;
    let org = json!({"visibility":"org","principals":[],"data_class":null});
    for (n, acl, retained) in [
        (1, org.clone(), true),
        (
            2,
            json!({"visibility":"org","principals":[],"data_class":"revenue"}),
            true,
        ),
        (
            3,
            json!({"visibility":"restricted","principals":[support::TOM],"data_class":null}),
            true,
        ),
        (4, org, false),
    ] {
        parked(&api, n, acl, retained).await;
    }
    let path = "/api/v1/admin/events/dead-letters";
    let body = check(&api, api.maya.request("GET", path, None), path, 200).await;
    for row in body["items"].as_array().unwrap() {
        let visible = row["id"] == uuid::Uuid::from_u128(1).to_string();
        assert_eq!(row["error_hidden"], !visible);
        if visible {
            assert_eq!(row["error"], "fictional-secret");
        } else {
            assert!(row["error"].is_null());
        }
    }
    let expired_skip = format!(
        "/api/v1/admin/events/dead-letters/{}:skip",
        uuid::Uuid::from_u128(4)
    );
    check(
        &api,
        post(&api, &expired_skip, None),
        "/api/v1/admin/events/dead-letters/{id}:skip",
        409,
    )
    .await;
    assert_eq!(audit_count(&api, "events.dead_letter.skipped").await, 0);
    for pos in 0..4i64 {
        sqlx::query("INSERT INTO events.consumer(name,last_feed_seq,state,blocked_reason,last_error) VALUES('audit.domain_writes',$1,'blocked','failed','fictional-secret') ON CONFLICT(name) DO UPDATE SET last_feed_seq=$1").bind(pos).execute(api.t.test.admin()).await.unwrap();
        let body = check(
            &api,
            api.maya
                .request("GET", "/api/v1/admin/events/consumers", None),
            "/api/v1/admin/events/consumers",
            200,
        )
        .await;
        let row = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "audit.domain_writes")
            .unwrap();
        assert_eq!(row["error_hidden"], pos != 0);
        assert_eq!(row["last_error"].is_null(), pos != 0);
    }
    let first = check(
        &api,
        api.maya.request(
            "GET",
            &format!("{path}?limit=1&consumer=audit.domain_writes&state=open"),
            None,
        ),
        path,
        200,
    )
    .await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = check(
        &api,
        api.maya.request(
            "GET",
            &format!("{path}?limit=1&consumer=audit.domain_writes&state=open&cursor={cursor}"),
            None,
        ),
        path,
        200,
    )
    .await;
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
    check(
        &api,
        api.maya
            .request("GET", &format!("{path}?state=all&cursor={cursor}"), None),
        path,
        400,
    )
    .await;
    for query in [
        "state=invalid",
        "limit=0",
        "limit=201",
        "cursor=invalid",
        "unknown=1",
    ] {
        check(
            &api,
            api.maya.request("GET", &format!("{path}?{query}"), None),
            path,
            400,
        )
        .await;
    }
}
#[tokio::test]
async fn cursor_reset_clears_restricted_errors_before_visible_events() {
    let api = SettingsApi::new().await;
    parked(
        &api,
        1,
        json!({"visibility":"restricted","principals":[support::TOM],"data_class":null}),
        true,
    )
    .await;
    parked(
        &api,
        2,
        json!({"visibility":"org","principals":[],"data_class":null}),
        true,
    )
    .await;
    sqlx::query("INSERT INTO events.consumer(name,last_feed_seq,state,blocked_reason,last_error) VALUES('audit.domain_writes',0,'blocked','failed','fictional-secret')")
        .execute(api.t.test.admin()).await.unwrap();
    let list_path = "/api/v1/admin/events/consumers";
    let before = check(
        &api,
        api.maya.request("GET", list_path, None),
        list_path,
        200,
    )
    .await;
    let blocked = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "audit.domain_writes")
        .unwrap();
    assert!(blocked["last_error"].is_null());
    assert_eq!(blocked["error_hidden"], true);

    let reset = check(
        &api,
        post(
            &api,
            "/api/v1/admin/events/consumers/audit.domain_writes:reset",
            Some(json!({"to_feed_seq":1})),
        ),
        "/api/v1/admin/events/consumers/{name}:reset",
        200,
    )
    .await;
    let after = check(
        &api,
        api.maya.request("GET", list_path, None),
        list_path,
        200,
    )
    .await;
    let listed = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "audit.domain_writes")
        .unwrap();
    for (source, row) in [("reset", &reset), ("list", listed)] {
        assert!(
            row["last_error"].is_null(),
            "{source} leaked the old error: {row}"
        );
        assert_eq!(row["error_hidden"], false, "{source}: {row}");
        assert_eq!(row["last_feed_seq"], 1);
        assert_eq!(row["state"], "blocked");
        assert_eq!(row["blocked_reason"], "failed");
    }
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT last_error FROM events.consumer WHERE name='audit.domain_writes'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert!(stored.is_none());
    assert_eq!(audit_count(&api, "events.consumer.reset").await, 1);
}

#[tokio::test]
async fn consumer_actions_skip_retry_and_replay_write_exact_audits_and_roll_back_on_failure() {
    let api = SettingsApi::new().await;
    let acl = json!({"visibility":"org","principals":[],"data_class":null});
    for n in 1..=3 {
        parked(&api, n, acl.clone(), true).await;
    }
    sqlx::query("INSERT INTO events.consumer(name,last_feed_seq,state,blocked_reason,last_error) VALUES('audit.domain_writes',0,'blocked','failed','fictional-secret')").execute(api.t.test.admin()).await.unwrap();
    let path = "/api/v1/admin/events/consumers/audit.domain_writes:unblock";
    for _ in 0..2 {
        check(
            &api,
            post(&api, path, None),
            "/api/v1/admin/events/consumers/{name}:unblock",
            200,
        )
        .await;
    }
    assert_eq!(audit_count(&api, "events.consumer.unblocked").await, 1);
    let path = "/api/v1/admin/events/consumers/audit.domain_writes:reset";
    for pos in [-1, 4] {
        check(
            &api,
            post(&api, path, Some(json!({"to_feed_seq":pos}))),
            "/api/v1/admin/events/consumers/{name}:reset",
            422,
        )
        .await;
    }
    for _ in 0..2 {
        check(
            &api,
            post(&api, path, Some(json!({"to_feed_seq":2}))),
            "/api/v1/admin/events/consumers/{name}:reset",
            200,
        )
        .await;
    }
    assert_eq!(audit_count(&api, "events.consumer.reset").await, 1);
    let skip = format!(
        "/api/v1/admin/events/dead-letters/{}:skip",
        uuid::Uuid::from_u128(1)
    );
    check(
        &api,
        post(&api, &skip, None),
        "/api/v1/admin/events/dead-letters/{id}:skip",
        200,
    )
    .await;
    check(
        &api,
        post(&api, &skip, None),
        "/api/v1/admin/events/dead-letters/{id}:skip",
        409,
    )
    .await;
    assert_eq!(audit_count(&api, "events.dead_letter.skipped").await, 1);
    let retry = format!(
        "/api/v1/admin/events/dead-letters/{}:retry",
        uuid::Uuid::from_u128(2)
    );
    let body = check(
        &api,
        post(&api, &retry, None),
        "/api/v1/admin/events/dead-letters/{id}:retry",
        200,
    )
    .await;
    assert_eq!(body["resolved"], true);
    let replay = "/api/v1/admin/events/consumers/audit.domain_writes:replay";
    let body = check(
        &api,
        post(&api, replay, None),
        "/api/v1/admin/events/consumers/{name}:replay",
        200,
    )
    .await;
    assert_eq!(body["resolved"], 1);
    assert_eq!(
        audit_count(&api, "events.dead_letter.retry_requested").await,
        1
    );
    assert_eq!(
        audit_count(&api, "events.consumer.replay_requested").await,
        1
    );
    assert_eq!(audit_count(&api, "events.dead_letter.retried").await, 2);
    sqlx::raw_sql("REVOKE INSERT ON audit.entry FROM harness_events")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let response = support::send(
        &api.app,
        post(&api, path, Some(json!({"to_feed_seq":1}))),
        None,
    )
    .await;
    assert_eq!(response.status(), 500);
    let pos: i64 = sqlx::query_scalar(
        "SELECT last_feed_seq FROM events.consumer WHERE name='audit.domain_writes'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(pos, 2);
    assert_eq!(audit_count(&api, "events.consumer.reset").await, 1);
}
#[tokio::test]
async fn skip_requires_step_up_and_every_event_write_obeys_maintenance_and_agent_denial() {
    let api = SettingsApi::new().await;
    let id = uuid::Uuid::from_u128(1).to_string();
    let retry = format!("/api/v1/admin/events/dead-letters/{id}:retry");
    let skip = format!("/api/v1/admin/events/dead-letters/{id}:skip");
    let routes = [
        (
            "GET",
            "/api/v1/admin/events/consumers",
            "/api/v1/admin/events/consumers",
            None,
        ),
        (
            "GET",
            "/api/v1/admin/events/dead-letters",
            "/api/v1/admin/events/dead-letters",
            None,
        ),
        (
            "POST",
            "/api/v1/admin/events/consumers/audit.domain_writes:unblock",
            "/api/v1/admin/events/consumers/{name}:unblock",
            None,
        ),
        (
            "POST",
            "/api/v1/admin/events/consumers/audit.domain_writes:reset",
            "/api/v1/admin/events/consumers/{name}:reset",
            Some(json!({"to_feed_seq":0})),
        ),
        (
            "POST",
            "/api/v1/admin/events/consumers/audit.domain_writes:replay",
            "/api/v1/admin/events/consumers/{name}:replay",
            None,
        ),
        (
            "POST",
            retry.as_str(),
            "/api/v1/admin/events/dead-letters/{id}:retry",
            None,
        ),
        (
            "POST",
            skip.as_str(),
            "/api/v1/admin/events/dead-letters/{id}:skip",
            None,
        ),
    ];
    support::admin::agents_refused(&api, &routes).await;
    for (method, path, template, body) in &routes {
        check(
            &api,
            api.tom.request(method, path, body.clone()),
            template,
            403,
        )
        .await;
    }
    support::admin::maintenance(&api).await;
    for (method, path, template, body) in &routes {
        if *method == "POST" {
            check(&api, post(&api, path, body.clone()), template, 503).await;
        }
    }
    let api = SettingsApi::new().await;
    support::admin::advance(&api);
    let body = check(
        &api,
        post(&api, &skip, None),
        "/api/v1/admin/events/dead-letters/{id}:skip",
        403,
    )
    .await;
    assert_eq!(body["code"], "step_up_required");
}
