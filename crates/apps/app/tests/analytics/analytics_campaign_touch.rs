//! The Analytics side of campaign measurement (plan CM3a G1): the C3 `attribution` kind with the
//! `influenced` model, a campaign filter and a catalog metric as the conversion, and the
//! `CampaignTouchReader` membership read, on a real ClickHouse and Postgres.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (each test skips without
//! them and fails under `CI`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use serde_json::json;
use support::analytics_world::{World, event as base_event, ms, uuid, world_in_memory};
use support::{MAYA, load_fixture_people, session_cx};
use wrapt_analytics_api::{
    AdHocQuery, AdHocResult, AnalyticsError, AttributionDimension, AttributionModel,
    AttributionQuery, CampaignTouchReader, CatalogService, CreateMetric, EventRef, EventSelector,
    GoalConversion, Grain, MetricQueryRequest, MetricRef, MetricSpec, PersonDirectory,
    QueryService, TimeRange, TouchedPerson,
};
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::{Actor, Ctx};

const NS: &str = "acme.example";

const A: u128 = 0x21;
const B: u128 = 0x22;
const C: u128 = 0x23;
const D: u128 = 0x24;
const E: u128 = 0x25;
const G: u128 = 0x26;
const H: u128 = 0x27;
const I: u128 = 0x28;
const J: u128 = 0x29;

struct Fx {
    w: World,
    web: u16,
    dim: String,
    next: u128,
    metrics: u32,
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        let w = world_in_memory(name).await?;
        let web: i16 = sqlx::query_scalar(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             VALUES ('acme-web', 'Fictional site', 'web', $1, 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
        )
        .bind(NS)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        support::grant_platform_roles(&w.t.test).await;
        load_fixture_people(&w.t).await;
        w.t.app
            .platform
            .graph
            .sync_registry(
                w.t.test.db(),
                &Ctx::system("analytics.campaign_touch.tests", w.t.clock.clone()),
            )
            .await
            .unwrap();
        let dim = w.handle.databases().get("dim").unwrap().to_owned();
        Some(Self {
            w,
            web: u16::try_from(web).unwrap(),
            dim,
            next: 0x5000,
            metrics: 0,
        })
    }

    fn svc(&self) -> wrapt_analytics::Service {
        wrapt_analytics::service(self.w.deps_with(self.w.handle.clone()))
    }

    fn reader(&self) -> Arc<dyn CampaignTouchReader> {
        wrapt_analytics::campaign_touch_reader(self.w.deps_with(self.w.handle.clone()))
    }

    fn directory(&self) -> Arc<dyn PersonDirectory> {
        wrapt_analytics::person_directory(self.w.deps_with(self.w.handle.clone()))
    }

    fn cx(&self, pii: bool) -> Ctx {
        let user = wrapt_core::id::UserId::new();
        let classes: DataClassSet = if pii {
            [DataClass::AnalyticsPii].into_iter().collect()
        } else {
            DataClassSet::new()
        };
        Ctx::builder(
            Actor::User { user_id: user },
            Principal::new(user, Role::Member, PrincipalKind::Session).with_data_classes(classes),
            self.w.t.clock.clone(),
        )
        .build()
        .unwrap()
    }

    async fn exec(&self, sql: &str) {
        self.w
            .handle
            .execute(&sql.replace("{a}", &self.w.db).replace("{d}", &self.dim))
            .await
            .unwrap();
    }

    async fn session(
        &self,
        key: &str,
        person: u128,
        start: &str,
        channel: &str,
        campaign: &str,
        consent: &str,
    ) {
        self.exec(&format!(
            "INSERT INTO {{a}}.sessions (property_id, namespace, session_key, key_date, person_id, \
             anonymous_id, id_mode, start, `end`, pageviews, entry_path, utm_source, utm_medium, \
             utm_campaign, channel, goals, consent_analytics, version, is_deleted) \
             SELECT {web}, '{NS}', '{key}', toDate(fromUnixTimestamp64Milli({s}, 'UTC')), '{p}', \
             'anon', 'cookie', fromUnixTimestamp64Milli({s}, 'UTC'), fromUnixTimestamp64Milli({e}, 'UTC'), \
             2, '/landing', 'src', 'med', '{campaign}', '{channel}', ['signup'], '{consent}', 1, 0",
            web = self.web,
            p = uuid(person),
            s = ms(start),
            e = ms(start) + 60_000,
        ))
        .await;
    }

