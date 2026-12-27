//! The watermark (DT3a A15, plan D15): `data_through` is held by unloaded missing
//! parts, by live pods' pending batches, by stale manifests of unclosed pods and by the last
//! error-free reconcile run, and the REST route is open to members and to tokens with `web:read`
//! or `product:read`. Needs the same services as `analytics_reconciler.rs`; time is a manual clock.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{Request, header};
use support::analytics_world::*;
use support::{
    MAYA, TOM, authenticate, body_json, http_app, load_fixture_people, send, session_cx,
};
use wrapt_analytics::AnalyticsDeps;
use wrapt_analytics_api::{CreateProperty, PropertyKind, QueryService};
use wrapt_analytics_ingest::manifest::Manifest;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_identity::CreatePat;

const SLUG: &str = "shop";

struct Fixture {
    w: World,
    /// The id of `shop`.
    pid: u16,
}

impl Fixture {
    async fn new(name: &str) -> Option<Self> {
        let w = world(name).await?;
        let service = wrapt_analytics::service(w.deps_with(w.handle.clone()));
        let cx = Ctx::system("watermark-test", w.t.clock.clone());
        for slug in [SLUG, "blog"] {
            service
                .create(
                    &cx,
                    CreateProperty {
                        slug: slug.into(),
                        name: format!("Fictional {slug}"),
                        kind: PropertyKind::Web,
                        namespace: None,
                        timezone: None,
                        cookie_domain: None,
                        hosts: vec![],
                        internal_networks: vec![],
                        write_key_label: None,
                    },
                )
                .await
                .unwrap();
        }
        let id = |slug: &'static str| {
            let admin = w.t.test.admin().clone();
            async move {
                let id: i16 =
                    sqlx::query_scalar("SELECT id FROM analytics.property WHERE slug = $1")
                        .bind(slug)
                        .fetch_one(&admin)
                        .await
                        .unwrap();
                u16::try_from(id).unwrap()
            }
        };
        let pid = id(SLUG).await;
        Some(Self { w, pid })
    }

    fn service(&self) -> wrapt_analytics::Service {
        wrapt_analytics::service(AnalyticsDeps {
            clickhouse: Some(self.w.handle.clone()),
            ..self.w.deps_with(self.w.handle.clone())
        })
    }

    async fn through(&self, slug: &str) -> Timestamp {
        let cx = Ctx::system("watermark-test", self.w.t.clock.clone());
        self.service()
            .data_through(&cx, slug)
            .await
            .unwrap()
            .data_through
    }

    /// A manifest with `pending_since` entries (property id to `received_at`).
    async fn manifest_with_pending(
        &self,
        pod: &str,
        minute: &str,
        seq: u64,
        pending: &[(u16, &str)],
    ) {
        let manifest = Manifest {
            pod: pod.to_owned(),
            seq,
            minute: at(minute).as_jiff(),
            batches: vec![],
            pending_since: pending
                .iter()
                .map(|(p, t)| (*p, at(t).as_jiff()))
                .collect::<BTreeMap<_, _>>(),
        };
        self.w
            .store
            .put_object(
                &self.w.raw,
                &wrapt_analytics_ingest::archive::manifest_key(manifest.minute, pod, seq),
                "application/octet-stream",
                manifest.to_bytes().unwrap(),
            )
            .await
            .unwrap();
    }

    async fn insert_missing(&self, batch: u128, property: u16, received: &str, loaded: bool) {
        sqlx::query(
            "INSERT INTO analytics.archive_missing
                 (batch_id, part, hour, key, property_ids, min_received_at, rows, found_at, loaded_at)
             VALUES ($1, 'events', date_trunc('hour', $3::text::timestamptz), 'k', ARRAY[$2::smallint],
                     $3::text::timestamptz, 1, $3::text::timestamptz,
                     CASE WHEN $4 THEN $3::text::timestamptz END)",
        )
        .bind(uuid(batch))
        .bind(i16::try_from(property).unwrap())
        .bind(received)
        .bind(loaded)
        .execute(self.w.t.test.admin())
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn everything_reconciled_gives_now_minus_two_minutes() {
    let Some(f) = Fixture::new("wm_reconciled").await else {
        return;
    };
    let w = &f.w;
    let parts = Parts {
        events: vec![event(1, f.pid, 5, "2026-10-27T10:00:30Z", 1)],
        ..Parts::default()
    };
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.now("2026-10-27T10:03:00Z");
    w.reconcile().await;
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:01:00Z"));
    assert_eq!(f.through("blog").await, at("2026-10-27T10:01:00Z"));
    w.cleanup().await;
}

#[tokio::test]
async fn an_unknown_property_is_not_found_and_a_never_reconciled_one_starts_at_its_creation() {
    let Some(f) = Fixture::new("wm_unknown").await else {
        return;
    };
    f.w.now("2026-10-27T10:30:00Z");
    // No reconcile run yet: nothing is established, so the watermark stays at the creation time.
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:00:00Z"));
    let cx = Ctx::system("watermark-test", f.w.t.clock.clone());
    let err = f.service().data_through(&cx, "nope").await.unwrap_err();
    assert_eq!(err, wrapt_analytics_api::AnalyticsError::NotFound);
    f.w.cleanup().await;
}

#[tokio::test]
async fn an_unloaded_missing_part_holds_only_its_properties() {
    let Some(f) = Fixture::new("wm_missing").await else {
        return;
    };
    let w = &f.w;
    w.now("2026-10-27T10:10:00Z");
    w.reconcile().await;
    f.insert_missing(1, f.pid, "2026-10-27T10:00:30Z", false)
        .await;
    f.insert_missing(2, f.pid, "2026-10-27T10:05:00Z", false)
        .await;
    w.now("2026-10-27T10:12:00Z");
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:00:30Z"));
    assert_eq!(
        f.through("blog").await,
        at("2026-10-27T10:08:00Z"),
        "bounded by the last run only"
    );
    sqlx::query("UPDATE analytics.archive_missing SET loaded_at = found_at WHERE batch_id = $1")
        .bind(uuid(1))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:05:00Z"));
    w.cleanup().await;
}

#[tokio::test]
async fn a_live_pods_pending_batches_hold_the_watermark_until_it_closes() {
    let Some(f) = Fixture::new("wm_pending").await else {
        return;
    };
    let w = &f.w;
    let p = pod(3);
    f.manifest_with_pending(&p, H10, 0, &[]).await;
    f.manifest_with_pending(
        &p,
        "2026-10-27T10:01:00Z",
        1,
        &[(f.pid, "2026-10-27T10:00:20Z")],
    )
    .await;
    w.now("2026-10-27T10:02:30Z");
    w.reconcile().await;
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:00:20Z"));
    assert_eq!(
        f.through("blog").await,
        at("2026-10-27T10:00:30Z"),
        "the other property is bounded by now and the run only"
    );

    // The pod writes a manifest with nothing pending and closes.
    f.manifest_with_pending(&p, "2026-10-27T10:02:00Z", 2, &[])
        .await;
    w.closed_marker(&p, at("2026-10-27T10:03:00Z"), 2).await;
    w.now("2026-10-27T10:04:00Z");
    w.reconcile().await;
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:02:00Z"));
    w.cleanup().await;
}

#[tokio::test]
async fn a_stale_manifest_of_an_unclosed_pod_holds_until_the_pod_is_repaired() {
    let Some(f) = Fixture::new("wm_stale").await else {
        return;
    };
    let w = &f.w;
    let p = pod(4);
    w.pod_life(&p, H10, 1, &[], false).await;
    w.now("2026-10-27T10:05:00Z");
    w.reconcile().await;
    assert_eq!(
        f.through(SLUG).await,
        at("2026-10-27T10:00:00Z"),
        "the pod went silent at its last manifest"
    );
    assert_eq!(w.pod_row(&p).await, (false, false));

    w.now("2026-10-27T10:30:00Z");
    w.reconcile().await;
    assert_eq!(
        w.pod_row(&p).await,
        (false, true),
        "repaired after 15 minutes"
    );
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:28:00Z"));
    w.cleanup().await;
}

#[tokio::test]
async fn a_stopped_worker_and_a_failed_comparison_hold_the_last_established_time() {
    let Some(f) = Fixture::new("wm_worker").await else {
        return;
    };
    let w = &f.w;
    let parts = Parts {
        events: vec![event(1, f.pid, 5, "2026-10-27T10:00:30Z", 1)],
        ..Parts::default()
    };
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.now("2026-10-27T10:03:00Z");
    w.reconcile().await;
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:01:00Z"));

    // The worker is stopped: time passes, the watermark does not move.
    w.now("2026-10-27T10:30:00Z");
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:01:00Z"));

    // A new batch appears in the archive; a run during a ClickHouse outage cannot compare it,
    // fails, and does not advance the state.
    let parts = Parts {
        events: vec![event(20, f.pid, 6, "2026-10-27T10:20:30Z", 2)],
        ..Parts::default()
    };
    let entry = w.batch(&pod(2), "2026-10-27T10:20:30Z", 2, &parts).await;
    w.pod_life(&pod(2), "2026-10-27T10:20:00Z", 3, &[(1, entry)], true)
        .await;
    assert!(w.try_reconcile(w.down()).await.is_err());
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:01:00Z"));

    // The next healthy run moves it.
    w.reconcile().await;
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:28:00Z"));
    w.cleanup().await;
}

async fn pat(f: &Fixture, scope: Option<&str>) -> String {
    let scopes = scope.map(|s| vec![s.parse().unwrap()]);
    f.w.t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(&f.w.t, TOM, Role::Member, 60),
            CreatePat {
                name: "fixture".to_owned(),
                scopes,
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

#[tokio::test]
async fn the_route_is_open_to_members_and_to_web_or_product_readers() {
    let Some(f) = Fixture::new("wm_route").await else {
        return;
    };
    support::grant_platform_roles(&f.w.t.test).await;
    load_fixture_people(&f.w.t).await;
    let app = http_app(&f.w.t);
    f.w.now("2026-10-27T10:10:00Z");
    f.w.reconcile().await;

    let uri = format!("/api/v1/analytics/watermark?property={SLUG}");
    let get = |auth: Option<(&str, String)>| {
        let mut b = Request::builder().method("GET").uri(&uri);
        if let Some((name, value)) = auth {
            b = b.header(name, value);
        }
        b.body(Body::empty()).unwrap()
    };

    // A signed-in member (not an admin).
    let mut start = wrapt_identity::StartSession::new(TOM, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(f.w.t.clock.now());
    let session =
        f.w.t
            .app
            .platform
            .identity
            .start_session(start)
            .await
            .unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    authenticate(&f.w.t, &cookie).await;
    let res = send(&app, get(Some((header::COOKIE.as_str(), cookie))), None).await;
    assert_eq!(res.status(), 200);
    let body = body_json(res).await;
    assert_eq!(body["property"], SLUG);
    assert_eq!(body["data_through"], "2026-10-27T10:08:00Z");

    for (scope, expected) in [
        (Some("web:read"), 200),
        (Some("product:read"), 200),
        (None, 200),
        (Some("tasks:read"), 403),
        (Some("ab:read"), 403),
    ] {
        let token = pat(&f, scope).await;
        let res = send(
            &app,
            get(Some((
                header::AUTHORIZATION.as_str(),
                format!("Bearer {token}"),
            ))),
            None,
        )
        .await;
        assert_eq!(res.status(), expected, "token scope {scope:?}");
    }
    let res = send(&app, get(None), None).await;
    assert_eq!(res.status(), 401, "anonymous");

    let missing = Request::builder()
        .method("GET")
        .uri("/api/v1/analytics/watermark")
        .header(
            header::AUTHORIZATION,
            format!("Bearer {}", pat(&f, None).await),
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, missing, None).await.status(), 400, "no property");
    let _ = MAYA;
    f.w.cleanup().await;
}

#[tokio::test]
async fn a_backlog_beyond_one_runs_hours_holds_the_watermark_at_the_first_unchecked_hour() {
    let Some(f) = Fixture::new("wm_backlog").await else {
        return;
    };
    let w = &f.w;
    let parts = Parts {
        events: vec![event(1, f.pid, 5, "2026-10-27T10:00:30Z", 1)],
        ..Parts::default()
    };
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.now("2026-10-27T10:03:00Z");
    w.reconcile().await;
    assert_eq!(f.through(SLUG).await, at("2026-10-27T10:01:00Z"));

    // The worker was away for four days: about 100 hours to work, 72 per run, oldest first.
    w.now("2026-10-31T14:03:00Z");
    w.reconcile().await;
    let first_unchecked = at("2026-10-30T10:00:00Z");
    assert!(
        f.through(SLUG).await <= first_unchecked,
        "review M5: data_through {} passed the first unchecked hour",
        f.through(SLUG).await
    );
    assert!(f.through(SLUG).await > at("2026-10-27T10:01:00Z"));

    // The next run covers the rest and the watermark reaches now - 2 minutes.
    w.reconcile().await;
    assert_eq!(f.through(SLUG).await, at("2026-10-31T14:01:00Z"));
    w.cleanup().await;
}
