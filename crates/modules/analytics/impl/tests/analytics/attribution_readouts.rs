//! The readout service and `impact:query` on real Postgres and ClickHouse (plan DT6 C1, C2,
//! D4a, D5 to D7): stored readouts against the attribution fixture's known step change, the
//! certified-metric rule, caching and freezing, the pinned version, scope, authorization of the
//! caller (cold and cached), the default metrics, ranking, restricted changes, the gate and the
//! 20-readout budget. Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (the
//! tests skip without ClickHouse and fail under `CI`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

use crate::attr;
use crate::fixture;

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics::{
    AnalyticsDeps, Service, account_module_events, module_events, module_graph, service,
};
use wrapt_analytics_api::{
    AnalyticsError, AnnotationKind, AnnotationOrigin, AnnotationScope, AnnotationService,
    AutoAnnotation, CatalogService, CreateMetric, ImpactQuery, ImpactReadout, ImpactResponse,
    ImpactService, ImpactStatus, NewMetricVersion, RESTRICTED_LABEL,
};
use wrapt_authz::Visibility;
use wrapt_core::id::UserId;
use wrapt_core::principal::{
    DataClass, DataClassSet, Principal, PrincipalKind, ProjectSet, Role, ScopeSet,
};
use wrapt_core::time::ManualClock;
use wrapt_core::{Actor, Clock as _, Ctx, Timestamp};
use wrapt_events::Events;
use wrapt_graph::{Access, Acl, Graph, GraphRegistry, LinkSource, NewEntity, NewLink, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::{TestDb, manual_clock};

use fixture::Env;

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}
fn member(n: u128) -> Principal {
    Principal::new(user(n), Role::Member, PrincipalKind::Session)
}
fn guest(n: u128) -> Principal {
    Principal::new(user(n), Role::Guest, PrincipalKind::Session)
}
fn revenue_member(n: u128) -> Principal {
    member(n).with_data_classes(DataClassSet::from_iter([DataClass::Revenue]))
}
fn token(n: u128, scopes: &[&str]) -> Principal {
    let scopes: ScopeSet = serde_json::from_value(json!(scopes)).unwrap();
    Principal::new(user(n), Role::Member, PrincipalKind::Pat).with_scopes(scopes)
}

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    svc: Service,
    graph: Graph,
    settings: Settings,
    keys: std::sync::atomic::AtomicU32,
    _env: Env,
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        let env = Env::new(name).await?;
        env.insert_events(&attr::events()).await;
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let mut config = IdentityConfig::new("https://wrapt.example".parse().unwrap());
        config.workspace_domains = vec!["wrapt.example".to_owned()];
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            config,
            &RuntimeEnv {
                env_name: "development".into(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        let emails: Vec<String> = (1..=9).map(|n| format!("user{n}@wrapt.example")).collect();
        let handles: Vec<String> = (1..=9).map(|n| format!("@user{n}")).collect();
        let seeds: Vec<_> = (1..=9)
            .map(|n| SeedUser {
                id: user(n),
                email: &emails[usize::try_from(n - 1).unwrap()],
                handle: &handles[usize::try_from(n - 1).unwrap()],
                display_name: "Fictional person",
                role: if n == 3 { Role::Guest } else { Role::Member },
            })
            .collect();
        identity.seed_users(&seeds).await.unwrap();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(module_events())
            .module(account_module_events())
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(module_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("analytics.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_analytics::settings()
                    .into_iter()
                    .map(|s| ("analytics".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let svc = service(AnalyticsDeps {
            db: test.db().clone(),
            settings: settings.clone(),
            clock: clock.clone(),
            graph: graph.clone(),
            events,
            identity,
            clickhouse: Some(env.handle.clone()),
            archive: None,
            jobs: wrapt_jobs::LateJobs::new(),
        });
        for (id, slug) in [attr::ALPHA, attr::BETA] {
            sqlx::query(
                "INSERT INTO analytics.property
                     (id, slug, name, kind, namespace, timezone, version, created_at, updated_at,
                      project_id)
                 OVERRIDING SYSTEM VALUE
                 VALUES ($1, $2, 'Fictional property', 'web', $3, 'UTC', 1,
                         '2026-05-01T00:00:00Z', '2026-05-01T00:00:00Z', '01930000-0000-7000-8000-00000000de01')",
            )
            .bind(i16::try_from(id).unwrap())
            .bind(slug)
            .bind(attr::NS)
            .execute(test.admin())
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO analytics.reconcile_state (id, last_success_started_at)
             VALUES (true, $1::text::timestamptz)",
        )
        .bind("2026-10-20T13:00:00Z")
        .execute(test.admin())
        .await
        .unwrap();
        Some(Self {
            test,
            clock,
            svc,
            graph,
            settings,
            keys: std::sync::atomic::AtomicU32::new(0),
            _env: env,
        })
    }

    fn cx(&self, principal: Principal) -> Ctx {
        Ctx::builder(
            Actor::User {
                user_id: principal.user_id,
            },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    fn system(&self) -> Ctx {
        Ctx::system("analytics.tests", self.clock.clone())
    }

    /// A product `count` metric of the fixture's namespace; `extra` overrides fields.
    fn spec(extra: Value) -> Value {
        let mut base = json!({
            "slug": "purchases", "name": "Purchases", "source": "product", "namespace": attr::NS,
            "type": "count", "unit": "visitor", "grain": "day", "event": "purchase",
        });
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    async fn draft(&self, who: Principal, spec: Value) -> wrapt_analytics_api::MetricView {
        CatalogService::create(
            &self.svc,
            &self.cx(who),
            CreateMetric {
                spec: Some(serde_json::from_value(spec).unwrap()),
                yaml: None,
            },
        )
        .await
        .unwrap()
    }

    /// A certified metric (certified without the two-person flow, which the catalog tests cover).
    async fn metric(&self, spec: Value) -> wrapt_analytics_api::MetricView {
        let made = self.draft(member(1), spec).await;
        self.certify_directly(&made.key, 1).await;
        made
    }

    async fn certify_directly(&self, key: &str, version: i32) {
        sqlx::query(
            "UPDATE analytics.metric SET certified_version = $2, status = 'certified' WHERE key = $1",
        )
        .bind(key)
        .bind(version)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    async fn annotate(
        &self,
        kind: AnnotationKind,
        when: &str,
        scope: AnnotationScope,
        source: Option<Uuid>,
    ) -> wrapt_analytics_api::Annotation {
        let n = self.keys.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        AnnotationService::insert_if_absent(
            &self.svc,
            &self.system(),
            AutoAnnotation {
                dedupe_key: format!("task:fixture-{n}"),
                kind,
                origin: AnnotationOrigin::Task,
                namespace: Some(attr::NS.to_owned()),
                at: at(when),
                ends_at: None,
                scope,
                reference: Some(format!("T-{n}")),
                label: format!("Change {n}"),
                source_entity_id: source,
            },
        )
        .await
        .unwrap()
        .unwrap()
    }

    async fn release(&self, when: &str, properties: &[&str]) -> wrapt_analytics_api::Annotation {
        self.annotate(
            AnnotationKind::Release,
            when,
            AnnotationScope {
                properties: properties.iter().map(|s| (*s).to_owned()).collect(),
                ..AnnotationScope::default()
            },
            None,
        )
        .await
    }

    async fn for_annotation(
        &self,
        who: Principal,
        annotation: Uuid,
        keys: Option<&[&str]>,
    ) -> Result<ImpactResponse, AnalyticsError> {
        ImpactService::query(
            &self.svc,
            &self.cx(who),
            ImpactQuery::ByAnnotation {
                annotation_id: annotation,
                metric_keys: keys.map(|k| k.iter().map(|s| (*s).to_owned()).collect()),
            },
        )
        .await
    }

    async fn what_moved(
        &self,
        who: Principal,
        key: &str,
        from: &str,
        to: &str,
    ) -> Result<ImpactResponse, AnalyticsError> {
        ImpactService::query(
            &self.svc,
            &self.cx(who),
            ImpactQuery::WhatMoved {
                metric_key: key.to_owned(),
                namespace: None,
                from: at(from),
                to: at(to),
            },
        )
        .await
    }

    async fn one(&self, annotation: Uuid, key: &str) -> ImpactReadout {
        let mut answer = self
            .for_annotation(member(1), annotation, Some(&[key]))
            .await
            .unwrap();
        assert_eq!(answer.items.len(), 1, "{answer:?}");
        answer.items.remove(0)
    }

    async fn rows(&self, key: &str) -> Vec<(i64, String)> {
        sqlx::query_as(
            "SELECT metric_version, status FROM analytics.impact_readout
             WHERE metric_key = $1 ORDER BY annotation_id, metric_version",
        )
        .bind(key)
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    /// A graph entity a task would be, with the given ACL.
    async fn task(&self, acl: Acl) -> Uuid {
        let id = Uuid::now_v7();
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_analytics::SCHEMA, &self.system())
            .await
            .unwrap();
        self.graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: wrapt_analytics_api::METRIC,
                    title: "Fictional task".to_owned(),
                    chip_state: None,
                    acl,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    }

    async fn gate_off(&self) {
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
             VALUES ('analytics.attribution_readouts', $1, 1, $2, $3)",
        )
        .bind(json!({"all": false}))
        .bind(json!({"type": "user", "user_id": user(1)}))
        .bind(self.clock.now())
        .execute(self.test.admin())
        .await
        .unwrap();
        self.settings.load().await.unwrap();
    }
}

fn close(a: Option<f64>, b: f64) -> bool {
    a.is_some_and(|a| (a - b).abs() < 1e-9)
}

// ---- C1: the stored readout ----

#[tokio::test]
async fn a_readout_finds_the_known_step_change_and_is_stored() {
    let Some(fx) = Fx::new("att_step").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    let ratio = fx
        .metric(Fx::spec(json!({
            "slug": "purchase_rate", "name": "Purchase rate", "type": "ratio", "event": null,
            "numerator": {"type": "count", "event": "purchase"},
            "denominator": {"type": "count", "event": "signup"},
        })))
        .await;
    let alpha = fx.release(attr::T0, &["alpha"]).await;

    // A level metric: the mean daily purchases of alpha, 3.25 before and 5.25 after.
    let r = fx.one(alpha.id, &count.key).await;
    assert_eq!(r.method, "pre/post (observational)");
    assert_eq!(r.metric_version, 1);
    assert_eq!(
        r.status,
        ImpactStatus::Final,
        "the post window closed in September"
    );
    assert!(close(r.estimate, 2.0), "{r:?}");
    assert_eq!((r.n_pre, r.n_post), (Some(28), Some(28)));
    let (pre, post) = (r.pre.clone().unwrap(), r.post.clone().unwrap());
    assert!((pre.value - 3.25).abs() < 1e-9 && (post.value - 5.25).abs() < 1e-9);
    assert_eq!(pre.from, at("2026-07-15T00:00:00Z"));
    assert_eq!(pre.to, at("2026-08-12T00:00:00Z"));
    assert_eq!(post.from, at("2026-08-13T00:00:00Z"));
    assert_eq!(post.to, at("2026-09-10T00:00:00Z"));
    assert!(r.ci_low.unwrap() > 0.0 && r.ci_low.unwrap() < 2.0 && r.ci_high.unwrap() > 2.0);
    assert!(!r.no_clear_change);
    assert_eq!(
        r.final_at,
        Some(at("2026-09-17T00:00:00Z")),
        "7 days after the post window"
    );
    assert_eq!(r.computed_at, Some(fx.clock.now()));
    assert!(r.data_through.unwrap() < fx.clock.now());
    assert!(r.confounders.is_empty());
    assert_eq!(
        r.checked_dimensions,
        ["channel", "country", "account.plan"],
        "alpha's traffic did not move"
    );
    assert!(
        r.flags.is_empty() || r.flags == ["worth_ab_test"],
        "{:?}",
        r.flags
    );

    // A pooled metric: Σnumerator / Σdenominator, 91/280 before and 147/280 after.
    let p = fx.one(alpha.id, &ratio.key).await;
    assert!(close(p.estimate, 0.2), "{p:?}");
    assert!((p.pre.unwrap().value - 0.325).abs() < 1e-9);
    assert!((p.post.unwrap().value - 0.525).abs() < 1e-9);

    // The row is in the table, with the hash and the result.
    let (status, hash, computed, final_at): (String, String, Timestamp, Timestamp) =
        sqlx::query_as(
            "SELECT status, inputs_hash, computed_at, final_at FROM analytics.impact_readout
             WHERE annotation_id = $1 AND metric_key = $2",
        )
        .bind(alpha.id)
        .bind(&count.key)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "final");
    assert_eq!(hash.len(), 64);
    assert_eq!(
        (computed, final_at),
        (fx.clock.now(), at("2026-09-17T00:00:00Z"))
    );
}

#[tokio::test]
async fn a_draft_metric_has_no_readout() {
    let Some(fx) = Fx::new("att_draft").await else {
        return;
    };
    let draft = fx.draft(member(1), Fx::spec(json!({}))).await;
    let alpha = fx.release(attr::T0, &[]).await;
    let err = fx
        .for_annotation(member(1), alpha.id, Some(&[&draft.key]))
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::MetricNotCertified);
    assert_eq!(err.reason(), "metric_not_certified");
    assert_eq!(err.http_status(), 409);
    let err = fx
        .what_moved(
            member(1),
            &draft.key,
            "2026-08-01T00:00:00Z",
            "2026-09-01T00:00:00Z",
        )
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::MetricNotCertified);
    assert!(fx.rows(&draft.key).await.is_empty());
}

#[tokio::test]
async fn unchanged_inputs_are_served_from_the_table_until_the_day_or_the_inputs_change() {
    let Some(fx) = Fx::new("att_cache").await else {
        return;
    };
    let near = |e: Option<f64>| e.is_some_and(|e| (e - 2.0).abs() < 0.3);
    let count = fx.metric(Fx::spec(json!({}))).await;
    let alpha = fx.release(attr::T0, &["alpha"]).await;
    // Before the freeze time (2026-09-17), so the readout is provisional and may be recomputed.
    fx.clock.set(at("2026-09-05T12:00:00Z"));
    let first = fx.one(alpha.id, &count.key).await;
    assert!(near(first.estimate));
    assert_eq!(first.status, ImpactStatus::Provisional);

    // Proof that the second answer comes from the table: the stored number is changed.
    let tamper = |value: &'static str| {
        let (pool, key, id) = (fx.test.admin().clone(), count.key.clone(), alpha.id);
        async move {
            sqlx::query(
                "UPDATE analytics.impact_readout
                    SET result = jsonb_set(result, '{readout,estimate}', $3::jsonb)
                  WHERE metric_key = $1 AND annotation_id = $2",
            )
            .bind(key)
            .bind(id)
            .bind(value)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    tamper("999").await;
    assert!(
        close(fx.one(alpha.id, &count.key).await.estimate, 999.0),
        "served from the table"
    );

    // Another change in the windows changes the hash: recomputed.
    let other = fx.release("2026-08-20T09:00:00Z", &[]).await;
    let again = fx.one(alpha.id, &count.key).await;
    assert!(
        near(again.estimate),
        "recomputed after the confounder appeared: {again:?}"
    );
    assert_eq!(again.confounders.len(), 1);
    assert_eq!(again.confounders[0].annotation_id, other.id);
    assert_eq!(again.status, ImpactStatus::Confounded);

    // The same inputs on the next day: recomputed too.
    tamper("999").await;
    assert!(close(fx.one(alpha.id, &count.key).await.estimate, 999.0));
    fx.clock.advance(jiff::SignedDuration::from_hours(24));
    assert!(
        near(fx.one(alpha.id, &count.key).await.estimate),
        "a new day recomputes"
    );
}

#[tokio::test]
async fn provisional_readouts_recompute_and_final_ones_are_frozen() {
    let Some(fx) = Fx::new("att_frozen").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    let alpha = fx.release(attr::T0, &["alpha"]).await;
    // Mid-window: 19 post days exist, the readout is provisional.
    fx.clock.set(at("2026-09-01T12:00:00Z"));
    let early = fx.one(alpha.id, &count.key).await;
    assert_eq!(early.status, ImpactStatus::Provisional);
    assert_eq!(early.n_post, Some(19));
    assert_eq!(early.final_at, Some(at("2026-09-17T00:00:00Z")));
    // A day later it still recomputes (a new day), and is still provisional.
    fx.clock.set(at("2026-09-10T12:00:00Z"));
    let mid = fx.one(alpha.id, &count.key).await;
    assert_eq!(
        (mid.n_post, mid.status),
        (Some(28), ImpactStatus::Provisional)
    );
    // Past the freeze time the next call computes once more and the row is final.
    fx.clock.set(at("2026-09-20T12:00:00Z"));
    let done = fx.one(alpha.id, &count.key).await;
    assert_eq!(done.status, ImpactStatus::Final);
    assert_eq!(done.n_post, Some(28));
    // Frozen: never recomputed, whatever the day and the inputs.
    sqlx::query(
        "UPDATE analytics.impact_readout SET result = jsonb_set(result, '{readout,estimate}', '999')
          WHERE metric_key = $1",
    )
    .bind(&count.key)
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.release("2026-08-20T09:00:00Z", &[]).await;
    fx.clock.set(at("2026-10-05T12:00:00Z"));
    let frozen = fx.one(alpha.id, &count.key).await;
    assert!(
        close(frozen.estimate, 999.0),
        "a frozen row is not recomputed"
    );
    assert_eq!(frozen.status, ImpactStatus::Final);
}

#[tokio::test]
async fn a_stalled_watermark_does_not_freeze_a_partial_readout() {
    let Some(fx) = Fx::new("att_stalled").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    let alpha = fx.release(attr::T0, &["alpha"]).await;
    let frozen_flag = || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT frozen FROM analytics.impact_readout WHERE metric_key = $1",
        )
        .bind(&count.key)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
    };
    // Ingestion stalled on 5 September; the clock is past `final_at` (17 September).
    sqlx::query(
        "UPDATE analytics.reconcile_state SET last_success_started_at = $1::text::timestamptz",
    )
    .bind("2026-09-05T00:00:00Z")
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.clock.set(at("2026-09-20T12:00:00Z"));
    let partial = fx.one(alpha.id, &count.key).await;
    assert_ne!(partial.status, ImpactStatus::Final, "{partial:?}");
    assert!(
        partial.n_post.is_none_or(|n| n < 28),
        "the post window is incomplete: {partial:?}"
    );
    assert!(
        !frozen_flag().await,
        "computed after final_at but before the data closed"
    );
    // The watermark catches up; the next day's refresh walk revisits the row and finishes it.
    sqlx::query(
        "UPDATE analytics.reconcile_state SET last_success_started_at = $1::text::timestamptz",
    )
    .bind("2026-10-20T13:00:00Z")
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.clock.set(at("2026-09-21T12:00:00Z"));
    let report = fx.svc.run_impact_refresh(&fx.system()).await.unwrap();
    assert!(report.readouts >= 1, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    let done = fx.one(alpha.id, &count.key).await;
    assert_eq!(done.status, ImpactStatus::Final, "{done:?}");
    assert_eq!(done.n_post, Some(28));
    assert!(frozen_flag().await);
}

#[tokio::test]
async fn concurrent_computations_emit_the_first_stored_event_once() {
    let Some(fx) = Fx::new("att_concurrent").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    let alpha = fx.release(attr::T0, &["alpha"]).await;
    fx.clock.set(at("2026-09-01T12:00:00Z"));
    let (a, b, c) = tokio::join!(
        fx.one(alpha.id, &count.key),
        fx.one(alpha.id, &count.key),
        fx.one(alpha.id, &count.key)
    );
    assert_eq!(a.status, ImpactStatus::Provisional);
    assert_eq!((a.estimate, a.n_post), (b.estimate, b.n_post));
    assert_eq!((a.estimate, a.n_post), (c.estimate, c.n_post));
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type = 'product.impact.computed'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        events, 1,
        "one first-stored event for three racing computations"
    );
}

#[tokio::test]
async fn the_metric_version_is_pinned_at_the_first_computation() {
    let Some(fx) = Fx::new("att_pinned").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    let first = fx.release(attr::T0, &["alpha"]).await;
    assert_eq!(fx.one(first.id, &count.key).await.metric_version, 1);
    // A second version, certified.
    let cx = fx.cx(member(1));
    let current = CatalogService::get(&fx.svc, &cx, &count.key).await.unwrap();
    CatalogService::new_version(
        &fx.svc,
        &cx,
        &count.key,
        NewMetricVersion {
            spec: Some(
                serde_json::from_value(Fx::spec(
                    json!({"filters": [{"field": "country", "op": "eq", "value": "DE"}]}),
                ))
                .unwrap(),
            ),
            yaml: None,
        },
        current.version,
    )
    .await
    .unwrap();
    fx.certify_directly(&count.key, 2).await;
    fx.clock.advance(jiff::SignedDuration::from_hours(24));
    let again = fx.one(first.id, &count.key).await;
    assert_eq!(
        again.metric_version, 1,
        "the first readout stays on version 1"
    );
    assert_eq!(fx.rows(&count.key).await, [(1, "final".to_owned())]);
    // An annotation without a row starts on the certified version.
    let second = fx.release("2026-08-14T12:00:00Z", &["alpha"]).await;
    assert_eq!(fx.one(second.id, &count.key).await.metric_version, 2);
}

#[tokio::test]
async fn scope_narrows_the_series_and_the_mix_query() {
    let Some(fx) = Fx::new("att_scope").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    let a = fx.release(attr::T0, &["alpha"]).await;
    let b = fx.release(attr::T0, &["beta"]).await;
    let all = fx.release(attr::T0, &[]).await;

    let ra = fx.one(a.id, &count.key).await;
    assert!(close(ra.estimate, 2.0), "alpha alone: 3.25 to 5.25, {ra:?}");
    assert!(close(ra.pre.as_ref().map(|w| w.value), 3.25));
    assert!(
        !ra.flags
            .iter()
            .any(|f| f.starts_with("traffic_mix_changed")),
        "the mix query carries the filter: alpha's countries did not move, {:?}",
        ra.flags
    );
    assert!(
        ra.confounders.iter().all(|c| c.annotation_id != b.id),
        "disjoint scopes do not confound"
    );

    let rb = fx.one(b.id, &count.key).await;
    assert!(close(rb.estimate, 0.0), "beta did not change, {rb:?}");
    assert!(rb.no_clear_change);
    assert!(close(rb.pre.as_ref().map(|w| w.value), 3.25));
    assert!(
        rb.flags.contains(&"traffic_mix_changed:country".to_owned()),
        "beta's visitors moved from FR to US, {:?}",
        rb.flags
    );

    // Without a scope both properties are read: the sums, and both properties' countries.
    let rall = fx.one(all.id, &count.key).await;
    assert!(close(rall.estimate, 2.0));
    assert!(close(rall.pre.as_ref().map(|w| w.value), 6.5));
    assert!(
        rall.flags
            .contains(&"traffic_mix_changed:country".to_owned())
    );
    assert_eq!(
        rall.status,
        ImpactStatus::Confounded,
        "the two scoped releases overlap an unscoped one"
    );
}

// ---- C1: authorization of the caller ----

#[tokio::test]
async fn the_caller_needs_the_metrics_scope_cold_and_cached() {
    let Some(fx) = Fx::new("att_authz").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({"tags": ["headline"]}))).await;
    let ann = fx.release(attr::T0, &["alpha"]).await;
    let web_only = token(2, &["web:read"]);
    let product = token(3, &["product:read"]);

    let check = |cached: &'static str| {
        let (fx, key, id, web_only, product) = (
            &fx,
            count.key.clone(),
            ann.id,
            web_only.clone(),
            product.clone(),
        );
        async move {
            let err = fx
                .for_annotation(web_only.clone(), id, Some(&[&key]))
                .await
                .unwrap_err();
            assert_eq!(err, AnalyticsError::Forbidden, "{cached}: by key");
            let err = fx
                .what_moved(
                    web_only.clone(),
                    &key,
                    "2026-08-01T00:00:00Z",
                    "2026-09-01T00:00:00Z",
                )
                .await
                .unwrap_err();
            assert_eq!(err, AnalyticsError::Forbidden, "{cached}: what moved");
            let listed = fx.for_annotation(web_only, id, None).await.unwrap();
            assert!(
                listed.items.is_empty(),
                "{cached}: omitted from the default list"
            );
            let listed = fx.for_annotation(product, id, None).await.unwrap();
            assert_eq!(
                listed.items.len(),
                1,
                "{cached}: a product:read token reads it"
            );
        }
    };
    check("cold").await;
    assert_eq!(
        fx.rows(&count.key).await.len(),
        1,
        "the product reader's call stored it"
    );
    check("cached").await;
    // Guests read nothing at all.
    assert_eq!(
        fx.for_annotation(guest(3), ann.id, None).await.unwrap_err(),
        AnalyticsError::Forbidden
    );
}

