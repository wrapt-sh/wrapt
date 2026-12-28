//! The funnel end to end (DT3b B6, plan D10, D20): a visitor's site pageviews go through the real
//! edge (browser path, consent granted), a signup `alias` and `identify` arrive from the server
//! SDK path with a write key, and app events follow for the new user. After the edge has flushed,
//! the real identity job runs and the override dictionary reloads: every event of the visitor and
//! of the user resolves to one canonical person, the Postgres identity graph holds the link, and
//! the session job puts the site pageviews into a session of that same person.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and `WRAPT_TEST_S3_*` (the
//! test skips without them and fails under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use crate::fixtures;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fixtures::{
    ANON, NAMESPACE, PROPERTY_ID, alias, consent, identify, msg_id, page, snapshot, ts,
};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use support::analytics_world::*;
use tower::ServiceExt;
use wrapt_analytics::{IdentityDeps, run_identity, run_sessions};
use wrapt_analytics_ingest::ids::{person_id_for_anonymous, person_id_for_user};
use wrapt_collect::batch::Ingestor;
use wrapt_collect::clock::Clock;
use wrapt_collect::config::{ArchiveConfig, BatchConfig};
use wrapt_collect::sinks::archive::S3ArchiveStore;
use wrapt_collect::sinks::clickhouse::ClickHouseSink;
use wrapt_collect::{EdgeState, HttpSettings, Readiness, ScriptFiles, edge_router};
use wrapt_config::Secret;
use wrapt_core::Ctx;

const WRITE_KEY: &str = "hxs_example_write_key";
const BROWSER_KEY: &str = "hxk_example";
const HOST: &str = "www.shop.example";
const USER: &str = "user-funnel-1";

struct Edge {
    app: Router,
    ingestor: Arc<Ingestor>,
}

