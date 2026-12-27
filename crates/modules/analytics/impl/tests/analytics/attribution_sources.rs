//! The automatic annotation sources and the refresh job on real Postgres and ClickHouse (plan
//! DT6 C3 and C4): app versions from the event table, the refresh of pending, missing and open
//! readouts, the freezing of a readout and the single `product.impact.computed` event. The task
//! consumer and the campaign source run against the real Tasks service in
//! `crates/apps/app/tests/analytics/analytics_attribution.rs`. Needs `WRAPT_TEST_DATABASE_URL` and
//! `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without ClickHouse and fail under `CI`).

#![allow(
    dead_code,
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
    ImpactService,
};
use wrapt_authz::Visibility;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role, ScopeSet};
use wrapt_core::time::ManualClock;
use wrapt_core::{Actor, Clock as _, Ctx, Timestamp};
use wrapt_events::Events;
use wrapt_graph::{Access, Acl, Graph, GraphRegistry, LinkSource, NewEntity, NewLink, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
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
        Self::build(name, true).await
    }

    /// Without the attribution fixture's events.
    async fn bare(name: &str) -> Option<Self> {
        Self::build(name, false).await
    }

    async fn build(name: &str, fixture: bool) -> Option<Self> {
        let env = Env::new(name).await?;
        if fixture {
            env.insert_events(&attr::events()).await;
        }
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

fn ms(text: &str) -> i64 {
    text.parse::<jiff::Timestamp>().unwrap().as_millisecond()
}

/// One event of the version tests.
#[derive(Clone)]
struct Seen {
    n: u128,
    ns: &'static str,
    version: &'static str,
    when: &'static str,
    environment: &'static str,
    bot: bool,
    internal: bool,
}

fn seen(n: u128, version: &'static str, when: &'static str) -> Seen {
    Seen {
        n,
        ns: "vers",
        version,
        when,
        environment: "production",
        bot: false,
        internal: false,
    }
}

fn event_row(s: &Seen) -> wrapt_analytics_ingest::rows::EventRow {
    use wrapt_analytics_ingest::rows::enums::*;
    let ts = ms(s.when);
    wrapt_analytics_ingest::rows::EventRow {
        uuid: Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0000 + s.n),
        property_id: 40,
        namespace: s.ns.into(),
        event: "$pageview".into(),
        timestamp: ts,
        received_at: ts + 5_000,
        batch_id: Uuid::from_u128(0x99),
        source: SOURCE_APP,
        environment: s.environment.into(),
        anonymous_id: format!("anon-{}", s.n),
        user_id: String::new(),
        person_id: Uuid::nil(),
        account_id: String::new(),
        session_id: String::new(),
        visitor_hash: 0,
        id_mode: ID_MODE_COOKIE,
        consent_analytics: CONSENT_GRANTED,
        consent_ad_storage: CONSENT_DENIED,
        consent_ad_user_data: CONSENT_DENIED,
        consent_ad_personalization: CONSENT_UNKNOWN,
        host: "app.example".into(),
        path: String::new(),
        url_query: String::new(),
        referrer: String::new(),
        referrer_domain: String::new(),
        referrer_class: String::new(),
        utm_source: String::new(),
        utm_medium: String::new(),
        utm_campaign: String::new(),
        utm_term: String::new(),
        utm_content: String::new(),
        click_id_type: String::new(),
        click_id: String::new(),
        country: *b"DE",
        region: String::new(),
        city: String::new(),
        asn: 0,
        browser: "Firefox".into(),
        browser_version: "140".into(),
        os: "Linux".into(),
        device_type: "desktop".into(),
        screen_width: 1440,
        locale: "en".into(),
        app_version: s.version.into(),
        lib: "fixture".into(),
        lib_version: "1".into(),
        is_bot: u8::from(s.bot),
        bot_reason: String::new(),
        is_internal: u8::from(s.internal),
        schema_status: SCHEMA_PLANNED,
        schema_reason: String::new(),
        properties: "{}".into(),
    }
}

