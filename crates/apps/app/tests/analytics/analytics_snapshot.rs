//! The ingestion snapshot route on the internal listener (DT3a A5, plan D2): absent
//! from the public listener, only for a `web:admin` service account listed in
//! `[analytics] collect_accounts`, expanded consent groups, hashed write keys, no expired browser
//! keys or revoked write keys, `no-store` and conditional `304`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::Value;
use sha2::{Digest, Sha256};
use support::{
    TestApp, body_json, build_on, config, grant_platform_roles, header_of, http_app,
    load_fixture_people, send,
};
use wrapt_analytics::AnalyticsDeps;
use wrapt_analytics_api::{
    CreateProperty, CreateWriteKey, HostEntry, PropertyKind, SetConsentPolicy,
};
use wrapt_app::{ProcessRole, http};
use wrapt_core::Ctx;
use wrapt_identity::{CreateServiceAccount, CreatedServiceAccount};
use wrapt_testkit::TestDb;

const LISTENER: (&str, &str) = ("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:18083");
const PATH: &str = "/api/internal/analytics/collect/snapshot";

async fn account(t: &TestApp, name: &str, scope: &str) -> CreatedServiceAccount {
    t.app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("snapshot-test", t.clock.clone()),
            CreateServiceAccount {
                name: name.to_owned(),
                scopes: vec![scope.parse().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
}

struct World {
    t: TestApp,
    collector: CreatedServiceAccount,
    unlisted: CreatedServiceAccount,
    weak: CreatedServiceAccount,
    write_secret: String,
}

fn deps(t: &TestApp) -> AnalyticsDeps {
    let p = &t.app.platform;
    AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: wrapt_jobs::LateJobs::new(),
    }
}

async fn world(listed: bool) -> World {
    Box::pin(world_with(listed, true)).await
}

/// `run_salts_job` false leaves the hourly salts job unrun, as in the minutes after a property
/// is created.
async fn world_with(listed: bool, run_salts_job: bool) -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[LISTENER]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let collector = account(&t, "collect-edge", "web:admin").await;
    let unlisted = account(&t, "other-edge", "web:admin").await;
    let weak = account(&t, "weak-edge", "tasks:read").await;
    let mut cfg = config(&t.test, &[LISTENER]);
    cfg.analytics.collect_accounts = if listed {
        vec![collector.id, weak.id]
    } else {
        vec![]
    };
    let t = build_on(t.test, cfg, ProcessRole::Server, vec![]).await;

    // Seed through the service as the system principal.
    let service = wrapt_analytics::service(deps(&t));
    let cx = Ctx::system("snapshot-test", t.clock.clone());
    let made = service
        .create(
            &cx,
            CreateProperty {
                slug: "shop".into(),
                name: "Fictional shop".into(),
                kind: PropertyKind::Web,
                namespace: None,
                timezone: Some("Europe/Berlin".into()),
                cookie_domain: Some(".shop.example".into()),
                hosts: vec![HostEntry {
                    host: "www.shop.example".into(),
                    environment: "production".into(),
                }],
                internal_networks: vec!["192.0.2.0/24".into()],
                write_key_label: None,
            },
        )
        .await
        .unwrap();
    service
        .set_consent_policy(
            &cx,
            "shop",
            SetConsentPolicy {
                default_mode: Some(wrapt_analytics_api::ConsentMode::Full),
                modes: [
                    ("EEA", "consent_required"),
                    ("UK", "consent_required"),
                    ("DE", "full"),
                    ("FR", "exempt_measurement"),
                    ("US-CA", "consent_required"),
                ]
                .into_iter()
                .map(|(k, v)| {
                    (
                        k.to_owned(),
                        wrapt_analytics_api::ConsentMode::parse(v).unwrap(),
                    )
                })
                .collect(),
            },
        )
        .await
        .unwrap();
    // A rotated-out browser key whose overlap is over, and a revoked write key.
    service.rotate_browser_key(&cx, "shop").await.unwrap();
    sqlx::query("UPDATE analytics.browser_key SET expires_at = $1 WHERE expires_at IS NOT NULL")
        .bind(wrapt_core::Timestamp::from_microsecond(1_000_000).unwrap())
        .execute(t.test.admin())
        .await
        .unwrap();
    let extra = service
        .create_write_key(
            &cx,
            "shop",
            CreateWriteKey {
                label: "old".into(),
            },
        )
        .await
        .unwrap();
    service
        .revoke_write_key(&cx, "shop", extra.id)
        .await
        .unwrap();
    if run_salts_job {
        wrapt_analytics::ensure_salts(&deps(&t), &cx).await.unwrap();
    }
    World {
        t,
        collector,
        unlisted,
        weak,
        write_secret: made.write_key.secret,
    }
}

