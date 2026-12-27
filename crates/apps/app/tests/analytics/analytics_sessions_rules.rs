//! The session job with editable channel rules and goals (DT5a A6, A7; plan D4, D5, D5a, D6):
//! the generalised channel SQL against ClickHouse (the A4 grid and a custom set with every
//! operator), goals in sessions (virtual-event, path and missing-key semantics), the engaged
//! rule, the rules version of nightly and late-event rewrites and the per-property
//! writer lock.
//!
//! Needs `WRAPT_TEST_CLICKHOUSE_*` (the SQL tests) and also `WRAPT_TEST_DATABASE_URL` and
//! `WRAPT_TEST_S3_*` (the session tests); each skips without them and fails under `CI`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use support::analytics_world::{event as base_event, ms};
use wrapt_analytics::{
    LOCK_NAMESPACE, channel_sql_expression_for, run_sessions_nightly_with, run_sessions_with,
    session_rebuilder, with_property_lock, with_property_lock_hooked,
};
use wrapt_analytics_api::{
    AnalyticsError, ChannelOp, ChannelPredicate, ChannelRule, ChannelRuleSet, EventMatch,
    MatchFilter, MatchOp, SessionGoal, SessionRebuild, SessionRules, SessionRulesSource,
    SignalField, Signals,
};
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;

// -- the channel SQL against ClickHouse -----------------------------------------------------------

#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct Graded {
    utm_source: String,
    utm_medium: String,
    utm_campaign: String,
    click_id_type: String,
    referrer_domain: String,
    referrer_class: String,
    channel: String,
}