impl Fx {
    async fn insert_seen(&self, rows: &[Seen]) {
        let env = &self._env;
        let client = env.handle.insert_client().with_database(env.analytics());
        let mut insert = client
            .insert::<wrapt_analytics_ingest::rows::EventRow>("events")
            .await
            .unwrap();
        for row in rows {
            insert.write(&event_row(row)).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    /// `count` events of `version` spread over `day` (`YYYY-MM-DD`), numbers from `*next`.
    fn day(next: &mut u128, day: &'static str, version: &'static str, count: u128) -> Vec<Seen> {
        (0..count)
            .map(|k| {
                *next += 1;
                let when: &'static str = Box::leak(
                    format!("{day}T{:02}:{:02}:00Z", 10 + (k / 60) % 10, k % 60).into_boxed_str(),
                );
                seen(*next, version, when)
            })
            .collect()
    }

    async fn auto_annotations(&self) -> Vec<(String, Timestamp, String, Option<String>)> {
        sqlx::query_as(
            "SELECT dedupe_key, at, label, namespace FROM analytics.annotation
              WHERE origin = 'app_version' ORDER BY dedupe_key",
        )
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    async fn versions_cursor(&self) -> Option<Timestamp> {
        sqlx::query_scalar(
            "SELECT cursor FROM analytics.job_cursor WHERE job = 'analytics.annotations_app_version'",
        )
        .fetch_optional(self.test.admin())
        .await
        .unwrap()
        .flatten()
    }
}

// ---- C3a: app versions ----

#[tokio::test]
async fn a_version_crossing_five_percent_on_day_three_is_annotated_once_at_its_first_seen() {
    let Some(fx) = Fx::bare("src_versions").await else {
        return;
    };
    fx.clock.set(at("2026-11-10T08:00:00Z"));
    let mut n = 0;
    let mut rows = Vec::new();
    for (day, v2) in [
        ("2026-11-05", 2),
        ("2026-11-06", 3),
        ("2026-11-07", 10),
        ("2026-11-08", 12),
        ("2026-11-09", 12),
    ] {
        rows.extend(Fx::day(&mut n, day, "1.0.0", 100));
        rows.extend(Fx::day(&mut n, day, "2.0.0", v2));
    }
    // Today is incomplete and never evaluated, whatever it holds.
    rows.extend(Fx::day(&mut n, "2026-11-10", "1.0.0", 100));
    rows.extend(Fx::day(&mut n, "2026-11-10", "3.0.0", 2));
    fx.insert_seen(&rows).await;

    let report = fx.svc.run_app_versions(&fx.system()).await.unwrap();
    // The baseline 1.0.0 reaches 5 % on the first day it is evaluated; 2.0.0 does on day 3.
    assert_eq!(report.created, 2, "{report:?}");
    let found = fx.auto_annotations().await;
    assert_eq!(
        found.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(),
        ["app_version:vers:1.0.0", "app_version:vers:2.0.0"]
    );
    let (key, first_seen, label, namespace) = &found[1];
    assert_eq!(key, "app_version:vers:2.0.0");
    assert_eq!(*first_seen, at("2026-11-05T10:00:00Z"), "its first event");
    assert_eq!(label, "vers 2.0.0");
    assert_eq!(namespace.as_deref(), Some("vers"));
    let listed = AnnotationService::list(
        &fx.svc,
        &fx.cx(member(1)),
        wrapt_analytics_api::ListAnnotations::default(),
    )
    .await
    .unwrap();
    let a = listed
        .items
        .iter()
        .find(|a| a.reference.as_deref() == Some("2.0.0"))
        .unwrap();
    assert_eq!(a.kind, AnnotationKind::Release);
    assert_eq!(a.origin, AnnotationOrigin::AppVersion);
    assert_eq!(a.reference.as_deref(), Some("2.0.0"));
    assert_eq!(a.source, wrapt_analytics_api::AnnotationSource::Auto);
    assert_eq!(
        fx.versions_cursor().await,
        Some(at("2026-11-10T00:00:00Z")),
        "the cursor stops before today"
    );

    // A rerun, and a run a day later, add nothing.
    assert_eq!(fx.svc.run_app_versions(&fx.system()).await.unwrap().days, 0);
    fx.clock.set(at("2026-11-11T08:00:00Z"));
    let later = fx.svc.run_app_versions(&fx.system()).await.unwrap();
    assert_eq!((later.days, later.created), (1, 0));
    assert_eq!(fx.auto_annotations().await.len(), 2);
    assert_eq!(
        fx.outbox_count("product.annotation.created").await,
        2,
        "one event each"
    );
}

#[tokio::test]
async fn a_share_is_measured_over_the_complete_day_not_over_the_events_seen_so_far() {
    let Some(fx) = Fx::bare("src_partial").await else {
        return;
    };
    let mut n = 0;
    // Hourly runs during 2026-11-09: version 4.0.0 is 100 % of what has arrived so far.
    fx.clock.set(at("2026-11-09T01:00:00Z"));
    fx.insert_seen(&Fx::day(&mut n, "2026-11-09", "4.0.0", 5))
        .await;
    fx.svc.run_app_versions(&fx.system()).await.unwrap();
    fx.clock.set(at("2026-11-09T12:00:00Z"));
    fx.svc.run_app_versions(&fx.system()).await.unwrap();
    assert!(
        fx.auto_annotations().await.is_empty(),
        "today is not evaluated"
    );
    // The rest of the day arrives: 4.0.0 holds 5 of 205 events, 2.4 %.
    fx.insert_seen(&Fx::day(&mut n, "2026-11-09", "1.0.0", 200))
        .await;
    fx.clock.set(at("2026-11-10T00:30:00Z"));
    let report = fx.svc.run_app_versions(&fx.system()).await.unwrap();
    assert!(report.days >= 1);
    let keys: Vec<String> = fx
        .auto_annotations()
        .await
        .into_iter()
        .map(|a| a.0)
        .collect();
    assert_eq!(keys, ["app_version:vers:1.0.0"], "5 of 205 is below 5 %");
}

#[tokio::test]
async fn exactly_five_percent_counts_and_less_does_not() {
    let Some(fx) = Fx::bare("src_boundary").await else {
        return;
    };
    fx.clock.set(at("2026-11-10T08:00:00Z"));
    let mut n = 0;
    let mut rows = Fx::day(&mut n, "2026-11-09", "1.0.0", 90);
    rows.extend(Fx::day(&mut n, "2026-11-09", "5.0.0", 5));
    rows.extend(Fx::day(&mut n, "2026-11-09", "6.0.0", 4));
    // Events without a version are part of the day's total and never annotated.
    rows.extend(Fx::day(&mut n, "2026-11-09", "", 1));
    fx.insert_seen(&rows).await;
    fx.svc.run_app_versions(&fx.system()).await.unwrap();
    let keys: Vec<String> = fx
        .auto_annotations()
        .await
        .into_iter()
        .map(|a| a.0)
        .collect();
    assert_eq!(keys, ["app_version:vers:1.0.0", "app_version:vers:5.0.0"]);
}

#[tokio::test]
async fn bot_internal_staging_and_duplicate_events_do_not_count() {
    let Some(fx) = Fx::bare("src_quality").await else {
        return;
    };
    fx.clock.set(at("2026-11-10T08:00:00Z"));
    let mut n = 0;
    let mut rows = Fx::day(&mut n, "2026-11-09", "1.0.0", 100);
    for (i, version) in ["7.0.0", "7.0.0", "7.0.0"].into_iter().enumerate() {
        for mut s in Fx::day(&mut n, "2026-11-09", version, 20) {
            match i {
                0 => s.bot = true,
                1 => s.internal = true,
                _ => s.environment = "staging",
            }
            rows.push(s);
        }
    }
    fx.insert_seen(&rows).await;
    // 8.0.0: three events, each sent three times (same uuid): 3 of 103 events, 2.9 %.
    let originals = Fx::day(&mut n, "2026-11-09", "8.0.0", 3);
    fx.insert_seen(&originals).await;
    fx.insert_seen(&originals).await;
    fx.insert_seen(&originals).await;
    fx.svc.run_app_versions(&fx.system()).await.unwrap();
    let keys: Vec<String> = fx
        .auto_annotations()
        .await
        .into_iter()
        .map(|a| a.0)
        .collect();
    assert_eq!(keys, ["app_version:vers:1.0.0"]);
}

impl Fx {
    async fn outbox_count(&self, kind: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type = $1")
            .bind(kind)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    async fn outbox_payloads(&self, kind: &str) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT payload FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id",
        )
        .bind(kind)
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    async fn refresh(&self) -> wrapt_analytics::RefreshReport {
        self.svc.run_impact_refresh(&self.system()).await.unwrap()
    }

    async fn link_metric(&self, task: Uuid, metric: Uuid) {
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_analytics::SCHEMA, &self.system())
            .await
            .unwrap();
        self.graph
            .link(
                &mut tx,
                Access::System,
                NewLink {
                    from: task,
                    to: metric,
                    kind: "relates_to".to_owned(),
                    source: LinkSource::System,
                    anchor: None,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
}

// ---- C4: the refresh job ----

#[tokio::test]
async fn refresh_computes_pending_rows_and_creates_readouts_for_linked_and_headline_metrics() {
    let Some(fx) = Fx::new("src_refresh").await else {
        return;
    };
    fx.clock.set(at("2026-10-20T04:00:00Z"));
    let headline = fx
        .metric(Fx::spec(
            json!({"slug": "headline_buys", "tags": ["headline"]}),
        ))
        .await;
    let linked = fx.metric(Fx::spec(json!({"slug": "linked_buys"}))).await;
    let other = fx
        .metric(Fx::spec(
            json!({"slug": "signups", "name": "Signups", "event": "signup"}),
        ))
        .await;
    // Two changes without a task get the headline metric; the third links a metric through its
    // task and gets only that one.
    let plain = fx.release(attr::T0, &["alpha"]).await;
    let task = fx.task(Acl::org()).await;
    fx.link_metric(task, linked.id).await;
    let with_task = fx
        .annotate(
            AnnotationKind::Release,
            "2026-07-01T12:00:00Z",
            AnnotationScope::default(),
            Some(task),
        )
        .await;
    // A pending row for a metric that is neither linked nor headline, from an old request.
    sqlx::query(
        "INSERT INTO analytics.impact_readout (id, annotation_id, metric_key, metric_version, status, requested_at)
         VALUES ($1, $2, $3, 1, 'pending', $4)",
    )
    .bind(Uuid::now_v7())
    .bind(plain.id)
    .bind(&other.key)
    .bind(at("2026-06-01T00:00:00Z"))
    .execute(fx.test.admin())
    .await
    .unwrap();

    fx.refresh().await;
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT annotation_id, metric_key, status FROM analytics.impact_readout ORDER BY metric_key",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let of = |ann: Uuid| -> Vec<(String, String)> {
        rows.iter()
            .filter(|r| r.0 == ann)
            .map(|r| (r.1.clone(), r.2.clone()))
            .collect()
    };
    assert_eq!(
        of(plain.id),
        [
            (headline.key.clone(), "final".to_owned()),
            (other.key.clone(), "final".to_owned())
        ],
        "the headline metric is created and the pending row computed"
    );
    assert_eq!(of(with_task.id), [(linked.key.clone(), "final".to_owned())]);
    assert!(
        fx.outbox_count("product.impact.computed").await == 3,
        "one event per stored readout"
    );
    // A second pass changes nothing and emits nothing more.
    fx.refresh().await;
    assert_eq!(fx.outbox_count("product.impact.computed").await, 3);
}

#[tokio::test]
async fn a_readout_freezes_after_its_final_date_and_the_event_goes_out_once_with_the_d2_payload() {
    let Some(fx) = Fx::new("src_freeze").await else {
        return;
    };
    let count = fx
        .metric(Fx::spec(
            json!({"slug": "headline_buys", "tags": ["headline"]}),
        ))
        .await;
    let alpha = fx.release(attr::T0, &["alpha"]).await;
    let events = || fx.outbox_payloads("product.impact.computed");

    // Mid-window: provisional, stored, one event, not final.
    fx.clock.set(at("2026-09-01T12:00:00Z"));
    fx.refresh().await;
    let first = events().await;
    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0],
        json!({
            "annotation_id": alpha.id.to_string(), "metric_key": count.key, "metric_version": 1,
            "status": "provisional", "final": false, "restricted": false,
        })
    );
    // The same day again, and a later day before the freeze: recomputed or served, no event.
    fx.refresh().await;
    fx.clock.set(at("2026-09-10T12:00:00Z"));
    fx.refresh().await;
    assert_eq!(events().await.len(), 1);
    // Past the final date the row becomes final: the second and last event.
    fx.clock.set(at("2026-09-20T12:00:00Z"));
    fx.refresh().await;
    let all = events().await;
    assert_eq!(all.len(), 2);
    assert_eq!(all[1]["status"], "final");
    assert_eq!(all[1]["final"], true);
    for payload in &all {
        let keys: Vec<&str> = payload
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        for forbidden in ["estimate", "ci_low", "ci_high", "label", "pre", "post"] {
            assert!(!keys.contains(&forbidden), "{payload}");
        }
    }
    // Frozen: a later pass leaves the row and the events alone.
    sqlx::query(
        "UPDATE analytics.impact_readout SET result = jsonb_set(result, '{readout,estimate}', '999')",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.clock.set(at("2026-10-05T12:00:00Z"));
    fx.refresh().await;
    assert_eq!(events().await.len(), 2);
    let frozen = fx.one(alpha.id, &count.key).await;
    assert!(close(frozen.estimate, 999.0), "{frozen:?}");
}

#[tokio::test]
async fn the_event_of_a_restricted_change_is_a_placeholder() {
    let Some(fx) = Fx::new("src_restricted").await else {
        return;
    };
    fx.clock.set(at("2026-09-20T12:00:00Z"));
    let count = fx
        .metric(Fx::spec(
            json!({"slug": "headline_buys", "tags": ["headline"]}),
        ))
        .await;
    let secret_task = fx
        .task(Acl {
            visibility: Visibility::Restricted,
            principals: vec![user(1).as_uuid()],
            data_class: None,
        })
        .await;
    fx.link_metric(secret_task, count.id).await;
    let secret = fx
        .annotate(
            AnnotationKind::Release,
            attr::T0,
            AnnotationScope::default(),
            Some(secret_task),
        )
        .await;
    fx.refresh().await;
    let events = fx.outbox_payloads("product.impact.computed").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0],
        json!({
            "annotation_id": secret.id.to_string(), "metric_key": null, "metric_version": null,
            "status": "final", "final": true, "restricted": true,
        })
    );
    assert!(!events[0].to_string().contains(&count.key));
}

#[tokio::test]
async fn with_the_gate_off_the_refresh_does_nothing() {
    let Some(fx) = Fx::new("src_gate").await else {
        return;
    };
    fx.clock.set(at("2026-09-20T12:00:00Z"));
    fx.metric(Fx::spec(
        json!({"slug": "headline_buys", "tags": ["headline"]}),
    ))
    .await;
    let alpha = fx.release(attr::T0, &[]).await;
    fx.gate_off().await;
    let report = fx.refresh().await;
    assert_eq!((report.readouts, report.failed), (0, 0));
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics.impact_readout")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
    assert_eq!(fx.outbox_count("product.impact.computed").await, 0);
    let _ = alpha;
}