fn get(token: Option<&str>, extra: &[(&str, &str)]) -> Request<Body> {
    let mut b = Request::builder().method("GET").uri(PATH);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    for (k, v) in extra {
        b = b.header(*k, *v);
    }
    b.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn the_route_is_internal_and_only_for_listed_web_admin_accounts() {
    let w = Box::pin(world(true)).await;
    let sandbox = http::sandbox_app(&w.t.app).unwrap();
    let public = http_app(&w.t);

    for token in [Some(w.collector.token.as_str()), None] {
        assert_eq!(send(&public, get(token, &[]), None).await.status(), 404);
    }
    assert_eq!(send(&sandbox, get(None, &[]), None).await.status(), 401);
    assert_eq!(
        send(&sandbox, get(Some(&w.unlisted.token), &[]), None)
            .await
            .status(),
        403,
        "a web:admin account that is not listed"
    );
    assert_eq!(
        send(&sandbox, get(Some(&w.weak.token), &[]), None)
            .await
            .status(),
        403,
        "a listed account without web:admin"
    );
    assert_eq!(
        send(&sandbox, get(Some(&w.collector.token), &[]), None)
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn an_empty_account_list_fails_closed() {
    let w = Box::pin(world(false)).await;
    let sandbox = http::sandbox_app(&w.t.app).unwrap();
    assert_eq!(
        send(&sandbox, get(Some(&w.collector.token), &[]), None)
            .await
            .status(),
        403
    );
}

#[tokio::test]
async fn the_document_has_expanded_policies_hashed_keys_and_salts() {
    let w = Box::pin(world(true)).await;
    let sandbox = http::sandbox_app(&w.t.app).unwrap();
    let res = send(&sandbox, get(Some(&w.collector.token), &[]), None).await;
    assert_eq!(res.status(), 200);
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    let etag = header_of(&res, "etag").to_owned();
    let doc = body_json(res).await;
    assert_eq!(
        doc["schema_version"],
        wrapt_analytics_api::SNAPSHOT_SCHEMA_VERSION
    );
    assert_eq!(
        doc["registry"],
        serde_json::json!([]),
        "no namespace has a registry yet"
    );
    assert_eq!(doc["forward_goals"], serde_json::json!([]));
    let p = &doc["properties"][0];
    assert_eq!(p["slug"], "shop");
    assert_eq!(p["timezone"], "Europe/Berlin");
    assert_eq!(p["cookie_domain"], ".shop.example");
    assert_eq!(p["hosts"][0]["host"], "www.shop.example");
    assert_eq!(p["internal_networks"][0], "192.0.2.0/24");
    // Only the current browser key: the overlap key has expired.
    let keys = p["browser_keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert!(keys[0]["key"].as_str().unwrap().starts_with("hxpk_"));
    assert!(keys[0]["expires_at"].is_null());
    // Only the live write key, as a hash.
    let expected: String = Sha256::digest(w.write_secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(p["write_key_hashes"], serde_json::json!([expected]));
    assert!(!doc.to_string().contains(&w.write_secret));
    // Expanded policy.
    let policy = &p["consent_policy"];
    assert_eq!(policy["version"], 2);
    assert_eq!(policy["default_mode"], "full");
    let modes = &policy["modes"];
    assert_eq!(modes["NO"], "consent_required");
    assert_eq!(modes["GB"], "consent_required");
    assert_eq!(modes["DE"], "full", "an explicit country beats the group");
    assert_eq!(modes["FR"], "exempt_measurement");
    assert_eq!(modes["US-CA"], "consent_required");
    assert!(modes.get("EEA").is_none() && modes.get("UK").is_none());
    // Salts for today and tomorrow.
    let salts = doc["salts"].as_array().unwrap();
    assert_eq!(salts.len(), 2);
    assert!(
        salts
            .iter()
            .all(|s| s["property_id"] == p["id"] && s["salt"].as_str().unwrap().len() == 24)
    );

    // Conditional request.
    let res = send(
        &sandbox,
        get(
            Some(&w.collector.token),
            &[("if-none-match", etag.as_str())],
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 304);
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    let res = send(
        &sandbox,
        get(Some(&w.collector.token), &[("if-none-match", "\"other\"")]),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    let _: Value = body_json(res).await;
}

#[tokio::test]
async fn a_new_property_has_its_salts_before_the_hourly_job_runs() {
    // Review M6: cookieless events of a new property were dropped (`NoSalt`) until the salts job.
    let w = Box::pin(world_with(true, false)).await;
    let sandbox = http::sandbox_app(&w.t.app).unwrap();
    let res = send(&sandbox, get(Some(&w.collector.token), &[]), None).await;
    assert_eq!(res.status(), 200);
    let doc = body_json(res).await;
    let p = &doc["properties"][0];
    let salts = doc["salts"].as_array().unwrap();
    assert_eq!(
        salts.len(),
        2,
        "today's and tomorrow's salt, created with the property"
    );
    assert!(
        salts
            .iter()
            .all(|s| s["property_id"] == p["id"] && s["salt"].as_str().unwrap().len() == 24)
    );
    let days: std::collections::BTreeSet<&str> =
        salts.iter().map(|s| s["day"].as_str().unwrap()).collect();
    assert_eq!(days.len(), 2);
    // The job after it finds nothing to create.
    let cx = Ctx::system("snapshot-test", w.t.clock.clone());
    let done = wrapt_analytics::ensure_salts(&deps(&w.t), &cx)
        .await
        .unwrap();
    assert_eq!(done.created, 0);
}

/// Plan decision 2 (PL7 Analytics): the collector's configuration is not behind the plugin gate,
/// so a collector never runs on a stale snapshot while Analytics is disabled or in maintenance.
#[tokio::test]
async fn the_route_keeps_answering_while_analytics_is_disabled_or_in_maintenance() {
    let w = Box::pin(world(true)).await;
    let sandbox = http::sandbox_app(&w.t.app).unwrap();
    let ok = send(&sandbox, get(Some(&w.collector.token), &[]), None).await;
    assert_eq!(ok.status(), 200);

    for state in [
        wrapt_plugins_api::PluginState::Disabled,
        wrapt_plugins_api::PluginState::Maintenance,
    ] {
        w.t.app.platform.plugin_gate.set("analytics", state);
        let res = send(&sandbox, get(Some(&w.collector.token), &[]), None).await;
        assert_eq!(res.status(), 200, "{state:?}");
    }

    w.t.app
        .platform
        .plugin_gate
        .set("analytics", wrapt_plugins_api::PluginState::Enabled);
    let res = send(&sandbox, get(Some(&w.collector.token), &[]), None).await;
    assert_eq!(res.status(), 200);
}