impl Edge {
    fn start(w: &World) -> Self {
        let env = |n: &str| std::env::var(n).unwrap_or_default();
        let archive = ArchiveConfig {
            endpoint: env("WRAPT_TEST_S3_ENDPOINT"),
            region: std::env::var("WRAPT_TEST_S3_REGION").unwrap_or_else(|_| "garage".into()),
            access_key_id: Secret::new(env("WRAPT_TEST_S3_ACCESS_KEY")),
            secret_access_key: Secret::new(env("WRAPT_TEST_S3_SECRET_KEY")),
            events_bucket: w.raw.clone(),
            pii_bucket: w.pii.clone(),
            force_path_style: true,
        };
        let cfg = BatchConfig {
            retry_initial_ms: 100,
            retry_max_ms: 500,
            sink_timeout_secs: 5,
            shutdown_grace_secs: 5,
            ..BatchConfig::default()
        };
        let clock = Clock::starting_at(ts("2026-10-27T10:00:10Z"));
        let ingestor = Arc::new(Ingestor::start(
            cfg,
            "collect-0",
            clock,
            Arc::new(ClickHouseSink::new(&w.handle, &w.db)),
            Arc::new(S3ArchiveStore::new(&archive, Duration::from_secs(5))),
        ));
        let readiness = Readiness::new();
        readiness.set_ready();
        let handle = wrapt_collect::snapshot::SnapshotHandle::default();
        let mut snap = snapshot();
        let hash: String = Sha256::digest(WRITE_KEY.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        snap.properties[0].write_key_hashes = vec![hash];
        handle.set(snap);
        let state = EdgeState {
            readiness,
            snapshot: handle,
            pipeline: fixtures::pipeline_arc(true).clone(),
            ingestor: ingestor.clone(),
            clock,
            settings: Arc::new(HttpSettings {
                country_header: "CloudFront-Viewer-Country".into(),
                region_header: "CloudFront-Viewer-Country-Region".into(),
                trust_country_header: true,
                trust_forwarded_host: false,
                way: wrapt_collect::Way::Edge,
            }),
            policy: None,
            scripts: Arc::new(ScriptFiles::default()),
        };
        Self {
            app: edge_router(state),
            ingestor,
        }
    }

    async fn post(&self, request: Request<Body>) -> StatusCode {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let _ = response.into_body().collect().await;
        status
    }

    async fn server(&self, messages: &[Value]) -> StatusCode {
        let auth = format!("Basic {}", STANDARD.encode(format!("{WRITE_KEY}:")));
        let body = json!({"batch": messages, "sentAt": "2026-10-27T10:00:00Z"});
        self.post(
            Request::post("/v1/batch")
                .header("content-type", "application/json")
                .header("authorization", auth)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    async fn browser(&self, messages: &[Value]) -> StatusCode {
        let body =
            json!({"writeKey": BROWSER_KEY, "sentAt": "2026-10-27T10:00:00Z", "batch": messages});
        self.post(
            Request::post("/v1/e")
                .header("content-type", "text/plain")
                .header("cloudfront-viewer-country", "US")
                .header("cloudfront-viewer-country-region", "NY")
                .header("user-agent", fixtures::UA)
                .header("origin", format!("https://{HOST}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    /// Waits (real time) until every sealed batch is archived, then stops the edge.
    async fn flush(&self, sealed: u64) {
        tokio::time::sleep(Duration::from_millis(900)).await;
        for _ in 0..400 {
            let c = self.ingestor.counters();
            if c.batches_sealed >= sealed
                && c.archive_batches_ok + c.batches_dropped == c.batches_sealed
            {
                self.ingestor.shutdown().await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "timed out waiting for the edge: {:?}",
            self.ingestor.counters()
        );
    }
}

fn app_track(n: u32, event: &str) -> Value {
    json!({
        "type": "track", "event": event, "userId": USER,
        "messageId": msg_id(n), "timestamp": "2026-10-27T09:59:59Z",
        "properties": {"plan": "team"}
    })
}

#[tokio::test]
async fn a_visitor_who_signs_up_is_one_person_across_the_site_and_the_app() {
    let Some(w) = world("funnel").await else {
        return;
    };
    let edge = Edge::start(&w);
    let cx = Ctx::system("funnel-test", w.t.clock.clone());
    // The sessions job reads the property's timezone from Postgres.
    sqlx::query(
        "INSERT INTO analytics.property (id, slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
         OVERRIDING SYSTEM VALUE
         VALUES ($1, 'shop', 'Shop', 'web', $2, 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(i16::try_from(PROPERTY_ID).unwrap())
    .bind(NAMESPACE)
    .execute(w.t.test.admin())
    .await
    .unwrap();

    // 1. The visitor browses the site (consent granted, a visitor id and a session).
    assert_eq!(
        edge.browser(&[page(1, consent("granted")), page(2, consent("granted"))])
            .await,
        StatusCode::ACCEPTED
    );
    // 2. The signup: the server SDK links the anonymous id to the new user.
    let mut signup_identify = identify(3, consent("granted"));
    signup_identify["userId"] = json!(USER);
    let mut signup_alias = alias(4, consent("granted"));
    signup_alias["userId"] = json!(USER);
    signup_alias.as_object_mut().unwrap().remove("context");
    signup_identify.as_object_mut().unwrap().remove("context");
    let batch = [
        signup_alias,
        signup_identify,
        app_track(5, "project_created"),
        app_track(6, "invite_sent"),
    ];
    assert_eq!(edge.server(&batch).await, StatusCode::OK);
    edge.flush(1).await;
    let received = w.events().await;
    assert!(
        received == 6,
        "expected the pageviews and the app events, got {received}"
    );

    // 3. The jobs.
    w.now("2026-10-27T11:00:00Z");
    let deps = IdentityDeps {
        base: w.deps_with(w.handle.clone()),
        events: w.t.app.platform.events.clone(),
        privacy: Some(Arc::new(w.t.app.platform.privacy.clone())),
        email_pepper: Some(b"fictional-test-pepper".to_vec()),
    };
    let report = run_identity(&deps, &cx).await.unwrap();
    assert_eq!(report.links_written, 1, "{report:?}");
    w.handle
        .execute(&format!(
            "SYSTEM RELOAD DICTIONARY `{}`.person_overrides_dict",
            w.db
        ))
        .await
        .unwrap();

    // The Postgres graph holds the link from the visitor's anonymous id to the user's person.
    let user_person = person_id_for_user(NAMESPACE, USER);
    let linked: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT person_id FROM analytics.identity_link WHERE namespace = $1 AND anonymous_id = $2",
    )
    .bind(NAMESPACE)
    .bind(ANON)
    .fetch_optional(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(linked, Some(user_person));

    // Every event of the visitor and of the user resolves to that one person.
    let anon_person = person_id_for_anonymous(NAMESPACE, ANON);
    let resolved = |col: &str| {
        format!(
            "dictGetOrDefault('{db}.person_overrides_dict', 'person_id', tuple({col}), {col})",
            db = w.db
        )
    };
    let people: Vec<String> = w
        .handle
        .client()
        .query_raw(&format!(
            "SELECT DISTINCT toString({r}) FROM (SELECT person_id FROM `{db}`.events LIMIT 1 BY uuid)",
            r = resolved("person_id"),
            db = w.db
        ))
        .fetch_all::<String>()
        .await
        .unwrap();
    assert_eq!(people, [user_person.to_string()]);
    // Both identities were really present before resolution.
    let raw: Vec<String> = w
        .handle
        .client()
        .query_raw(&format!(
            "SELECT DISTINCT toString(person_id) FROM (SELECT person_id FROM `{db}`.events LIMIT 1 BY uuid) ORDER BY 1",
            db = w.db
        ))
        .fetch_all::<String>()
        .await
        .unwrap();
    let mut expected = vec![anon_person.to_string(), user_person.to_string()];
    expected.sort();
    assert_eq!(raw, expected);

    // The site pageviews sit in a session whose person resolves to the same person.
    let sessions = run_sessions(&w.deps_with(w.handle.clone()), &cx)
        .await
        .unwrap();
    assert!(sessions.chunks >= 1, "{sessions:?}");
    let session_people: Vec<String> = w
        .handle
        .client()
        .query_raw(&format!(
            "SELECT DISTINCT toString({r}) FROM `{db}`.sessions FINAL WHERE is_deleted = 0",
            r = resolved("person_id"),
            db = w.db
        ))
        .fetch_all::<String>()
        .await
        .unwrap();
    assert_eq!(session_people, [user_person.to_string()]);
    let pageviews = w
        .ch_u64("SELECT toUInt64(sum(pageviews)) FROM `{db}`.sessions FINAL WHERE is_deleted = 0")
        .await;
    assert_eq!(pageviews, 2);
    w.cleanup().await;
}