#[tokio::test]
async fn revenue_metrics_need_dc_revenue_before_any_query_cold_and_cached() {
    let Some(fx) = Fx::new("att_revenue").await else {
        return;
    };
    let mrr = fx
        .draft(
            revenue_member(1),
            json!({
                "slug": "new_mrr", "name": "New MRR", "source": "revenue", "namespace": attr::NS,
                "type": "sum", "unit": "account", "tags": ["headline"],
                "fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                         "filters": [{"field": "kind", "op": "eq", "value": "new"}]},
            }),
        )
        .await;
    fx.certify_directly(&mrr.key, 1).await;
    let ann = fx.release(attr::T0, &[]).await;

    // Cold: refused before any query (a query would answer revenue_unavailable).
    for who in [member(2), token(2, &["revenue:read"])] {
        assert_eq!(
            fx.for_annotation(who.clone(), ann.id, Some(&[&mrr.key]))
                .await
                .unwrap_err(),
            AnalyticsError::Forbidden
        );
        assert_eq!(
            fx.what_moved(
                who,
                &mrr.key,
                "2026-08-01T00:00:00Z",
                "2026-09-01T00:00:00Z"
            )
            .await
            .unwrap_err(),
            AnalyticsError::Forbidden
        );
    }
    assert_eq!(
        fx.for_annotation(revenue_member(2), ann.id, Some(&[&mrr.key]))
            .await
            .unwrap_err(),
        AnalyticsError::RevenueUnavailable,
        "with the class the query is attempted (revenue facts arrive with DT4b)"
    );

    // Cached: a stored readout for the metric.
    let stored = ImpactReadout {
        annotation_id: ann.id,
        metric_key: mrr.key.clone(),
        metric_version: 1,
        method: "pre/post (observational)".to_owned(),
        status: ImpactStatus::Final,
        estimate: Some(1.0),
        ci_low: Some(0.5),
        ci_high: Some(1.5),
        trend_estimate: None,
        trend_disagrees: false,
        no_clear_change: false,
        n_pre: Some(28),
        n_post: Some(28),
        pre: None,
        post: None,
        confounders: vec![],
        flags: vec![],
        checked_dimensions: vec![],
        data_through: Some(at("2026-10-20T12:58:00Z")),
        computed_at: Some(at("2026-10-20T13:00:00Z")),
        final_at: Some(at("2026-09-17T00:00:00Z")),
    };
    sqlx::query(
        "INSERT INTO analytics.impact_readout
             (id, annotation_id, metric_key, metric_version, inputs_hash, result, status,
              computed_at, final_at)
         VALUES ($1, $2, $3, 1, repeat('0', 64), $4, 'final', $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(ann.id)
    .bind(&mrr.key)
    .bind(json!({"readout": stored, "confounder_sources": {}}))
    .bind(at("2026-10-20T13:00:00Z"))
    .bind(at("2026-09-17T00:00:00Z"))
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        fx.for_annotation(member(2), ann.id, Some(&[&mrr.key]))
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden,
        "cached numbers never leave the store for a caller without the class"
    );
    assert_eq!(
        fx.what_moved(
            member(2),
            &mrr.key,
            "2026-08-01T00:00:00Z",
            "2026-09-01T00:00:00Z"
        )
        .await
        .unwrap_err(),
        AnalyticsError::Forbidden
    );
    // Automatically selected: the revenue metric is left out for the member without the class.
    let listed = fx.for_annotation(member(2), ann.id, None).await.unwrap();
    assert!(listed.items.iter().all(|r| r.metric_key != mrr.key));
    let served = fx
        .for_annotation(revenue_member(2), ann.id, Some(&[&mrr.key]))
        .await
        .unwrap();
    assert!(
        close(served.items[0].estimate, 1.0),
        "the class holder reads the stored readout"
    );
}

#[tokio::test]
async fn default_metrics_are_the_tasks_links_else_headline_plus_event_readers() {
    let Some(fx) = Fx::new("att_defaults").await else {
        return;
    };
    let headline = fx
        .metric(Fx::spec(
            json!({"slug": "headline_buys", "tags": ["headline"]}),
        ))
        .await;
    let linked = fx.metric(Fx::spec(json!({"slug": "linked_buys"}))).await;
    let reader = fx
        .metric(Fx::spec(json!({
            "slug": "signups", "name": "Signups", "event": "signup",
        })))
        .await;
    let _unrelated = fx
        .metric(Fx::spec(
            json!({"slug": "other_buys", "event": "$pageview"}),
        ))
        .await;
    let _draft = fx
        .draft(
            member(1),
            Fx::spec(json!({"slug": "draft_buys", "tags": ["headline"]})),
        )
        .await;

    // No task: the headline metrics, plus the certified metrics that read an event of the scope.
    let scoped = fx
        .annotate(
            AnnotationKind::Release,
            attr::T0,
            AnnotationScope {
                events: vec!["signup".to_owned()],
                ..AnnotationScope::default()
            },
            None,
        )
        .await;
    let keys = |r: &ImpactResponse| -> Vec<String> {
        r.items.iter().map(|i| i.metric_key.clone()).collect()
    };
    let answer = fx.for_annotation(member(1), scoped.id, None).await.unwrap();
    assert_eq!(keys(&answer), [headline.key.clone(), reader.key.clone()]);

    // A task that links a metric: that metric replaces the headline ones.
    let task = fx.task(Acl::org()).await;
    let mut tx = wrapt_db::Tx::begin(fx.test.db(), wrapt_analytics::SCHEMA, &fx.system())
        .await
        .unwrap();
    fx.graph
        .link(
            &mut tx,
            Access::System,
            NewLink {
                from: task,
                to: linked.id,
                kind: "relates_to".to_owned(),
                source: LinkSource::System,
                anchor: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let with_task = fx
        .annotate(
            AnnotationKind::Release,
            attr::T0,
            AnnotationScope::default(),
            Some(task),
        )
        .await;
    let answer = fx
        .for_annotation(member(1), with_task.id, None)
        .await
        .unwrap();
    assert_eq!(keys(&answer), std::slice::from_ref(&linked.key));
}

// ---- C2: impact:query ----

#[tokio::test]
async fn what_moved_ranks_clear_effects_first_and_hides_restricted_changes() {
    let Some(fx) = Fx::new("att_rank").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    let clear = fx.release(attr::T0, &["alpha"]).await;
    let flat = fx.release(attr::T0, &["beta"]).await;
    // Too close to the end of the data: no post window yet.
    let thin = fx.release("2026-10-18T10:00:00Z", &[]).await;
    let secret_task = fx
        .task(Acl {
            visibility: Visibility::Restricted,
            principals: vec![user(1).as_uuid()],
            data_class: None,
        })
        .await;
    let secret = fx
        .annotate(
            AnnotationKind::Release,
            "2026-08-12T15:00:00Z",
            AnnotationScope::default(),
            Some(secret_task),
        )
        .await;

    let who_cannot = fx
        .what_moved(
            member(2),
            &count.key,
            "2026-08-01T00:00:00Z",
            "2026-10-19T00:00:00Z",
        )
        .await
        .unwrap();
    let order: Vec<Uuid> = who_cannot.items.iter().map(|r| r.annotation_id).collect();
    assert_eq!(
        order,
        [clear.id, flat.id, thin.id],
        "clear effect, no clear change, insufficient"
    );
    assert_eq!(who_cannot.items[2].status, ImpactStatus::InsufficientData);
    assert!(who_cannot.items[2].estimate.is_none());
    assert!(who_cannot.items[1].no_clear_change);
    assert_eq!(who_cannot.restricted.len(), 1);
    assert_eq!(who_cannot.restricted[0].annotation_id, secret.id);
    assert_eq!(who_cannot.restricted[0].label, RESTRICTED_LABEL);
    assert!(
        who_cannot
            .items
            .iter()
            .all(|r| r.annotation_id != secret.id),
        "no readout for a restricted change"
    );
    // The restricted change still confounds the clear effect, as a placeholder for this caller.
    let confounder = who_cannot.items[0]
        .confounders
        .iter()
        .find(|c| c.annotation_id == secret.id)
        .expect("the restricted release overlaps the windows");
    assert!(confounder.restricted);
    assert_eq!(confounder.label, RESTRICTED_LABEL);
    assert_eq!(confounder.reference, None);

    // The one who sees the task reads everything, in full.
    let who_can = fx
        .what_moved(
            member(1),
            &count.key,
            "2026-08-01T00:00:00Z",
            "2026-10-19T00:00:00Z",
        )
        .await
        .unwrap();
    assert!(who_can.restricted.is_empty());
    assert_eq!(who_can.items.len(), 4);
    let full = who_can
        .items
        .iter()
        .find(|r| r.annotation_id == clear.id)
        .unwrap();
    let confounder = full
        .confounders
        .iter()
        .find(|c| c.annotation_id == secret.id)
        .unwrap();
    assert!(!confounder.restricted);
    assert_ne!(confounder.label, RESTRICTED_LABEL);
    // Asking for the restricted change's readouts directly gives the placeholder only.
    let direct = fx
        .for_annotation(member(2), secret.id, Some(&[&count.key]))
        .await
        .unwrap();
    assert!(direct.items.is_empty());
    assert_eq!(direct.restricted.len(), 1);
}

#[tokio::test]
async fn readouts_are_off_when_the_gate_is_off() {
    let Some(fx) = Fx::new("att_gate").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    let ann = fx.release(attr::T0, &[]).await;
    fx.gate_off().await;
    let err = fx
        .for_annotation(member(1), ann.id, Some(&[&count.key]))
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::ReadoutsDisabled);
    assert_eq!(
        (err.reason(), err.http_status()),
        ("readouts_disabled", 409)
    );
    let err = fx
        .what_moved(
            member(1),
            &count.key,
            "2026-08-01T00:00:00Z",
            "2026-09-01T00:00:00Z",
        )
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::ReadoutsDisabled);
    assert!(fx.rows(&count.key).await.is_empty());
}

#[tokio::test]
async fn twenty_readouts_are_computed_per_call_and_the_rest_wait_as_pending_rows() {
    let Some(fx) = Fx::new("att_budget").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    // 25 releases every other day from 2026-07-01; the oldest are over 63 days old.
    let first = at("2026-07-01T10:00:00Z");
    let mut ids = Vec::new();
    for i in 0..25 {
        let when = Timestamp::from_jiff(
            first
                .as_jiff()
                .checked_add(jiff::SignedDuration::from_hours(48 * i))
                .unwrap(),
        )
        .to_string();
        ids.push(fx.release(&when, &[]).await.id);
    }
    let call = || {
        fx.what_moved(
            member(1),
            &count.key,
            "2026-06-30T00:00:00Z",
            "2026-08-30T00:00:00Z",
        )
    };
    let statuses = |r: &ImpactResponse| {
        let pending = r
            .items
            .iter()
            .filter(|i| i.status == ImpactStatus::Pending)
            .count();
        (r.items.len() - pending, pending)
    };

    let one = call().await.unwrap();
    assert_eq!(statuses(&one), (20, 5), "20 computed, 5 pending");
    let rows = fx.rows(&count.key).await;
    assert_eq!(rows.len(), 25);
    assert_eq!(rows.iter().filter(|(_, s)| s == "pending").count(), 5);
    let requested: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM analytics.impact_readout
          WHERE metric_key = $1 AND status = 'pending' AND requested_at IS NOT NULL
            AND result IS NULL AND computed_at IS NULL",
    )
    .bind(&count.key)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        requested, 5,
        "pending rows carry requested_at and no result"
    );

    // The next call computes the next batch; the first 20 come from the table.
    let two = call().await.unwrap();
    assert_eq!(statuses(&two), (25, 0));
    assert_eq!(
        fx.rows(&count.key)
            .await
            .iter()
            .filter(|(_, s)| s == "pending")
            .count(),
        0
    );
    // A third call changes nothing.
    assert_eq!(statuses(&call().await.unwrap()), (25, 0));
}

