//! Every call passes through the real HTTP layers and OpenAPI response validator.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use support::{review::*, user};

#[tokio::test]
async fn http_create_replay_get_and_problems() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    let d = draft(Some(&t), "http", "name", json!("B"));
    let r = api.propose("u1", &d).await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    assert_eq!(r.headers["cache-control"], "no-store");
    let key = r.body["key"].as_str().unwrap();
    assert_eq!(api.propose("u1", &d).await.status, 200);
    let get = api.proposal("u1", key).await;
    assert_eq!(get.status, 200);
    assert_eq!(get.headers["etag"], "\"1\"");
    assert!(get.body["transitions"].as_array().unwrap().is_empty());
    assert!(get.body.get("payload").is_none());
    assert!(get.body.get("submitted").is_none());
    let mut changed = d.clone();
    changed.rationale_md = Some("other".into());
    let r = api.propose("u1", &changed).await;
    assert_eq!(r.status, 422);
    assert_eq!(r.code(), "idempotency_key_reused");
    changed.idempotency_key = "large".into();
    changed.rationale_md = Some("x".repeat(65537));
    let r = api.propose("u1", &changed).await;
    assert_eq!(r.status, 413);
    assert_eq!(r.code(), "payload_too_large");
    fx.handler
        .refuse_validation(wrapt_shell_api::ApplyError::Stale {
            current: json!({"version":2,"fields":{"name":"A"}}),
        });
    let mut stale = d.clone();
    stale.idempotency_key = "stale".into();
    let r = api.propose("u1", &stale).await;
    assert_eq!(r.status, 409);
    assert_eq!(r.code(), "proposal_stale");
    assert_eq!(r.body["current"]["version"], 2);
    let r = api
        .call(
            "agent-review",
            "POST",
            "/api/v1/review/proposals",
            "/api/v1/review/proposals",
            Some(serde_json::to_value(&d).unwrap()),
        )
        .await;
    assert_eq!(r.status, 428);
    let r = api
        .call(
            "u1",
            "POST",
            "/api/v1/review/proposals",
            "/api/v1/review/proposals",
            Some(json!({"unknown":true})),
        )
        .await;
    assert!(r.status == 400 || r.status == 422);
    assert_eq!(
        api.proposal("u1", "00000000-0000-7000-8000-000000000088")
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn http_list_filters_cursor_binding_cap_and_test_visibility() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A","city":"X"})).await;
    let mut ps = vec![];
    for n in 0..3 {
        let mut d = draft(Some(&t), &format!("p{n}"), &format!("field{n}"), json!("B"));
        d.reviewers = vec![user(1), user(2)];
        ps.push(fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal);
    }
    let first = api
        .proposals("u1", "state=pending&reviewer=me&limit=1")
        .await;
    assert_eq!(first.status, 200);
    assert_eq!(first.body["items"].as_array().unwrap().len(), 1);
    let cursor = first.body["next_cursor"].as_str().unwrap();
    let next = api
        .proposals(
            "u1",
            &format!("state=pending&reviewer=me&limit=1&cursor={cursor}"),
        )
        .await;
    assert_eq!(next.status, 200);
    assert_ne!(next.body["items"][0]["id"], first.body["items"][0]["id"]);
    let wrong = api
        .proposals(
            "u1",
            &format!("state=rejected&reviewer=me&limit=1&cursor={cursor}"),
        )
        .await;
    assert_eq!(wrong.status, 400);
    assert_eq!(wrong.code(), "cursor_mismatch");
    for query in [
        "limit=201",
        "limit=0",
        "state=unknown",
        "reviewer=someone",
        "unknown=1",
        "kind=x&kind=y",
        "cursor=bad",
    ] {
        assert_eq!(api.proposals("u1", query).await.status, 400, "{query}");
    }
    for query in [
        format!(
            "source=user&kind={FIELD}&target={}&reviewer=me",
            t.reference
        ),
        "state=pending".into(),
    ] {
        assert_eq!(
            api.proposals("u1", &query).await.body["items"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }
    assert!(
        api.proposals("u1", "target=FX-99999").await.body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    sqlx::query("UPDATE shell.proposal SET test=true WHERE id=$1")
        .bind(ps[0].id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        api.proposals("u1", "").await.body["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(
        api.proposals("u1", "test=true").await.body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        api.proposals("u1", "test=true&source=user").await.body["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        api.decide_proposal(
            "u1",
            &ps[0].key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1)
        )
        .await
        .status,
        409
    );
}

#[tokio::test]
async fn http_missing_handler_has_null_diff_and_uuid_paths_work() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&t), "handler", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    assert_eq!(fx.api().proposal("u1", &p.id.to_string()).await.status, 200);
    let mut deps = fx.deps.clone();
    deps.registry = std::sync::Arc::new(
        wrapt_shell::register_shell_types(wrapt_shell::ShellRegistry::builder())
            .build()
            .unwrap(),
    );
    let api = support::http::Api::new(deps, fx.clock.clone());
    let r = api.proposal("u1", &p.key.to_string()).await;
    assert_eq!(r.status, 200);
    assert!(r.body.get("diff").unwrap().is_null());
}

#[test]
fn review_registration_defaults_and_schedule_match_the_plan() {
    let config = wrapt_shell::ReviewConfig::default();
    assert_eq!(config.lease, std::time::Duration::from_secs(120));
    assert_eq!(config.max_attempts, 5);
    let schedule = wrapt_shell::expire_schedule();
    assert_eq!(schedule.name, "review.expire");
    assert_eq!(schedule.cron, "17 * * * *");
    let graph = wrapt_shell::module_graph();
    assert_eq!(graph.schema, wrapt_shell::SCHEMA);
    assert_eq!(graph.module, "review");
    assert_eq!(graph.prefixes[0].route, "/review/{key}");
    let registry = wrapt_shell::register_shell_types(wrapt_shell::ShellRegistry::builder())
        .build()
        .unwrap();
    let request = registry.spec("review.request").unwrap();
    assert!(!request.done_allowed);
    assert!(request.resolve_on.is_empty());
    assert!(registry.condition("review.request").is_some());
    assert!(registry.spec("review.apply_failed").is_some());
}

#[tokio::test]
async fn http_idempotency_declares_targets_including_stale_problems() {
    let fx = ReviewFx::new().await;
    let api = fx.replay_api();
    let t = fx.target(json!({"name":"sensitive-current"})).await;
    let d = draft(Some(&t), "header-replay", "name", json!("B"));
    let body = serde_json::to_value(&d).unwrap();
    let first = api
        .call_with(
            "u1",
            "POST",
            "/api/v1/review/proposals",
            "/api/v1/review/proposals",
            Some(body.clone()),
            "application/json",
            &[("Idempotency-Key", "first")],
        )
        .await;
    assert_eq!(first.status, 201);
    let same = api
        .call_with(
            "u1",
            "POST",
            "/api/v1/review/proposals",
            "/api/v1/review/proposals",
            Some(body.clone()),
            "application/json",
            &[("Idempotency-Key", "first")],
        )
        .await;
    assert_eq!(same.status, 201);
    assert_eq!(same.body, first.body);
    let mut stale = d.clone();
    stale.idempotency_key = "stale-header".into();
    let stale = serde_json::to_value(stale).unwrap();
    fx.handler
        .refuse_validation(wrapt_shell_api::ApplyError::Stale {
            current: json!({"version":2,"fields":{"name":"sensitive-current"}}),
        });
    let first_stale = api
        .call_with(
            "u1",
            "POST",
            "/api/v1/review/proposals",
            "/api/v1/review/proposals",
            Some(stale.clone()),
            "application/json",
            &[("Idempotency-Key", "stale")],
        )
        .await;
    assert_eq!(first_stale.code(), "proposal_stale");
    fx.restrict_target(&t, &[2]).await;
    for (header, body) in [("first", body), ("stale", stale)] {
        let replay = api
            .call_with(
                "u1",
                "POST",
                "/api/v1/review/proposals",
                "/api/v1/review/proposals",
                Some(body),
                "application/json",
                &[("Idempotency-Key", header)],
            )
            .await;
        assert_eq!(replay.code(), "conflict");
        assert!(!replay.body.to_string().contains("sensitive-current"));
        assert!(replay.body.get("current").is_none());
    }
    let mut create = draft(None, "creation-replay", "name", json!("B"));
    create.kind = CREATE.into();
    create.payload = json!({"fields":{"name":"New"}});
    let body = serde_json::to_value(create).unwrap();
    for expected in [201, 409] {
        let r = api
            .call_with(
                "u1",
                "POST",
                "/api/v1/review/proposals",
                "/api/v1/review/proposals",
                Some(body.clone()),
                "application/json",
                &[("Idempotency-Key", "creation")],
            )
            .await;
        assert_eq!(r.status, expected);
    }
}