/// `(SELECT arrayJoin([...]) AS name)` terms cross-joined: every combination of the axes.
fn grid_sql(axes: &[(&str, &[&str])], expression: &str) -> String {
    let side = |(i, (name, values)): (usize, &(&str, &[&str]))| {
        let list = values
            .iter()
            .map(|v| format!("'{v}'"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("(SELECT arrayJoin([{list}]) AS {name}) AS t{i}")
    };
    let mut from = side((0, &axes[0]));
    for (i, axis) in axes.iter().enumerate().skip(1) {
        from = format!("{from} CROSS JOIN {}", side((i, axis)));
    }
    format!(
        "SELECT utm_source, utm_medium, utm_campaign, click_id_type, referrer_domain,
                referrer_class, toString({expression}) AS channel
           FROM {from}"
    )
}

async fn graded(ch: &wrapt_clickhouse::ClickHouse, sql: &str) -> Vec<Graded> {
    ch.client()
        .query_raw(sql)
        .fetch_all::<Graded>()
        .await
        .unwrap()
}

fn check(set: &ChannelRuleSet, rows: &[Graded]) {
    for r in rows {
        let signals = Signals {
            utm_source: &r.utm_source,
            utm_medium: &r.utm_medium,
            utm_campaign: &r.utm_campaign,
            click_id_type: &r.click_id_type,
            referrer_domain: &r.referrer_domain,
            referrer_class: &r.referrer_class,
        };
        assert_eq!(r.channel, set.classify(&signals), "{signals:?}");
    }
}

fn identity(field: &str) -> String {
    field.to_owned()
}

#[tokio::test]
async fn the_default_set_in_clickhouse_equals_classify_on_the_grid() {
    let Some(ch) = TestClickHouse::require("sessions_rules_grid_default") else {
        return;
    };
    let handle = ch.handle(ch.databases(&[]));
    let set = ChannelRuleSet::default_v1();
    let sql = grid_sql(
        &[
            ("utm_source", &["", "newsletter"]),
            (
                "utm_medium",
                &[
                    "",
                    "cpc",
                    "CPC",
                    "ppc",
                    "paid_search",
                    "Paid_Search",
                    "paid_social",
                    "social_paid",
                    "display",
                    "Banner",
                    "cpm",
                    "email",
                    "EMAIL",
                    "affiliate",
                    "Affiliate",
                    "social",
                    "Social",
                    "newsletter-x",
                ],
            ),
            ("utm_campaign", &["", "spring"]),
            (
                "click_id_type",
                &[
                    "",
                    "gclid",
                    "gbraid",
                    "wbraid",
                    "msclkid",
                    "fbclid",
                    "li_fat_id",
                    "ttclid",
                    "twclid",
                    "rdt_cid",
                    "GCLID",
                    "unknown",
                ],
            ),
            (
                "referrer_domain",
                &[
                    "",
                    "chatgpt.com",
                    "www.chatgpt.com",
                    "Claude.AI",
                    "perplexity.ai",
                    "gemini.google.com",
                    "x.gemini.google.com",
                    "copilot.microsoft.com",
                    "notchatgpt.com",
                    "google.com",
                    "blog.example",
                    "www.acme.example",
                ],
            ),
            (
                "referrer_class",
                &[
                    "",
                    "search",
                    "social",
                    "ai_assistant",
                    "email",
                    "internal",
                    "other",
                ],
            ),
        ],
        &channel_sql_expression_for(&set, identity),
    );
    let rows = graded(&handle, &sql).await;
    assert!(rows.len() > 50_000, "{}", rows.len());
    check(&set, &rows);
}

fn p(field: SignalField, op: ChannelOp, values: &[&str]) -> ChannelPredicate {
    ChannelPredicate {
        field,
        op,
        values: values.iter().map(|v| (*v).to_owned()).collect(),
    }
}

fn rule(channel: &str, when: Vec<Vec<ChannelPredicate>>) -> ChannelRule {
    ChannelRule {
        channel: channel.to_owned(),
        when,
    }
}

/// Every operator, several groups per rule and several predicates per group.
fn custom_set() -> ChannelRuleSet {
    use ChannelOp::{DomainIn, Empty, In, NotEmpty, NotIn};
    use SignalField::{
        ClickIdType, ReferrerClass, ReferrerDomain, UtmCampaign, UtmMedium, UtmSource,
    };
    ChannelRuleSet {
        version: 2,
        rules: vec![
            rule(
                "Partners",
                vec![
                    vec![
                        p(UtmMedium, In, &["partner", "reseller"]),
                        p(UtmCampaign, NotIn, &["test"]),
                    ],
                    vec![
                        p(ReferrerDomain, DomainIn, &["partner.example"]),
                        p(UtmSource, Empty, &[]),
                    ],
                ],
            ),
            rule(
                "Has Click",
                vec![vec![
                    p(ClickIdType, NotEmpty, &[]),
                    p(ReferrerClass, NotIn, &["internal", "search"]),
                ]],
            ),
            rule(
                "News",
                vec![vec![
                    p(UtmSource, In, &["newsletter"]),
                    p(UtmCampaign, NotEmpty, &[]),
                ]],
            ),
            rule(
                "Blogs",
                vec![vec![p(
                    ReferrerDomain,
                    DomainIn,
                    &["blog.example", "news.example"],
                )]],
            ),
            rule(
                "Quiet",
                vec![vec![
                    p(UtmMedium, Empty, &[]),
                    p(ReferrerClass, In, &["other"]),
                ]],
            ),
        ],
    }
}

#[tokio::test]
async fn a_custom_set_with_every_operator_in_clickhouse_equals_classify() {
    let Some(ch) = TestClickHouse::require("sessions_rules_grid_custom") else {
        return;
    };
    let handle = ch.handle(ch.databases(&[]));
    let set = custom_set();
    set.validate().unwrap();
    let sql = grid_sql(
        &[
            ("utm_source", &["", "newsletter", "Newsletter"]),
            ("utm_medium", &["", "partner", "PARTNER", "reseller", "x"]),
            ("utm_campaign", &["", "test", "Test", "spring"]),
            ("click_id_type", &["", "gclid", "fbclid"]),
            (
                "referrer_domain",
                &[
                    "",
                    "partner.example",
                    "www.partner.example",
                    "Blog.Example",
                    "news.example",
                    "notpartner.example",
                    "other.example",
                ],
            ),
            ("referrer_class", &["", "internal", "search", "other"]),
        ],
        &channel_sql_expression_for(&set, identity),
    );
    let rows = graded(&handle, &sql).await;
    assert_eq!(rows.len(), 3 * 5 * 4 * 3 * 7 * 4);
    check(&set, &rows);
    let seen: std::collections::BTreeSet<_> = rows.iter().map(|r| r.channel.as_str()).collect();
    for want in ["Partners", "Has Click", "News", "Blogs", "Quiet", "Other"] {
        assert!(seen.contains(want), "{want} never classified: {seen:?}");
    }
}

// -- the session job ------------------------------------------------------------------------------

/// A rules source the test switches between runs.
#[derive(Clone)]
struct Rules(Arc<Mutex<SessionRules>>);

impl Rules {
    fn new(rules: SessionRules) -> Self {
        Self(Arc::new(Mutex::new(rules)))
    }

    fn set(&self, rules: SessionRules) {
        *self.0.lock().unwrap() = rules;
    }
}

#[async_trait]
impl SessionRulesSource for Rules {
    async fn session_rules(&self, _property_id: u16) -> Result<SessionRules, AnalyticsError> {
        Ok(self.0.lock().unwrap().clone())
    }
}

fn partners(version: u32) -> ChannelRuleSet {
    ChannelRuleSet {
        version,
        rules: vec![rule(
            "Partners",
            vec![vec![p(SignalField::UtmMedium, ChannelOp::In, &["partner"])]],
        )],
    }
}

fn goal(slug: &str, event: &str, filters: &[(&str, MatchOp, &str)]) -> SessionGoal {
    SessionGoal {
        slug: slug.to_owned(),
        matches: EventMatch {
            event: event.to_owned(),
            filters: filters
                .iter()
                .map(|(field, op, value)| MatchFilter {
                    field: (*field).to_owned(),
                    op: *op,
                    value: (*value).to_owned(),
                })
                .collect(),
        },
    }
}

/// The part of the analytics world the session job needs: an app on a fresh database and a
/// ClickHouse with the analytics schema. No object store (the session job never reads one).
struct World {
    t: support::TestApp,
    _ch: TestClickHouse,
    handle: wrapt_clickhouse::ClickHouse,
    db: String,
}

async fn world(name: &str) -> Option<World> {
    let ch = TestClickHouse::require(name)?;
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&[
        "analytics",
        "dim",
        "experiments",
        "revenue_raw",
        "revenue_dict",
        "revenue_api",
    ]);
    let handle = ch.handle(dbs.clone());
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let clock = wrapt_testkit::manual_clock();
    clock.set(support::analytics_world::at("2026-10-27T10:00:00Z"));
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let app = Box::pin(wrapt_app::build_with(
        support::config(&test, &[]),
        wrapt_app::ProcessRole::Server,
        wrapt_app::Overrides {
            db: Some(support::app_pool(&test).await),
            clickhouse: Some(handle.clone()),
            clock: Some(dyn_clock),
            ..wrapt_app::Overrides::default()
        },
    ))
    .await
    .unwrap();
    for spec in &app.clickhouse_schemas {
        wrapt_clickhouse::migrate::run(&handle, spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
    }
    Some(World {
        t: support::TestApp { test, app, clock },
        _ch: ch,
        db: dbs.get("analytics").unwrap().to_owned(),
        handle,
    })
}

impl World {
    fn deps_with(
        &self,
        clickhouse: wrapt_clickhouse::ClickHouse,
    ) -> wrapt_analytics::AnalyticsDeps {
        let p = &self.t.app.platform;
        wrapt_analytics::AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: Some(clickhouse),
            archive: None,
            jobs: p.late_jobs.clone(),
        }
    }

    async fn ch_events(&self, rows: &[EventRow]) {
        let client = self.handle.insert_client().with_database(&self.db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        for row in rows {
            insert.write(row).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    async fn cleanup(&self) {}
}

struct Fx {
    w: World,
    cx: Ctx,
    property: u16,
}

#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
struct Session {
    session_key: String,
    channel: String,
    channel_rules_version: u32,
    goals: Vec<String>,
    is_bounce: u8,
    is_engaged: u8,
    version: u64,
}

const SESSIONS: &str = "SELECT session_key, channel, channel_rules_version, goals, is_bounce,
        is_engaged, version
   FROM `{db}`.sessions FINAL WHERE is_deleted = 0 ORDER BY start, session_key";

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        let w = world(name).await?;
        let cx = Ctx::system("sessions-rules-test", w.t.clock.clone());
        let property = Self::add_property(&w, "acme-web", "acme.example").await;
        Some(Self { w, cx, property })
    }

    async fn add_property(w: &World, slug: &str, namespace: &str) -> u16 {
        let id: i16 = sqlx::query_scalar(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             VALUES ($1, $1, 'web', $2, 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
        )
        .bind(slug)
        .bind(namespace)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        u16::try_from(id).unwrap()
    }

    async fn run(&self, rules: &Rules) {
        let deps = self.w.deps_with(self.w.handle.clone());
        run_sessions_with(&deps, rules, &self.cx).await.unwrap();
    }

    async fn nightly(&self, rules: &Rules) {
        let deps = self.w.deps_with(self.w.handle.clone());
        run_sessions_nightly_with(&deps, rules, &self.cx)
            .await
            .unwrap();
    }

    async fn sessions(&self) -> Vec<Session> {
        self.w
            .handle
            .client()
            .query_raw(&SESSIONS.replace("{db}", &self.w.db))
            .fetch_all::<Session>()
            .await
            .unwrap()
    }

    /// An event of this property at `at` (an RFC 3339 time) in the cookie session `session`.
    fn ev(&self, n: u128, at: &str, session: &str, f: impl FnOnce(&mut EventRow)) -> EventRow {
        let mut e = base_event(n, self.property, 1, at, 1);
        e.timestamp = ms(at);
        e.received_at = ms(at);
        e.session_id = session.to_owned();
        f(&mut e);
        e
    }
}

/// A UUIDv7 session id minted at `at`, as the edge does.
fn sid(at: &str, n: u64) -> String {
    let t = u64::try_from(ms(at)).unwrap();
    format!("{:08x}-{:04x}-7000-8000-{n:012x}", t >> 16, t & 0xffff)
}

fn by_key<'a>(rows: &'a [Session], key: &str) -> &'a Session {
    rows.iter().find(|r| r.session_key == key).unwrap()
}

#[tokio::test]
async fn a_custom_channel_set_classifies_new_sessions_and_stores_its_version() {
    let Some(fx) = Fx::new("sessions_rules_channels").await else {
        return;
    };
    let (a, b) = (
        sid("2026-10-26T10:00:00Z", 1),
        sid("2026-10-26T11:00:00Z", 2),
    );
    fx.w.ch_events(&[
        fx.ev(1, "2026-10-26T10:00:00Z", &a, |e| {
            e.utm_medium = "partner".into();
        }),
        fx.ev(2, "2026-10-26T11:00:00Z", &b, |_| {}),
    ])
    .await;
    // The custom set has no rule for a visit with nothing: only the built-in Direct would.
    let mut set = partners(2);
    set.rules.push(rule(
        "Direct",
        vec![vec![
            p(SignalField::ReferrerDomain, ChannelOp::Empty, &[]),
            p(SignalField::UtmMedium, ChannelOp::Empty, &[]),
        ]],
    ));
    let rules = Rules::new(SessionRules {
        channels: set,
        goals: vec![],
    });
    fx.run(&rules).await;
    let rows = fx.sessions().await;
    assert_eq!(rows.len(), 2);
    let (x, y) = (by_key(&rows, &a), by_key(&rows, &b));
    assert_eq!(
        (x.channel.as_str(), x.channel_rules_version),
        ("Partners", 2)
    );
    assert_eq!((y.channel.as_str(), y.channel_rules_version), ("Direct", 2));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn goals_come_from_virtual_events_path_patterns_and_skip_archived_ones() {
    let Some(fx) = Fx::new("sessions_rules_goals").await else {
        return;
    };
    let toggle = goal(
        "pricing_billing_toggle",
        "$click",
        &[
            ("properties.data_track", MatchOp::Eq, "billing-toggle"),
            ("path", MatchOp::Eq, "/pricing"),
        ],
    );
    let docs = goal(
        "docs_visit",
        "$pageview",
        &[("path", MatchOp::StartsWith, "/docs/")],
    );
    // The archived goal is not in the source's list (the web module filters it); it matches an
    // event the test sends, so a leak would show.
    let _archived = goal(
        "old_goal",
        "$pageview",
        &[("path", MatchOp::Eq, "/pricing")],
    );
    let rules = Rules::new(SessionRules {
        channels: ChannelRuleSet::default_v1(),
        goals: vec![docs, toggle],
    });
    let (a, b, c, d) = (
        sid("2026-10-26T10:00:00Z", 1),
        sid("2026-10-26T11:00:00Z", 2),
        sid("2026-10-26T12:00:00Z", 3),
        sid("2026-10-26T13:00:00Z", 4),
    );
    fx.w.ch_events(&[
        fx.ev(1, "2026-10-26T10:00:00Z", &a, |_| {}),
        fx.ev(2, "2026-10-26T10:00:20Z", &a, |e| {
            e.event = "$click".into();
            e.properties = r#"{"data_track":"billing-toggle"}"#.into();
        }),
        fx.ev(3, "2026-10-26T11:00:00Z", &b, |e| {
            e.path = "/docs/quickstart".into();
        }),
        fx.ev(4, "2026-10-26T12:00:00Z", &c, |e| {
            e.event = "$click".into();
            e.properties = r#"{"data_track":"other"}"#.into();
        }),
        fx.ev(5, "2026-10-26T13:00:00Z", &d, |e| {
            e.event = "$click".into();
            e.path = "/other".into();
            e.properties = r#"{"data_track":"billing-toggle"}"#.into();
        }),
    ])
    .await;
    fx.run(&rules).await;
    let rows = fx.sessions().await;
    assert_eq!(by_key(&rows, &a).goals, ["pricing_billing_toggle"]);
    assert_eq!(by_key(&rows, &b).goals, ["docs_visit"]);
    assert!(by_key(&rows, &c).goals.is_empty());
    assert!(by_key(&rows, &d).goals.is_empty());
    assert!(
        rows.iter()
            .all(|r| !r.goals.contains(&"old_goal".to_owned()))
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_missing_property_never_matches_a_positive_filter_and_always_a_negative_one() {
    let Some(fx) = Fx::new("sessions_rules_missing").await else {
        return;
    };
    let on = |slug: &str, op| goal(slug, "custom_x", &[("properties.plan", op, "pro")]);
    let rules = Rules::new(SessionRules {
        channels: ChannelRuleSet::default_v1(),
        goals: vec![
            on("g_eq", MatchOp::Eq),
            on("g_neq", MatchOp::Neq),
            goal(
                "g_contains",
                "custom_x",
                &[("properties.plan", MatchOp::Contains, "ro")],
            ),
            goal(
                "g_not_contains",
                "custom_x",
                &[("properties.plan", MatchOp::NotContains, "ro")],
            ),
            goal(
                "g_starts",
                "custom_x",
                &[("properties.plan", MatchOp::StartsWith, "pr")],
            ),
        ],
    });
    // One event per session: the key is missing, empty, a match, a number, null, an object.
    let cases: [(&str, &str, &[&str]); 6] = [
        (r#"{"other":1}"#, "missing", &["g_neq", "g_not_contains"]),
        (r#"{"plan":""}"#, "empty", &["g_neq", "g_not_contains"]),
        (
            r#"{"plan":"pro"}"#,
            "match",
            &["g_contains", "g_eq", "g_starts"],
        ),
        (r#"{"plan":5}"#, "number", &["g_neq", "g_not_contains"]),
        (r#"{"plan":null}"#, "null", &["g_neq", "g_not_contains"]),
        (
            r#"{"plan":{"a":1}}"#,
            "object",
            &["g_neq", "g_not_contains"],
        ),
    ];
    let mut rows = Vec::new();
    for (i, (json, _, _)) in cases.iter().enumerate() {
        let session = sid("2026-10-26T10:00:00Z", 100 + i as u64);
        rows.push(
            fx.ev(100 + i as u128, "2026-10-26T10:00:00Z", &session, |e| {
                e.event = "custom_x".into();
                e.properties = (*json).to_owned();
            }),
        );
    }
    fx.w.ch_events(&rows).await;
    fx.run(&rules).await;
    let sessions = fx.sessions().await;
    for (i, (json, name, want)) in cases.iter().enumerate() {
        let key = sid("2026-10-26T10:00:00Z", 100 + i as u64);
        assert_eq!(by_key(&sessions, &key).goals, *want, "{name}: {json}");
    }
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_goal_makes_a_three_second_single_pageview_session_engaged_but_still_a_bounce() {
    let Some(fx) = Fx::new("sessions_rules_engaged").await else {
        return;
    };
    let rules = Rules::new(SessionRules {
        channels: ChannelRuleSet::default_v1(),
        goals: vec![goal(
            "docs_visit",
            "$pageview",
            &[("path", MatchOp::StartsWith, "/docs/")],
        )],
    });
    let (a, b) = (
        sid("2026-10-26T10:00:00Z", 1),
        sid("2026-10-26T11:00:00Z", 2),
    );
    fx.w.ch_events(&[
        fx.ev(1, "2026-10-26T10:00:00Z", &a, |e| {
            e.path = "/docs/start".into();
        }),
        fx.ev(2, "2026-10-26T10:00:03Z", &a, |e| {
            e.event = "$pageleave".into();
            e.properties = r#"{"engaged_ms":3000}"#.into();
        }),
        // The same shape without the goal stays a plain bounce.
        fx.ev(3, "2026-10-26T11:00:00Z", &b, |e| {
            e.path = "/pricing".into();
        }),
        fx.ev(4, "2026-10-26T11:00:03Z", &b, |e| {
            e.event = "$pageleave".into();
            e.properties = r#"{"engaged_ms":3000}"#.into();
        }),
    ])
    .await;
    fx.run(&rules).await;
    let rows = fx.sessions().await;
    let (x, y) = (by_key(&rows, &a), by_key(&rows, &b));
    assert_eq!((x.is_bounce, x.is_engaged), (1, 1));
    assert_eq!((y.is_bounce, y.is_engaged), (1, 0));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn nightly_and_late_event_rewrites_use_the_active_rules_and_untouched_sessions_keep_theirs() {
    let Some(fx) = Fx::new("sessions_rules_versions").await else {
        return;
    };
    let rules = Rules::new(SessionRules::default());
    let y1 = sid("2026-10-26T10:00:00Z", 1);
    let y2 = sid("2026-10-26T11:00:00Z", 2);
    let old1 = sid("2026-10-24T10:00:00Z", 3);
    let old2 = sid("2026-10-24T11:00:00Z", 4);
    fx.w.ch_events(&[
        fx.ev(1, "2026-10-26T10:00:00Z", &y1, |_| {}),
        fx.ev(2, "2026-10-26T11:00:00Z", &y2, |_| {}),
        fx.ev(3, "2026-10-24T10:00:00Z", &old1, |_| {}),
        fx.ev(4, "2026-10-24T11:00:00Z", &old2, |_| {}),
    ])
    .await;
    fx.run(&rules).await;
    let rows = fx.sessions().await;
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|r| r.channel_rules_version == 1));

    // Version 2 is activated: the nightly run rewrites yesterday (2026-10-26) with it.
    rules.set(SessionRules {
        channels: partners(2),
        goals: vec![],
    });
    fx.nightly(&rules).await;
    let rows = fx.sessions().await;
    assert_eq!(by_key(&rows, &y1).channel_rules_version, 2);
    assert_eq!(by_key(&rows, &y2).channel_rules_version, 2);
    assert_eq!(by_key(&rows, &old1).channel_rules_version, 1);
    assert_eq!(by_key(&rows, &old2).channel_rules_version, 1);

    // A late event of a session three days ago: the incremental run rewrites only that session.
    // The cursor sits just before the new insert so the two-minute overlap re-reads nothing else.
    sqlx::query(
        "UPDATE analytics.job_cursor SET cursor = now() + interval '2 minutes'
          WHERE job = 'analytics.sessions'",
    )
    .execute(fx.w.t.test.admin())
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    fx.w.ch_events(&[fx.ev(5, "2026-10-24T10:01:00Z", &old1, |e| {
        e.path = "/late".into();
    })])
    .await;
    fx.run(&rules).await;
    let rows = fx.sessions().await;
    assert_eq!(by_key(&rows, &old1).channel_rules_version, 2);
    assert_eq!(
        by_key(&rows, &old2).channel_rules_version,
        1,
        "untouched keeps version 1"
    );
    assert_eq!(by_key(&rows, &y1).channel_rules_version, 2);
    fx.w.cleanup().await;
}

// -- the writer lock ------------------------------------------------------------------------------

#[tokio::test]
async fn a_held_property_lock_blocks_that_propertys_run_until_released() {
    let Some(fx) = Fx::new("sessions_rules_lock").await else {
        return;
    };
    let other = Fx::add_property(&fx.w, "other-web", "other.example").await;
    let session = sid("2026-10-26T10:00:00Z", 1);
    fx.w.ch_events(&[fx.ev(1, "2026-10-26T10:00:00Z", &session, |_| {})])
        .await;

    // The test holds the property's lock on its own connection.
    let mut held = fx.w.t.test.admin().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(hashtext($1), $2)")
        .bind(LOCK_NAMESPACE)
        .bind(i32::from(fx.property))
        .execute(&mut *held)
        .await
        .unwrap();

    // Another property's writer is not blocked.
    let db = fx.w.t.app.platform.db.clone();
    let got = tokio::time::timeout(
        Duration::from_secs(5),
        with_property_lock(&db, &fx.w.handle, other, |_| async {
            Ok::<_, AnalyticsError>(7)
        }),
    )
    .await
    .expect("another property must not wait")
    .unwrap();
    assert_eq!(got, 7);

    // This property's incremental run waits.
    let deps = fx.w.deps_with(fx.w.handle.clone());
    let rules = Rules::new(SessionRules::default());
    let cx = fx.cx.clone();
    let mut run = tokio::spawn(async move { run_sessions_with(&deps, &rules, &cx).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(1500), &mut run)
            .await
            .is_err(),
        "the run must wait for the lock"
    );
    assert!(
        fx.sessions().await.is_empty(),
        "nothing was written while locked"
    );

    sqlx::query("SELECT pg_advisory_unlock(hashtext($1), $2)")
        .bind(LOCK_NAMESPACE)
        .bind(i32::from(fx.property))
        .execute(&mut *held)
        .await
        .unwrap();
    let report = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the run finishes after the release")
        .unwrap()
        .unwrap();
    assert_eq!(report.chunks, 1);
    assert_eq!(fx.sessions().await.len(), 1);

    // The lock is free again once the run is done.
    let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtext($1), $2)")
        .bind(LOCK_NAMESPACE)
        .bind(i32::from(fx.property))
        .fetch_one(&mut *held)
        .await
        .unwrap();
    assert!(free, "the run released the lock");
    fx.w.cleanup().await;
}

#[tokio::test]
async fn an_erroring_or_panicking_writer_does_not_leak_the_lock() {
    let Some(fx) = Fx::new("sessions_rules_lock_leak").await else {
        return;
    };
    let db = fx.w.t.app.platform.db.clone();
    let err = with_property_lock(&db, &fx.w.handle, fx.property, |_| async {
        Err::<(), _>(AnalyticsError::Internal)
    })
    .await;
    assert!(err.is_err());
    let again = tokio::time::timeout(
        Duration::from_secs(5),
        with_property_lock(&db, &fx.w.handle, fx.property, |_| async {
            Ok::<_, AnalyticsError>(1)
        }),
    )
    .await
    .expect("free after an error")
    .unwrap();
    assert_eq!(again, 1);

    let d2 = db.clone();
    let ch2 = fx.w.handle.clone();
    let property = fx.property;
    let panicked = tokio::spawn(async move {
        with_property_lock(&d2, &ch2, property, |_| async {
            panic!("boom");
            #[allow(unreachable_code)]
            Ok::<(), AnalyticsError>(())
        })
        .await
    })
    .await;
    assert!(panicked.is_err());
    let after = tokio::time::timeout(
        Duration::from_secs(10),
        with_property_lock(&db, &fx.w.handle, fx.property, |_| async {
            Ok::<_, AnalyticsError>(2)
        }),
    )
    .await
    .expect("free after a panic")
    .unwrap();
    assert_eq!(after, 2);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_writer_cancelled_during_unlock_does_not_leak_the_lock() {
    let Some(fx) = Fx::new("sessions_rules_lock_unlock_cancel").await else {
        return;
    };
    let db = fx.w.t.app.platform.db.clone();
    let reached = Arc::new(tokio::sync::Notify::new());
    let (d2, r2, property) = (db.clone(), reached.clone(), fx.property);
    let ch2 = fx.w.handle.clone();
    let task = tokio::spawn(async move {
        with_property_lock_hooked(
            &d2,
            &ch2,
            property,
            Duration::from_secs(5),
            |_| async { Ok::<_, AnalyticsError>(()) },
            async move {
                r2.notify_one();
                std::future::pending::<()>().await;
            },
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(10), reached.notified())
        .await
        .expect("the writer reached the unlock point");
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    // Another session must be able to take the lock. A fresh connection, not a pooled one: the
    // lock is re-entrant within a session, so the leaking pooled connection would succeed.
    let mut free = false;
    for _ in 0..50 {
        let mut other =
            <sqlx::PgConnection as sqlx::Connection>::connect_with(&*db.pool().connect_options())
                .await
                .unwrap();
        free = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtext($1), $2)")
            .bind(LOCK_NAMESPACE)
            .bind(i32::from(fx.property))
            .fetch_one(&mut other)
            .await
            .unwrap();
        if free {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(free, "a writer cancelled during unlock leaked the lock");
    fx.w.cleanup().await;
}

// -- the session rebuild (DT5a A8, plan D7, D5a) --------------------------------------

impl Fx {
    fn rebuilder(&self, rules: &Rules) -> Arc<dyn SessionRebuild> {
        session_rebuilder(
            self.w.deps_with(self.w.handle.clone()),
            Arc::new(rules.clone()),
        )
    }

    async fn rebuild(&self, rules: &Rules, day: &str) -> wrapt_analytics_api::RebuiltDay {
        self.rebuilder(rules)
            .rebuild_day(&self.cx, self.property, day.parse().unwrap())
            .await
            .unwrap()
    }

    /// `(distinct versions, sessions, partners, pageviews)` of the day's rollup tables; all 0 since
    /// D6 (the rollups are no longer written).
    async fn rollups(&self, day: &str) -> (u64, u64, u64, u64) {
        let db = &self.w.db;
        let id = self.property;
        let one = |sql: String| async move {
            self.w
                .handle
                .client()
                .query_raw(&sql)
                .fetch_one::<u64>()
                .await
                .unwrap()
        };
        let versions = one(format!(
            "SELECT uniqExact(version) FROM `{db}`.sessions_hourly WHERE property_id = {id} AND day = '{day}'"
        ))
        .await;
        let sessions = one(format!(
            "SELECT toUInt64(sum(sessions)) FROM `{db}`.sessions_hourly_v WHERE property_id = {id} AND day = '{day}'"
        ))
        .await;
        let partners = one(format!(
            "SELECT toUInt64(sumIf(sessions, channel = 'Partners')) FROM `{db}`.sessions_hourly_v WHERE property_id = {id} AND day = '{day}'"
        ))
        .await;
        let pageviews = one(format!(
            "SELECT toUInt64(sum(pageviews)) FROM `{db}`.pageviews_daily_v WHERE property_id = {id} AND day = '{day}'"
        ))
        .await;
        (versions, sessions, partners, pageviews)
    }
}

async fn seed_two_days(fx: &Fx) -> (String, String, String) {
    let y1 = sid("2026-10-26T10:00:00Z", 1);
    let y2 = sid("2026-10-26T11:00:00Z", 2);
    let old = sid("2026-10-24T10:00:00Z", 3);
    fx.w.ch_events(&[
        fx.ev(1, "2026-10-26T10:00:00Z", &y1, |e| {
            e.utm_medium = "partner".into();
        }),
        fx.ev(2, "2026-10-26T11:00:00Z", &y2, |_| {}),
        fx.ev(3, "2026-10-24T10:00:00Z", &old, |e| {
            e.utm_medium = "partner".into();
        }),
    ])
    .await;
    (y1, y2, old)
}

#[tokio::test]
async fn rebuild_day_rewrites_one_day_with_the_new_rules_and_leaves_other_days_alone() {
    let Some(fx) = Fx::new("sessions_rebuild_day").await else {
        return;
    };
    let (y1, y2, old) = seed_two_days(&fx).await;
    let rules = Rules::new(SessionRules::default());
    fx.run(&rules).await;
    let before = fx.sessions().await;
    assert!(before.iter().all(|r| r.channel_rules_version == 1));

    // The partners set is activated; only the rebuilt day is re-materialised.
    rules.set(SessionRules {
        channels: partners(2),
        goals: vec![],
    });
    let report = fx.rebuild(&rules, "2026-10-26").await;
    assert_eq!(report.rollup_days, 0);
    let after = fx.sessions().await;
    let (a, b) = (by_key(&after, &y1), by_key(&after, &y2));
    assert_eq!(
        (a.channel.as_str(), a.channel_rules_version),
        ("Partners", 2)
    );
    assert_eq!((b.channel.as_str(), b.channel_rules_version), ("Other", 2));
    assert!(a.version > by_key(&before, &y1).version);
    assert!(b.version > by_key(&before, &y2).version);
    let untouched = by_key(&after, &old);
    assert_eq!(untouched.channel_rules_version, 1);
    assert_eq!(untouched.version, by_key(&before, &old).version);
    assert_eq!(after.len(), 3);

    // D6: no rollup rows are written, for the rebuilt day or any other.
    assert_eq!(fx.rollups("2026-10-26").await, (0, 0, 0, 0));
    assert_eq!(fx.rollups("2026-10-24").await, (0, 0, 0, 0));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_rebuild_without_clickhouse_fails_and_an_unknown_property_is_not_found() {
    let Some(fx) = Fx::new("sessions_rebuild_errors").await else {
        return;
    };
    let rules = Rules::new(SessionRules::default());
    let missing = fx
        .rebuilder(&rules)
        .rebuild_day(&fx.cx, fx.property + 99, "2026-10-26".parse().unwrap())
        .await;
    assert_eq!(missing, Err(AnalyticsError::NotFound));
    let mut deps = fx.w.deps_with(fx.w.handle.clone());
    deps.clickhouse = None;
    let none = session_rebuilder(deps, Arc::new(rules))
        .rebuild_day(&fx.cx, fx.property, "2026-10-26".parse().unwrap())
        .await;
    assert_eq!(none, Err(AnalyticsError::Internal));
    fx.w.cleanup().await;
}

async fn hold(fx: &Fx) -> sqlx::pool::PoolConnection<sqlx::Postgres> {
    let mut held = fx.w.t.test.admin().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(hashtext($1), $2)")
        .bind(LOCK_NAMESPACE)
        .bind(i32::from(fx.property))
        .execute(&mut *held)
        .await
        .unwrap();
    held
}

async fn release(fx: &Fx, held: &mut sqlx::pool::PoolConnection<sqlx::Postgres>) {
    sqlx::query("SELECT pg_advisory_unlock(hashtext($1), $2)")
        .bind(LOCK_NAMESPACE)
        .bind(i32::from(fx.property))
        .execute(&mut **held)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_rebuild_waiting_for_the_lock_uses_the_rules_activated_while_it_waited() {
    let Some(fx) = Fx::new("sessions_rebuild_overlap").await else {
        return;
    };
    let (y1, y2, _) = seed_two_days(&fx).await;
    let rules = Rules::new(SessionRules::default());
    fx.run(&rules).await;
    let before = fx.sessions().await;
    let earlier = before.iter().map(|r| r.version).max().unwrap();

    let mut held = hold(&fx).await;
    let rebuilder = fx.rebuilder(&rules);
    let (cx, property) = (fx.cx.clone(), fx.property);
    let mut run = tokio::spawn(async move {
        rebuilder
            .rebuild_day(&cx, property, "2026-10-26".parse().unwrap())
            .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(1500), &mut run)
            .await
            .is_err(),
        "the rebuild waits for the lock"
    );
    // The new version is activated while the rebuild waits: it must be read after the lock.
    rules.set(SessionRules {
        channels: partners(2),
        goals: vec![],
    });
    release(&fx, &mut held).await;
    tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("the rebuild runs after the release")
        .unwrap()
        .unwrap();

    let after = fx.sessions().await;
    let (a, b) = (by_key(&after, &y1), by_key(&after, &y2));
    assert_eq!(
        (a.channel.as_str(), a.channel_rules_version),
        ("Partners", 2)
    );
    assert_eq!(b.channel_rules_version, 2);
    assert!(a.version > earlier && b.version > earlier);
    assert_eq!(
        fx.rollups("2026-10-26").await,
        (0, 0, 0, 0),
        "no rollups (D6)"
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn an_incremental_run_after_a_rebuild_reads_the_newest_rules_and_writes_a_higher_version() {
    let Some(fx) = Fx::new("sessions_rebuild_then_incremental").await else {
        return;
    };
    let (y1, _, _) = seed_two_days(&fx).await;
    let rules = Rules::new(SessionRules::default());
    fx.run(&rules).await;
    rules.set(SessionRules {
        channels: partners(2),
        goals: vec![],
    });
    fx.rebuild(&rules, "2026-10-26").await;
    let rebuilt = fx.sessions().await;
    let rebuilt_version = by_key(&rebuilt, &y1).version;

    // A late event for the same session; version 3 is active when the incremental run starts.
    rules.set(SessionRules {
        channels: partners(3),
        goals: vec![],
    });
    sqlx::query(
        "UPDATE analytics.job_cursor SET cursor = now() + interval '2 minutes'
          WHERE job = 'analytics.sessions'",
    )
    .execute(fx.w.t.test.admin())
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    fx.w.ch_events(&[fx.ev(9, "2026-10-26T10:05:00Z", &y1, |e| {
        e.path = "/late".into();
    })])
    .await;
    fx.run(&rules).await;
    let rows = fx.sessions().await;
    let late = by_key(&rows, &y1);
    assert_eq!(late.channel_rules_version, 3);
    assert!(late.version > rebuilt_version);
    assert_eq!(
        fx.rollups("2026-10-26").await,
        (0, 0, 0, 0),
        "no rollups (D6)"
    );
    fx.w.cleanup().await;
}