#[tokio::test]
async fn an_annotation_of_another_namespace_has_no_readout_for_the_metric() {
    let Some(fx) = Fx::new("att_ns").await else {
        return;
    };
    let count = fx.metric(Fx::spec(json!({}))).await;
    let foreign = AnnotationService::insert_if_absent(
        &fx.svc,
        &fx.system(),
        AutoAnnotation {
            dedupe_key: "task:foreign".to_owned(),
            kind: AnnotationKind::Release,
            origin: AnnotationOrigin::Task,
            namespace: Some("elsewhere".to_owned()),
            at: at(attr::T0),
            ends_at: None,
            scope: AnnotationScope::default(),
            reference: None,
            label: "Elsewhere".to_owned(),
            source_entity_id: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    let answer = fx
        .for_annotation(member(1), foreign.id, Some(&[&count.key]))
        .await
        .unwrap();
    assert!(answer.items.is_empty());
    assert!(fx.rows(&count.key).await.is_empty());
    // A null-namespace annotation matches every namespace.
    let everywhere = AnnotationService::insert_if_absent(
        &fx.svc,
        &fx.system(),
        AutoAnnotation {
            dedupe_key: "task:everywhere".to_owned(),
            namespace: None,
            label: "Everywhere".to_owned(),
            kind: AnnotationKind::Release,
            origin: AnnotationOrigin::Task,
            at: at(attr::T0),
            ends_at: None,
            scope: AnnotationScope::default(),
            reference: None,
            source_entity_id: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    let answer = fx
        .for_annotation(member(1), everywhere.id, Some(&[&count.key]))
        .await
        .unwrap();
    assert_eq!(answer.items.len(), 1);
}

// ---- ADR-0112: readouts stay inside the annotation's project ----

impl Fx {
    /// Halcyon, the second project; the fixture's properties (so the namespace) belong to it.
    async fn halcyon(&self) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO projects.project (id, slug, name) VALUES ($1, 'halcyon', 'Halcyon')",
        )
        .bind(id)
        .execute(self.test.admin())
        .await
        .unwrap();
        sqlx::query("UPDATE analytics.property SET project_id = $1")
            .bind(id)
            .execute(self.test.admin())
            .await
            .unwrap();
        id
    }

    /// A change with no namespace (every namespace matches it) in `project`.
    async fn everywhere(&self, key: &str, when: &str, project: Uuid) -> Uuid {
        let made = AnnotationService::insert_if_absent(
            &self.svc,
            &self.system(),
            AutoAnnotation {
                dedupe_key: key.to_owned(),
                kind: AnnotationKind::Release,
                origin: AnnotationOrigin::Task,
                namespace: None,
                at: at(when),
                ends_at: None,
                scope: AnnotationScope::default(),
                reference: Some(key.to_owned()),
                label: key.to_owned(),
                source_entity_id: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
        self.in_project(made.id, project).await;
        made.id
    }

    async fn in_project(&self, annotation: Uuid, project: Uuid) {
        sqlx::query("UPDATE analytics.annotation SET project_id = $2 WHERE id = $1")
            .bind(annotation)
            .bind(project)
            .execute(self.test.admin())
            .await
            .unwrap();
    }
}

fn in_projects(n: u128, projects: &[Uuid]) -> Principal {
    member(n).with_projects(ProjectSet::List(projects.to_vec()))
}

#[tokio::test]
async fn a_metric_of_another_projects_namespace_is_not_paired_with_my_annotation() {
    let Some(fx) = Fx::new("att_pj_metric").await else {
        return;
    };
    let halcyon = fx.halcyon().await;
    // Halcyon's certified metric (the namespace belongs to Halcyon) and a Default annotation.
    let count = fx.metric(Fx::spec(json!({"tags": ["headline"]}))).await;
    let mine = fx
        .everywhere("task:mine", attr::T0, DEFAULT_PROJECT_ID)
        .await;
    let default_only = in_projects(1, &[DEFAULT_PROJECT_ID]);

    // Named metric: the caller does not reach the metric's project.
    let named = fx
        .for_annotation(default_only.clone(), mine, Some(&[&count.key]))
        .await;
    assert!(
        matches!(named, Err(AnalyticsError::NotFound)),
        "a foreign project's metric is not confirmed: {named:?}"
    );
    let moved = fx
        .what_moved(
            default_only.clone(),
            &count.key,
            "2026-08-01T00:00:00Z",
            "2026-10-01T00:00:00Z",
        )
        .await;
    assert!(
        matches!(moved, Err(AnalyticsError::NotFound)),
        "what-moved on a foreign metric: {moved:?}"
    );
    // Even for a caller who reaches both projects (and for the refresh job) the annotation's own
    // project decides: Halcyon's metric has no readout for a Default annotation, cold or cached.
    for caller in [
        member(1).with_projects(ProjectSet::All),
        in_projects(1, &[DEFAULT_PROJECT_ID, halcyon]),
    ] {
        let answer = fx
            .for_annotation(caller, mine, Some(&[&count.key]))
            .await
            .unwrap();
        assert!(answer.items.is_empty(), "{answer:?}");
    }
    let by_default = ImpactService::query(
        &fx.svc,
        &fx.system(),
        ImpactQuery::ByAnnotation {
            annotation_id: mine,
            metric_keys: None,
        },
    )
    .await
    .unwrap();
    assert!(
        by_default.items.is_empty(),
        "default metrics: {by_default:?}"
    );
    assert!(fx.rows(&count.key).await.is_empty(), "nothing was computed");

    // A stored row of that pair (from before the rule) is not served either.
    sqlx::query(
        "INSERT INTO analytics.impact_readout
            (id, annotation_id, metric_key, metric_version, status, requested_at)
         VALUES ($3, $1, $2, 1, 'pending', now())",
    )
    .bind(mine)
    .bind(&count.key)
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let answer = fx
        .for_annotation(
            member(1).with_projects(ProjectSet::All),
            mine,
            Some(&[&count.key]),
        )
        .await
        .unwrap();
    assert!(answer.items.is_empty(), "cached: {answer:?}");

    // Halcyon's own annotation still reads it.
    let own = fx.release(attr::T0, &["alpha"]).await;
    fx.in_project(own.id, halcyon).await;
    let answer = fx
        .for_annotation(in_projects(1, &[halcyon]), own.id, Some(&[&count.key]))
        .await
        .unwrap();
    assert_eq!(answer.items.len(), 1, "{answer:?}");
}

#[tokio::test]
async fn confounders_come_from_the_annotations_project_only() {
    let Some(fx) = Fx::new("att_pj_confounders").await else {
        return;
    };
    let halcyon = fx.halcyon().await;
    let count = fx.metric(Fx::spec(json!({}))).await;
    let own = fx.release(attr::T0, &["alpha"]).await;
    fx.in_project(own.id, halcyon).await;
    // Another project's change with no namespace overlaps the windows, and so does an experiment
    // annotation with the same reference.
    let foreign = fx
        .everywhere("task:foreign", "2026-08-20T09:00:00Z", DEFAULT_PROJECT_ID)
        .await;
    // The same project's change is one.
    let sibling = fx
        .everywhere("task:sibling", "2026-08-21T09:00:00Z", halcyon)
        .await;
    let readout = fx
        .for_annotation(in_projects(1, &[halcyon]), own.id, Some(&[&count.key]))
        .await
        .unwrap()
        .items
        .remove(0);
    assert_eq!(
        readout
            .confounders
            .iter()
            .map(|c| c.annotation_id)
            .collect::<Vec<_>>(),
        [sibling],
        "another project's annotation is not a confounder: {:?}",
        readout.confounders
    );
    assert!(
        readout
            .confounders
            .iter()
            .all(|c| c.annotation_id != foreign)
    );
}

// ---- ADR-0112: event discovery covers the caller's properties only ----

#[tokio::test]
async fn event_discovery_without_a_property_covers_only_the_callers_projects() {
    let Some(fx) = Fx::new("att_pj_discovery").await else {
        return;
    };
    let halcyon = fx.halcyon().await;
    // Alpha is Default's, beta is Halcyon's (the namespace is shared by the fixture).
    sqlx::query("UPDATE analytics.property SET project_id = $1 WHERE slug = 'alpha'")
        .bind(DEFAULT_PROJECT_ID)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.clock.set(at("2026-08-20T12:00:00Z"));
    let default_only = fx.cx(in_projects(1, &[DEFAULT_PROJECT_ID]));
    let everyone = fx.cx(member(1).with_projects(ProjectSet::All));
    let nobody = fx.cx(in_projects(1, &[]));
    let total =
        |rows: &[wrapt_analytics_api::CatalogEvent]| rows.iter().map(|r| r.volume_7d).sum::<u64>();

    let all = fx.svc.catalog_events(&everyone, None, None).await.unwrap();
    let alpha_only = fx
        .svc
        .catalog_events(&everyone, None, Some("alpha"))
        .await
        .unwrap();
    assert!(
        total(&alpha_only) > 0 && total(&alpha_only) < total(&all),
        "the fixture has both"
    );
    let mine = fx
        .svc
        .catalog_events(&default_only, None, None)
        .await
        .unwrap();
    assert_eq!(
        total(&mine),
        total(&alpha_only),
        "only alpha's events: {mine:?}"
    );
    // Naming only the shared namespace does not widen it.
    let by_namespace = fx
        .svc
        .catalog_events(&default_only, Some(attr::NS), None)
        .await
        .unwrap();
    assert_eq!(total(&by_namespace), total(&alpha_only));
    assert_eq!(
        total(&fx.svc.catalog_events(&nobody, None, None).await.unwrap()),
        0
    );

    let seen_all = fx.svc.seen_events(&everyone, None, None).await.unwrap();
    let seen_alpha = fx
        .svc
        .seen_events(&everyone, None, Some("alpha"))
        .await
        .unwrap();
    let seen_mine = fx.svc.seen_events(&default_only, None, None).await.unwrap();
    let sum = |rows: &[wrapt_analytics_api::SeenEvent]| rows.iter().map(|r| r.count).sum::<u64>();
    assert!(sum(&seen_alpha) < sum(&seen_all));
    assert_eq!(sum(&seen_mine), sum(&seen_alpha), "{seen_mine:?}");
    assert!(
        fx.svc
            .seen_events(&nobody, None, None)
            .await
            .unwrap()
            .is_empty()
    );
    let _ = halcyon;
}