    async fn convert(&mut self, person: u128, when: &str, plan: &str, consent: i8) {
        self.next += 1;
        let mut e = base_event(self.next, self.web, person, when, 1);
        e.event = "signup_completed".into();
        e.path = "/thanks".into();
        e.properties = format!(r#"{{"plan":"{plan}"}}"#);
        e.consent_analytics = consent;
        self.w.ch_events(&[e]).await;
    }

    /// The fixture of the plan: lookback 90 days, conversions on 2026-10-08.
    async fn world(&mut self) {
        // A: spring, then summer; converts.
        self.session(
            "a1",
            A,
            "2026-10-03T10:00:00Z",
            "Paid Search",
            "spring",
            "granted",
        )
        .await;
        self.session(
            "a2",
            A,
            "2026-10-05T10:00:00Z",
            "Referral",
            "summer",
            "granted",
        )
        .await;
        self.convert(A, "2026-10-08T10:00:00Z", "team", 1).await;
        // B: winter, spring (middle), autumn; converts twice (a repeated event).
        self.session(
            "b1",
            B,
            "2026-10-03T10:00:00Z",
            "Organic Search",
            "winter",
            "granted",
        )
        .await;
        self.session(
            "b2",
            B,
            "2026-10-04T10:00:00Z",
            "Paid Search",
            "spring",
            "granted",
        )
        .await;
        self.session(
            "b3",
            B,
            "2026-10-05T10:00:00Z",
            "Referral",
            "autumn",
            "granted",
        )
        .await;
        self.convert(B, "2026-10-08T10:00:00Z", "team", 1).await;
        self.convert(B, "2026-10-09T10:00:00Z", "team", 1).await;
        // C: spring 200 days before the conversion window (outside), summer a week before.
        self.session(
            "c1",
            C,
            "2026-03-01T10:00:00Z",
            "Paid Search",
            "spring",
            "granted",
        )
        .await;
        self.session(
            "c2",
            C,
            "2026-10-01T10:00:00Z",
            "Referral",
            "summer",
            "granted",
        )
        .await;
        self.convert(C, "2026-10-08T10:00:00Z", "team", 1).await;
        // D: unconsented session and conversion: never counted.
        self.session(
            "d1",
            D,
            "2026-10-04T10:00:00Z",
            "Paid Search",
            "spring",
            "denied",
        )
        .await;
        self.convert(D, "2026-10-08T10:00:00Z", "team", 2).await;
        // E: a spring session, no conversion.
        self.session(
            "e1",
            E,
            "2026-10-04T10:00:00Z",
            "Paid Search",
            "spring",
            "granted",
        )
        .await;
        // G: only a direct spring session (all direct: the latest one is the last non-direct).
        self.session(
            "g1",
            G,
            "2026-10-06T10:00:00Z",
            "Direct",
            "spring",
            "granted",
        )
        .await;
        self.convert(G, "2026-10-08T10:00:00Z", "team", 1).await;
        // H: converts without any session.
        self.convert(H, "2026-10-08T10:00:00Z", "team", 1).await;
        // I: the spring session starts after the conversion.
        self.session(
            "i1",
            I,
            "2026-10-07T10:00:00Z",
            "Paid Search",
            "spring",
            "granted",
        )
        .await;
        self.convert(I, "2026-10-06T10:00:00Z", "team", 1).await;
        // J: a spring touch, but the conversion is another plan (the metric's filter).
        self.session(
            "j1",
            J,
            "2026-10-04T10:00:00Z",
            "Paid Search",
            "spring",
            "granted",
        )
        .await;
        self.convert(J, "2026-10-08T10:00:00Z", "free", 1).await;
    }

    async fn metric(&mut self, kind: &str, unit: &str, extra: serde_json::Value) -> MetricRef {
        self.metrics += 1;
        let mut spec = json!({
            "slug": format!("m_{}", self.metrics),
            "name": "Fictional metric", "source": "web", "namespace": NS,
            "type": kind, "unit": unit,
        });
        for (k, v) in extra.as_object().unwrap() {
            spec[k] = v.clone();
        }
        let spec: MetricSpec = serde_json::from_value(spec).unwrap();
        let view = CatalogService::create(
            &self.svc(),
            &session_cx(&self.w.t, MAYA, Role::Admin, 60),
            CreateMetric {
                spec: Some(spec),
                yaml: None,
            },
        )
        .await
        .unwrap();
        MetricRef {
            key: view.key,
            version: 1,
        }
    }

    /// `unique` signups of the `team` plan, per person.
    async fn signups(&mut self) -> MetricRef {
        self.metric(
            "unique",
            "user",
            json!({"event": "signup_completed",
                   "filters": [{"field": "properties.plan", "op": "eq", "value": "team"}]}),
        )
        .await
    }

    fn query(
        metric: &MetricRef,
        model: AttributionModel,
        dimension: AttributionDimension,
        campaign: Option<&str>,
    ) -> AttributionQuery {
        AttributionQuery {
            properties: Vec::new(),
            conversion: None,
            metric: Some(metric.clone()),
            filters: Vec::new(),
            campaign: campaign.map(str::to_owned),
            model,
            dimension,
            range: range(),
            lookback_days: None,
            explain: false,
            namespace: Some(NS.into()),
        }
    }

    async fn full(&self, q: AttributionQuery) -> (Vec<wrapt_analytics_api::AttributionRow>, u64) {
        match QueryService::query(&self.svc(), &self.cx(false), AdHocQuery::Attribution(q))
            .await
            .unwrap()
        {
            AdHocResult::Attribution { rows, total, .. } => (rows, total),
            _ => panic!("attribution"),
        }
    }

    async fn rows(&self, q: AttributionQuery) -> (Vec<(String, u64)>, u64) {
        let (rows, total) = self.full(q).await;
        (
            rows.into_iter().map(|r| (r.value, r.conversions)).collect(),
            total,
        )
    }

    fn goal(metric: &MetricRef) -> GoalConversion {
        GoalConversion {
            metric_key: metric.key.clone(),
            metric_version: metric.version,
            filters: Vec::new(),
        }
    }

    async fn touched(&self, goal: &MetricRef, lookback: u32) -> Vec<TouchedPerson> {
        self.reader()
            .persons_touched(
                &self.cx(true),
                Self::goal(goal),
                "spring",
                range(),
                lookback,
            )
            .await
            .unwrap()
    }
}

fn range() -> TimeRange {
    TimeRange::Between {
        from: "2026-10-02T00:00:00Z".parse().unwrap(),
        to: "2026-10-10T00:00:00Z".parse().unwrap(),
    }
}

fn pairs(list: &[(&str, u64)]) -> Vec<(String, u64)> {
    list.iter().map(|(v, n)| ((*v).to_owned(), *n)).collect()
}

#[tokio::test]
async fn influenced_credits_every_campaign_of_the_window_and_shares_are_against_persons() {
    let Some(mut fx) = Fx::new("ct_influenced").await else {
        return;
    };
    fx.world().await;
    let m = fx.signups().await;
    let q = |model| Fx::query(&m, model, AttributionDimension::Campaign, None);

    // Converting persons: A, B (once, two events), C, G, H, I; D is unconsented, J is `free`.
    let (rows, total) = fx.rows(q(AttributionModel::Influenced)).await;
    assert_eq!(total, 6);
    assert_eq!(
        rows,
        pairs(&[
            ("spring", 3),
            ("(none)", 2),
            ("summer", 2),
            ("autumn", 1),
            ("winter", 1)
        ])
    );
    // Shares are against converting persons, so they add up to more than one.
    let (full, _) = fx.full(q(AttributionModel::Influenced)).await;
    let sum: f64 = full.iter().map(|r| r.share).sum();
    assert!(sum > 1.0, "{sum}");
    assert!((full[0].share - 0.5).abs() < 1e-9);

    // `first` credits one touch per person: A and G (B's first is winter, C's spring is out).
    let (rows, total) = fx.rows(q(AttributionModel::First)).await;
    assert_eq!(total, 6);
    assert_eq!(rows[0], ("(none)".to_owned(), 2));
    assert!(rows.contains(&("spring".to_owned(), 2)), "{rows:?}");
    assert!(rows.contains(&("summer".to_owned(), 1)), "{rows:?}");
    assert!(rows.contains(&("winter".to_owned(), 1)), "{rows:?}");
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_campaign_filter_keeps_the_models_apart_and_the_total_is_converting_persons() {
    let Some(mut fx) = Fx::new("ct_filter").await else {
        return;
    };
    fx.world().await;
    let m = fx.signups().await;
    let ask = |model, campaign: &str| {
        Fx::query(&m, model, AttributionDimension::Campaign, Some(campaign))
    };
    // Influenced: A, B (the middle touch), G. Outside the window (C), after the conversion (I)
    // and unconsented (D) are out.
    let (rows, total) = fx.rows(ask(AttributionModel::Influenced, "spring")).await;
    assert_eq!(rows, pairs(&[("spring", 3)]));
    assert_eq!(total, 6);
    // Sourced (the first touch): A and G, not B.
    let (rows, _) = fx.rows(ask(AttributionModel::First, "spring")).await;
    assert_eq!(rows, pairs(&[("spring", 2)]));
    // Last non-direct: G only (all direct: the latest session); A's is summer, B's autumn.
    let (rows, _) = fx
        .rows(ask(AttributionModel::LastNonDirect, "spring"))
        .await;
    assert_eq!(rows, pairs(&[("spring", 1)]));
    // The slug matches in any case.
    let (rows, _) = fx.rows(ask(AttributionModel::Influenced, "SPRING")).await;
    assert_eq!(rows, pairs(&[("spring", 3)]));
    // A campaign nobody touched.
    let (rows, _) = fx.rows(ask(AttributionModel::Influenced, "nothing")).await;
    assert!(rows.is_empty());
    // Another dimension for the same set: the channels of the campaign's sessions.
    let by_channel = Fx::query(
        &m,
        AttributionModel::Influenced,
        AttributionDimension::Channel,
        Some("spring"),
    );
    let (rows, _) = fx.rows(by_channel).await;
    assert_eq!(rows, pairs(&[("Paid Search", 2), ("Direct", 1)]));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn outside_the_lookback_the_earlier_touch_does_not_count() {
    let Some(mut fx) = Fx::new("ct_lookback").await else {
        return;
    };
    // Spring 190 days before the conversion, summer ten days before; lookback 90: sourced is
    // summer.
    fx.session(
        "a1",
        A,
        "2026-03-01T10:00:00Z",
        "Paid Search",
        "spring",
        "granted",
    )
    .await;
    fx.session(
        "a2",
        A,
        "2026-09-28T10:00:00Z",
        "Referral",
        "summer",
        "granted",
    )
    .await;
    fx.convert(A, "2026-10-08T10:00:00Z", "team", 1).await;
    let m = fx.signups().await;
    let mut q = Fx::query(
        &m,
        AttributionModel::First,
        AttributionDimension::Campaign,
        None,
    );
    q.lookback_days = Some(90);
    assert_eq!(fx.rows(q.clone()).await.0, pairs(&[("summer", 1)]));
    q.campaign = Some("spring".into());
    assert!(fx.rows(q.clone()).await.0.is_empty());
    // The widest window (180 days) still stops short of March 1 (190 days).
    q.lookback_days = Some(180);
    assert!(fx.rows(q).await.0.is_empty());
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_unique_metric_counts_a_person_once_as_the_catalog_does() {
    let Some(mut fx) = Fx::new("ct_catalog").await else {
        return;
    };
    fx.world().await;
    let m = fx.signups().await;
    // The catalog's value over the range: unique persons with a team signup.
    let series = QueryService::query_metric(
        &fx.svc(),
        &fx.cx(false),
        &m.key,
        MetricQueryRequest {
            version: Some(1),
            range: range(),
            grain: Some(Grain::Month),
            segments: Vec::new(),
            filters: Vec::new(),
            compare: None,
            timezone: None,
            explain: false,
        },
    )
    .await
    .unwrap();
    let catalog: f64 = series.series[0].points.iter().filter_map(|p| p.value).sum();
    // Persons who converted and are consented: A, B (two events, once), C, G, H, I.
    let (_, total) = fx
        .rows(Fx::query(
            &m,
            AttributionModel::First,
            AttributionDimension::Channel,
            None,
        ))
        .await;
    assert!((catalog - 6.0).abs() < 1e-9, "catalog {catalog}");
    assert_eq!(total, 6);
    // The conversion by event name (no metric) without the plan filter also counts J.
    let by_event = AttributionQuery {
        conversion: Some(EventRef {
            event: EventSelector::Name("signup_completed".into()),
            filters: Vec::new(),
        }),
        metric: None,
        ..Fx::query(
            &m,
            AttributionModel::First,
            AttributionDimension::Channel,
            None,
        )
    };
    assert_eq!(fx.rows(by_event).await.1, 7);
    // Extra filters narrow the metric's conversion.
    let mut narrowed = Fx::query(
        &m,
        AttributionModel::First,
        AttributionDimension::Channel,
        None,
    );
    narrowed.filters = vec![
        serde_json::from_value(json!({"field": "path", "op": "eq", "value": "/nowhere"})).unwrap(),
    ];
    assert_eq!(fx.rows(narrowed).await.1, 0);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn every_other_metric_shape_is_refused_as_unsupported() {
    let Some(mut fx) = Fx::new("ct_shapes").await else {
        return;
    };
    fx.world().await;
    let event = json!({"event": "signup_completed"});
    let shapes = [
        fx.metric("count", "user", event.clone()).await,
        fx.metric("unique", "account", event.clone()).await,
        fx.metric("unique", "visitor", event.clone()).await,
        fx.metric(
            "sum",
            "user",
            json!({"event": "signup_completed", "property": "properties.amount"}),
        )
        .await,
        fx.metric(
            "ratio",
            "user",
            json!({"numerator": {"type": "count", "event": "signup_completed"},
                   "denominator": {"type": "count", "event": "$pageview"}}),
        )
        .await,
    ];
    for shape in shapes {
        let q = Fx::query(
            &shape,
            AttributionModel::Influenced,
            AttributionDimension::Campaign,
            None,
        );
        let err = QueryService::query(&fx.svc(), &fx.cx(false), AdHocQuery::Attribution(q))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AnalyticsError::UnsupportedMetricShape(_)),
            "{shape:?}: {err:?}"
        );
        assert_eq!(err.reason(), "unsupported_metric_shape");
        assert_eq!(err.http_status(), 422);
        // The membership read refuses the same shapes.
        let refused = fx
            .reader()
            .persons_touched(&fx.cx(true), Fx::goal(&shape), "spring", range(), 90)
            .await
            .unwrap_err();
        assert!(matches!(refused, AnalyticsError::UnsupportedMetricShape(_)));
    }
    // Both or neither of conversion and metric.
    let m = fx.signups().await;
    let mut both = Fx::query(
        &m,
        AttributionModel::First,
        AttributionDimension::Channel,
        None,
    );
    both.conversion = Some(EventRef {
        event: EventSelector::Name("signup_completed".into()),
        filters: Vec::new(),
    });
    let mut neither = both.clone();
    neither.metric = None;
    neither.conversion = None;
    for q in [both, neither] {
        assert!(matches!(
            QueryService::query(&fx.svc(), &fx.cx(false), AdHocQuery::Attribution(q))
                .await
                .unwrap_err(),
            AnalyticsError::Invalid(_)
        ));
    }
    fx.w.cleanup().await;
}

#[tokio::test]
async fn the_person_list_reconciles_with_the_aggregate_for_every_model() {
    let Some(mut fx) = Fx::new("ct_reconcile").await else {
        return;
    };
    fx.world().await;
    let m = fx.signups().await;
    let list = fx.touched(&m, 90).await;
    let ids: Vec<_> = list.iter().map(|p| p.person_id).collect();
    // Exactly A, B and G; C (outside the window), D (unconsented), E (no conversion), H (no
    // session), I (touch after the conversion) and J (another plan) are absent.
    let mut want = vec![uuid(A), uuid(B), uuid(G)];
    want.sort();
    assert_eq!(ids, want);
    let by = |n: u128| list.iter().find(|p| p.person_id == uuid(n)).unwrap();
    assert!(by(A).sourced && !by(A).last_non_direct && by(A).influenced);
    assert!(!by(B).sourced && !by(B).last_non_direct && by(B).influenced);
    assert!(by(G).sourced && by(G).last_non_direct && by(G).influenced);
    assert_eq!(by(A).touch_count, 1);
    assert_eq!(by(A).first_touch_at, by(A).last_touch_at);
    assert_eq!(by(A).converted_at, "2026-10-08T10:00:00Z".parse().unwrap());
    assert_eq!(
        by(A).first_touch_at,
        "2026-10-03T10:00:00Z".parse().unwrap()
    );
    // The repeated event: B converted twice and appears once, at its first conversion.
    assert_eq!(by(B).converted_at, "2026-10-08T10:00:00Z".parse().unwrap());
    // No CRM person is known for these fictional persons.
    assert!(list.iter().all(|p| p.crm_person_key.is_none()));

    for (model, flag) in [
        (AttributionModel::Influenced, 0),
        (AttributionModel::First, 1),
        (AttributionModel::LastNonDirect, 2),
    ] {
        let (rows, _) = fx
            .rows(Fx::query(
                &m,
                model,
                AttributionDimension::Campaign,
                Some("spring"),
            ))
            .await;
        let aggregate = rows.iter().map(|r| r.1).sum::<u64>();
        let listed = list
            .iter()
            .filter(|p| match flag {
                0 => p.influenced,
                1 => p.sourced,
                _ => p.last_non_direct,
            })
            .count() as u64;
        assert_eq!(aggregate, listed, "{model:?}");
    }
    // A one-day lookback drops every touch from the list.
    let narrow = fx.touched(&m, 1).await;
    assert!(narrow.is_empty(), "{narrow:?}");
    fx.w.cleanup().await;
}

#[tokio::test]
async fn the_person_list_needs_pii_and_skips_unconsented_persons() {
    let Some(mut fx) = Fx::new("ct_pii").await else {
        return;
    };
    fx.world().await;
    let m = fx.signups().await;
    let denied = fx
        .reader()
        .persons_touched(&fx.cx(false), Fx::goal(&m), "spring", range(), 90)
        .await
        .unwrap_err();
    assert!(matches!(denied, AnalyticsError::Forbidden));
    // The system principal may read.
    let system = Ctx::system("campaigns.tests", fx.w.t.clock.clone());
    let list = fx
        .reader()
        .persons_touched(&system, Fx::goal(&m), "spring", range(), 90)
        .await
        .unwrap();
    assert_eq!(list.len(), 3);
    assert!(!list.iter().any(|p| p.person_id == uuid(D)));
    // Bad input: the lookback and the slug.
    for (slug, lookback) in [("spring", 0), ("spring", 181), ("", 90)] {
        let err = fx
            .reader()
            .persons_touched(&system, Fx::goal(&m), slug, range(), lookback)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AnalyticsError::Invalid(_)),
            "{slug} {lookback}: {err:?}"
        );
    }
    fx.w.cleanup().await;
}

#[tokio::test]
async fn the_self_reported_answer_is_a_pii_field_of_the_card() {
    let Some(fx) = Fx::new("ct_card").await else {
        return;
    };
    let person = uuid(0x71);
    sqlx::query(
        "INSERT INTO analytics.person (person_id, namespace, user_id, email, email_domain, name, traits,
                                       first_seen, created_at, updated_at, seq)
         VALUES ($1, $2, 'user-71', 'ada@kestrel.example', 'kestrel.example', 'Ada',
                 '{\"company\":\"Kestrel\",\"$hx_how_heard\":\"  a podcast  \"}', now(), now(), now(), nextval('analytics.identity_seq'))",
    )
    .bind(person)
    .bind(NS)
    .execute(fx.w.t.test.admin())
    .await
    .unwrap();
    let cards = fx
        .directory()
        .persons(&fx.cx(true), NS, &[person])
        .await
        .unwrap();
    assert_eq!(cards[0].self_reported.as_deref(), Some("a podcast"));
    assert_eq!(cards[0].company_hint.as_deref(), Some("Kestrel"));
    // Without `dc:analytics.pii` the card (email included) is not answered at all.
    assert!(matches!(
        fx.directory()
            .persons(&fx.cx(false), NS, &[person])
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    ));
    // A person without the trait has none.
    let other = uuid(0x72);
    sqlx::query(
        "INSERT INTO analytics.person (person_id, namespace, user_id, traits, first_seen, created_at, updated_at, seq)
         VALUES ($1, $2, 'user-72', '{}', now(), now(), now(), nextval('analytics.identity_seq'))",
    )
    .bind(other)
    .bind(NS)
    .execute(fx.w.t.test.admin())
    .await
    .unwrap();
    let cards = fx
        .directory()
        .persons(&fx.cx(true), NS, &[other])
        .await
        .unwrap();
    assert_eq!(cards[0].self_reported, None);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn campaign_values_are_normalised_before_grouping_and_a_person_of_two_spellings_counts_once()
{
    let Some(mut fx) = Fx::new("ct_spelling").await else {
        return;
    };
    fx.world().await;
    let (k, l): (u128, u128) = (0x2a, 0x2b);
    // K touches both spellings; L only the capitalised one.
    fx.session(
        "k1",
        k,
        "2026-10-03T10:00:00Z",
        "Paid Search",
        "Spring ",
        "granted",
    )
    .await;
    fx.session(
        "k2",
        k,
        "2026-10-04T10:00:00Z",
        "Paid Search",
        "spring",
        "granted",
    )
    .await;
    fx.session(
        "l1",
        l,
        "2026-10-03T10:00:00Z",
        "Paid Search",
        "Spring",
        "granted",
    )
    .await;
    fx.convert(k, "2026-10-08T10:00:00Z", "team", 1).await;
    fx.convert(l, "2026-10-08T10:00:00Z", "team", 1).await;
    let m = fx.signups().await;
    let ask = |model| Fx::query(&m, model, AttributionDimension::Campaign, Some("spring"));
    // A, B, G as before, plus K once and L: one row, five people.
    let (rows, total) = fx.rows(ask(AttributionModel::Influenced)).await;
    assert_eq!(rows, pairs(&[("spring", 5)]));
    assert_eq!(total, 8);
    // First touch: A, G (as before), K (first is "Spring ") and L.
    let (rows, _) = fx.rows(ask(AttributionModel::First)).await;
    assert_eq!(rows, pairs(&[("spring", 4)]));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_campaign_filter_with_no_match_still_reports_every_converting_person() {
    let Some(mut fx) = Fx::new("ct_nomatch_total").await else {
        return;
    };
    fx.world().await;
    let m = fx.signups().await;
    for model in [
        AttributionModel::Influenced,
        AttributionModel::First,
        AttributionModel::LastNonDirect,
    ] {
        let (rows, total) = fx
            .rows(Fx::query(
                &m,
                model,
                AttributionDimension::Campaign,
                Some("nothing"),
            ))
            .await;
        assert!(rows.is_empty(), "{model:?}");
        assert_eq!(
            total, 6,
            "{model:?}: ADR-0065, the total is converting persons"
        );
    }
    fx.w.cleanup().await;
}
