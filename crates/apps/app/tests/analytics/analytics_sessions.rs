//! The session job (DT3b B3; plan DT3 D16; WEB-FR-22, WEB-FR-23): cookie sessions with the bounce
//! and engaged rules, a late earlier event, cookieless splits at 30 minutes idle, at midnight in
//! the property's time zone and on a campaign change (with the superseded key deleted), the
//! default channel rules, the nightly rebuild, and (D6, 2026-12-01) no rollup rows: the web
//! overview reads raw events.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and `WRAPT_TEST_S3_*` (each
//! test skips without them and fails under `CI`). Time is a manual clock; ClickHouse keeps its own
//! `_inserted_at`. Events carry fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::analytics_world::{World, event as base_event, ms, uuid, world};
use wrapt_analytics::{run_sessions, run_sessions_nightly};
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_analytics_ingest::rows::enums::ID_MODE_COOKIELESS;
use wrapt_core::Ctx;

const DAY: &str = "2026-10-26";

struct Fx {
    w: World,
    cx: Ctx,
    property: u16,
}

#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
struct Session {
    session_key: String,
    key_date: String,
    entry_path: String,
    exit_path: String,
    start: i64,
    end: i64,
    pageviews: u32,
    events: u32,
    engaged_ms: u32,
    is_bounce: u8,
    is_engaged: u8,
    channel: String,
    id_mode: String,
    version: u64,
}

impl Session {
    /// Everything but the version: what two rebuilds must agree on.
    fn content(&self) -> Session {
        Session {
            version: 0,
            ..self.clone()
        }
    }
}

const SESSIONS: &str = "SELECT session_key, toString(key_date) AS key_date, entry_path, exit_path,
        toInt64(toUnixTimestamp64Milli(start)) AS start, toInt64(toUnixTimestamp64Milli(`end`)) AS end,
        toUInt32(pageviews) AS pageviews, events, engaged_ms, is_bounce, is_engaged, channel,
        toString(id_mode) AS id_mode, version
   FROM `{db}`.sessions FINAL WHERE is_deleted = 0 ORDER BY start, session_key";

impl Fx {
    async fn new(name: &str, timezone: &str) -> Option<Self> {
        let w = world(name).await?;
        let cx = Ctx::system("sessions-test", w.t.clock.clone());
        let property: i16 = sqlx::query_scalar(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             VALUES ('acme-web', 'Acme web', 'web', 'acme.example', $1, now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
        )
        .bind(timezone)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        Some(Self {
            w,
            cx,
            property: u16::try_from(property).unwrap(),
        })
    }

    async fn run(&self) -> wrapt_analytics::SessionsReport {
        let deps = self.w.deps_with(self.w.handle.clone());
        run_sessions(&deps, &self.cx).await.unwrap()
    }

    async fn nightly(&self) -> wrapt_analytics::SessionsReport {
        let deps = self.w.deps_with(self.w.handle.clone());
        run_sessions_nightly(&deps, &self.cx).await.unwrap()
    }

    async fn put(&self, rows: &[EventRow]) {
        self.w.ch_events(rows).await;
    }

    async fn ch<T>(&self, sql: &str) -> Vec<T>
    where
        T: for<'a> clickhouse::Row<Value<'a> = T> + serde::de::DeserializeOwned + 'static,
    {
        self.w
            .handle
            .client()
            .query_raw(&sql.replace("{db}", &self.w.db))
            .fetch_all::<T>()
            .await
            .unwrap()
    }

    async fn sessions(&self) -> Vec<Session> {
        self.ch(SESSIONS).await
    }

    async fn count(&self, sql: &str) -> u64 {
        self.w.ch_u64(sql).await
    }

    /// An event of this property at `at` (an RFC 3339 time).
    fn ev(&self, n: u128, at: &str, f: impl FnOnce(&mut EventRow)) -> EventRow {
        let mut e = base_event(n, self.property, 1, at, 1);
        e.timestamp = ms(at);
        e.received_at = ms(at);
        f(&mut e);
        e
    }
}

/// A UUIDv7 session id minted at `at`, as the edge does.
fn sid(at: &str, n: u64) -> String {
    let t = u64::try_from(ms(at)).unwrap();
    format!("{:08x}-{:04x}-7000-8000-{n:012x}", t >> 16, t & 0xffff)
}

fn cookie(session: &str) -> impl FnOnce(&mut EventRow) + '_ {
    move |e| {
        e.session_id = session.into();
    }
}

fn cookieless(hash: u64, path: &str) -> impl FnOnce(&mut EventRow) + '_ {
    move |e| {
        e.session_id = String::new();
        e.id_mode = ID_MODE_COOKIELESS;
        e.visitor_hash = hash;
        e.anonymous_id = String::new();
        e.path = path.into();
    }
}

fn pageleave(e: &mut EventRow, engaged_ms: u32) {
    e.event = "$pageleave".into();
    e.properties = format!(r#"{{"engaged_ms":{engaged_ms},"scroll_depth":40}}"#);
}

// -- cookie sessions ----------------------------------------------------------------------------

#[tokio::test]
async fn cookie_sessions_apply_the_bounce_and_engaged_rules_to_deduplicated_events() {
    let Some(fx) = Fx::new("sessions_cookie", "UTC").await else {
        return;
    };
    let (s1, s2, s3, s4) = (
        sid("2026-10-26T10:00:00Z", 1),
        sid("2026-10-26T11:00:00Z", 2),
        sid("2026-10-26T12:00:00Z", 3),
        sid("2026-10-26T13:00:00Z", 4),
    );
    let rows = vec![
        // s1: one pageview, nothing else: a bounce.
        fx.ev(1, "2026-10-26T10:00:00Z", cookie(&s1)),
        // s2: one pageview and 12 s engaged: engaged, not a bounce.
        fx.ev(2, "2026-10-26T11:00:00Z", cookie(&s2)),
        fx.ev(3, "2026-10-26T11:00:30Z", |e| {
            e.session_id = s2.clone();
            pageleave(e, 12_000);
        }),
        // s3: two pageviews: engaged.
        fx.ev(4, "2026-10-26T12:00:00Z", |e| {
            e.session_id = s3.clone();
            e.path = "/pricing".into();
        }),
        fx.ev(5, "2026-10-26T12:01:00Z", |e| {
            e.session_id = s3.clone();
            e.path = "/docs".into();
        }),
        // s4: one pageview and 5 s engaged: a bounce.
        fx.ev(6, "2026-10-26T13:00:00Z", cookie(&s4)),
        fx.ev(7, "2026-10-26T13:00:06Z", |e| {
            e.session_id = s4.clone();
            pageleave(e, 5_000);
        }),
    ];
    // Every row twice: the edge delivers at least once.
    fx.put(&rows).await;
    fx.put(&rows).await;
    assert_eq!(fx.w.events().await, 7);

    let report = fx.run().await;
    assert!(report.chunks >= 1);
    let sessions = fx.sessions().await;
    let key = |s: &str| sessions.iter().find(|r| r.session_key == s).unwrap();
    assert_eq!(sessions.len(), 4);

    let a = key(&s1);
    assert_eq!(
        (a.pageviews, a.events, a.is_bounce, a.is_engaged),
        (1, 1, 1, 0)
    );
    assert_eq!(a.engaged_ms, 0);
    assert_eq!(a.channel, "Direct");
    assert_eq!(a.id_mode, "cookie");
    assert_eq!(a.key_date, DAY);
    assert_eq!(a.start, ms("2026-10-26T10:00:00Z"));

    let b = key(&s2);
    assert_eq!(
        (b.pageviews, b.events, b.is_bounce, b.is_engaged),
        (1, 2, 0, 1)
    );
    assert_eq!(b.engaged_ms, 12_000);
    assert_eq!(b.end, ms("2026-10-26T11:00:30Z"));

    let c = key(&s3);
    assert_eq!((c.pageviews, c.is_bounce, c.is_engaged), (2, 0, 1));
    assert_eq!(
        (c.entry_path.as_str(), c.exit_path.as_str()),
        ("/pricing", "/docs")
    );

    let d = key(&s4);
    assert_eq!((d.pageviews, d.is_bounce, d.is_engaged), (1, 1, 0));
    assert_eq!(d.engaged_ms, 5_000);

    // company_id and goals stay empty until CC5 and DT5; the rules version is stored.
    assert_eq!(
        fx.count(
            "SELECT count() FROM `{db}`.sessions FINAL
              WHERE company_id IS NULL AND empty(goals) AND channel_rules_version = 1"
        )
        .await,
        4
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_late_earlier_event_updates_the_same_row_with_a_higher_version() {
    let Some(fx) = Fx::new("sessions_late", "UTC").await else {
        return;
    };
    let session = sid("2026-10-26T09:50:00Z", 9);
    fx.put(&[fx.ev(1, "2026-10-26T10:00:00Z", cookie(&session))])
        .await;
    fx.run().await;
    let first = fx.sessions().await;
    assert_eq!(first.len(), 1);
    assert_eq!(
        (first[0].pageviews, first[0].start),
        (1, ms("2026-10-26T10:00:00Z"))
    );

    // The browser was offline: an earlier event of the same session arrives later.
    fx.put(&[fx.ev(2, "2026-10-26T09:50:00Z", |e| {
        e.session_id = session.clone();
        e.path = "/landing".into();
    })])
    .await;
    fx.run().await;
    let second = fx.sessions().await;
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].session_key, session);
    assert_eq!(second[0].key_date, first[0].key_date);
    assert_eq!(
        (
            second[0].pageviews,
            second[0].start,
            second[0].entry_path.as_str()
        ),
        (2, ms("2026-10-26T09:50:00Z"), "/landing")
    );
    assert!(second[0].version > first[0].version);
    assert_eq!(
        fx.count("SELECT count() FROM `{db}`.sessions WHERE session_key != ''")
            .await,
        2,
        "two versions of one key, one visible"
    );
    fx.w.cleanup().await;
}

// -- cookieless sessions ------------------------------------------------------------------------

#[tokio::test]
async fn cookieless_sessions_split_at_idle_midnight_and_campaign() {
    let Some(fx) = Fx::new("sessions_cookieless", "Asia/Tokyo").await else {
        return;
    };
    let rows = vec![
        // Idle: 29 minutes keeps the session, 31 minutes ends it.
        fx.ev(1, "2026-10-26T10:00:00Z", cookieless(101, "/idle")),
        fx.ev(2, "2026-10-26T10:29:00Z", cookieless(101, "/idle2")),
        fx.ev(3, "2026-10-26T11:00:00Z", cookieless(101, "/idle3")),
        // Midnight in Tokyo is 15:00 UTC: 10 minutes apart, two sessions.
        fx.ev(4, "2026-10-26T14:50:00Z", cookieless(102, "/mid1")),
        fx.ev(5, "2026-10-26T14:55:00Z", cookieless(102, "/mid2")),
        fx.ev(6, "2026-10-26T15:05:00Z", cookieless(102, "/mid3")),
        // UTC midnight is 09:00 in Tokyo: no split.
        fx.ev(7, "2026-10-25T23:50:00Z", cookieless(103, "/utc1")),
        fx.ev(8, "2026-10-26T00:05:00Z", cookieless(103, "/utc2")),
        // A new campaign starts a new session; a page without UTMs does not.
        fx.ev(9, "2026-10-26T10:00:00Z", |e| {
            cookieless(104, "/camp1")(e);
            e.utm_source = "newsletter".into();
            e.utm_campaign = "launch".into();
        }),
        fx.ev(10, "2026-10-26T10:05:00Z", cookieless(104, "/camp2")),
        fx.ev(11, "2026-10-26T10:10:00Z", |e| {
            cookieless(104, "/camp3")(e);
            e.utm_source = "newsletter".into();
            e.utm_campaign = "winter".into();
        }),
        // A click ID change is a campaign change too.
        fx.ev(12, "2026-10-26T10:00:00Z", |e| {
            cookieless(105, "/click1")(e);
            e.click_id_type = "gclid".into();
            e.click_id = "gc-1".into();
        }),
        fx.ev(13, "2026-10-26T10:03:00Z", |e| {
            cookieless(105, "/click2")(e);
            e.click_id_type = "gclid".into();
            e.click_id = "gc-2".into();
        }),
    ];
    fx.put(&rows).await;
    fx.put(&rows).await;
    fx.run().await;

    let sessions = fx.sessions().await;
    let shape: Vec<(String, u32)> = sessions
        .iter()
        .map(|s| (s.entry_path.clone(), s.events))
        .collect();
    let find = |entry: &str| shape.iter().find(|(p, _)| p == entry).cloned();
    assert_eq!(find("/idle"), Some(("/idle".into(), 2)));
    assert_eq!(find("/idle3"), Some(("/idle3".into(), 1)));
    assert_eq!(find("/mid1"), Some(("/mid1".into(), 2)));
    assert_eq!(find("/mid3"), Some(("/mid3".into(), 1)));
    assert_eq!(find("/utc1"), Some(("/utc1".into(), 2)));
    assert_eq!(find("/camp1"), Some(("/camp1".into(), 2)));
    assert_eq!(find("/camp3"), Some(("/camp3".into(), 1)));
    assert_eq!(find("/click1"), Some(("/click1".into(), 1)));
    assert_eq!(find("/click2"), Some(("/click2".into(), 1)));
    assert_eq!(sessions.len(), 9, "{shape:?}");
    assert!(sessions.iter().all(|s| s.id_mode == "cookieless"));
    // The key is a hash, not the visitor hash; keys differ between a visitor's sessions.
    let keys: std::collections::BTreeSet<_> = sessions.iter().map(|s| &s.session_key).collect();
    assert_eq!(keys.len(), 9);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_late_event_that_changes_a_cookieless_key_deletes_the_superseded_key() {
    let Some(fx) = Fx::new("sessions_superseded", "UTC").await else {
        return;
    };
    fx.put(&[fx.ev(1, "2026-10-26T10:30:00Z", cookieless(201, "/late"))])
        .await;
    fx.run().await;
    let before = fx.sessions().await;
    assert_eq!(before.len(), 1);
    let old_key = before[0].session_key.clone();

    // 20 minutes earlier, so the same session starts earlier and its key changes.
    fx.put(&[fx.ev(2, "2026-10-26T10:10:00Z", cookieless(201, "/early"))])
        .await;
    fx.run().await;
    let after = fx.sessions().await;
    assert_eq!(after.len(), 1, "{after:?}");
    assert_ne!(after[0].session_key, old_key);
    assert_eq!(
        (after[0].events, after[0].entry_path.as_str()),
        (2, "/early")
    );
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM `{{db}}`.sessions WHERE session_key = '{old_key}' AND is_deleted = 1"
        ))
        .await,
        1
    );
    // The same key date for the live row and its tombstone, so they meet in one partition.
    assert_eq!(
        fx.count(&format!(
            "SELECT uniqExact(key_date) FROM `{{db}}`.sessions WHERE session_key = '{old_key}'"
        ))
        .await,
        1
    );
    fx.w.cleanup().await;
}

// -- channels -----------------------------------------------------------------------------------

#[tokio::test]
async fn sessions_get_their_channel_from_the_default_rules() {
    let Some(fx) = Fx::new("sessions_channels", "UTC").await else {
        return;
    };
    type Case = (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    );
    // (medium, click id type, referrer domain, referrer class, expected channel)
    let cases: [Case; 14] = [
        ("cpc", "", "", "", "Paid Search"),
        ("", "gclid", "g.example", "search", "Paid Search"),
        ("paid_social", "", "", "", "Paid Social"),
        ("", "fbclid", "", "", "Paid Social"),
        ("banner", "", "", "", "Display"),
        ("email", "", "", "", "Email"),
        ("", "", "mail.example", "email", "Email"),
        ("affiliate", "", "", "", "Affiliates"),
        ("", "", "chatgpt.com", "other", "AI Assistants"),
        ("", "", "search.example", "search", "Organic Search"),
        ("", "", "social.example", "social", "Organic Social"),
        ("", "", "blog.example", "other", "Referral"),
        ("", "", "", "", "Direct"),
        ("newsletter", "", "", "", "Other"),
    ];
    let mut rows = Vec::new();
    for (i, (medium, click, domain, class, _)) in cases.iter().enumerate() {
        let n = u64::try_from(i).unwrap();
        let session = sid("2026-10-26T10:00:00Z", 100 + n);
        rows.push(fx.ev(100 + u128::from(n), "2026-10-26T10:00:00Z", |e| {
            e.session_id = session;
            e.path = format!("/c{n}");
            e.utm_medium = (*medium).into();
            e.click_id_type = (*click).into();
            e.referrer_domain = (*domain).into();
            e.referrer_class = (*class).into();
        }));
    }
    fx.put(&rows).await;
    fx.run().await;
    let sessions = fx.sessions().await;
    assert_eq!(sessions.len(), cases.len());
    for (i, (_, _, _, _, want)) in cases.iter().enumerate() {
        let session = sessions
            .iter()
            .find(|s| s.entry_path == format!("/c{i}"))
            .unwrap();
        assert_eq!(&session.channel, want, "case {i}");
    }
    fx.w.cleanup().await;
}

// -- the nightly rebuild ------------------------------------------------------------------------

#[tokio::test]
async fn the_nightly_rebuild_is_idempotent_and_repairs_stale_cookieless_rows() {
    let Some(fx) = Fx::new("sessions_nightly", "UTC").await else {
        return;
    };
    let session = sid("2026-10-26T10:00:00Z", 1);
    fx.put(&[
        fx.ev(1, "2026-10-26T10:00:00Z", cookie(&session)),
        fx.ev(2, "2026-10-26T10:01:00Z", cookie(&session)),
        fx.ev(3, "2026-10-26T12:00:00Z", cookieless(301, "/a")),
        fx.ev(4, "2026-10-26T12:10:00Z", cookieless(301, "/b")),
    ])
    .await;
    fx.run().await;
    let incremental = fx.sessions().await;
    assert_eq!(incremental.len(), 2);

    // A live cookieless row the events do not produce (a key that went stale).
    fx.w.handle
        .execute(&format!(
            "INSERT INTO `{}`.sessions (property_id, namespace, session_key, key_date, id_mode, start, `end`, version, is_deleted)
             VALUES ({}, 'acme.example', 'stale-key', '2026-10-26', 'cookieless',
                     '2026-10-26 13:00:00', '2026-10-26 13:05:00', 1, 0)",
            fx.w.db, fx.property
        ))
        .await
        .unwrap();
    assert_eq!(fx.sessions().await.len(), 3);

    let first = fx.nightly().await;
    assert_eq!(first.chunks, 1);
    let after_first = fx.sessions().await;
    assert_eq!(after_first.len(), 2, "the stale key is deleted");
    let content = |rows: &[Session]| rows.iter().map(Session::content).collect::<Vec<_>>();
    assert_eq!(content(&after_first), content(&incremental));

    fx.nightly().await;
    let after_second = fx.sessions().await;
    assert_eq!(content(&after_second), content(&after_first));
    assert!(after_second[0].version > after_first[0].version);
    fx.w.cleanup().await;
}

// -- no rollups (D6) ---------------------------------------------------------------------------

/// D6 (2026-12-01, ADR-0065): the overview reads raw events, so neither the 5-minute run nor the
/// nightly run writes `pageviews_daily` or `sessions_hourly`.
#[tokio::test]
async fn the_session_jobs_write_sessions_and_no_rollup_rows() {
    let Some(fx) = Fx::new("sessions_no_rollups", "Europe/Berlin").await else {
        return;
    };
    let (s1, s2) = (
        sid("2026-10-26T10:00:00Z", 1),
        sid("2026-10-25T22:30:00Z", 2),
    );
    let rows = vec![
        fx.ev(1, "2026-10-26T10:00:00Z", |e| {
            e.session_id = s1.clone();
            e.anonymous_id = "anon-1".into();
            e.person_id = uuid(901);
            e.path = "/pricing".into();
        }),
        fx.ev(2, "2026-10-26T10:01:00Z", |e| {
            e.session_id = s1.clone();
            e.anonymous_id = "anon-1".into();
            e.person_id = uuid(901);
            e.path = "/pricing".into();
        }),
        fx.ev(3, "2026-10-26T10:02:00Z", |e| {
            e.session_id = s1.clone();
            e.anonymous_id = "anon-1".into();
            e.person_id = uuid(901);
            e.path = "/docs".into();
        }),
        // 23:30 in Berlin on the 25th and 00:30 on the 26th: two reporting days.
        fx.ev(4, "2026-10-25T22:30:00Z", |e| {
            e.session_id = s2.clone();
            e.person_id = uuid(902);
            e.path = "/pricing".into();
        }),
        fx.ev(5, "2026-10-25T23:30:00Z", |e| {
            e.session_id = s2.clone();
            e.person_id = uuid(902);
            e.path = "/pricing".into();
        }),
    ];
    fx.put(&rows).await;
    let report = fx.run().await;
    assert!(report.chunks > 0);
    assert_eq!(report.rollup_days, 0);
    assert_eq!(fx.sessions().await.len(), 2);

    let nightly = fx.nightly().await;
    assert_eq!(nightly.rollup_days, 0);
    for table in ["pageviews_daily", "sessions_hourly"] {
        assert_eq!(
            fx.count(&format!("SELECT count() FROM `{{db}}`.{table}"))
                .await,
            0,
            "{table} is no longer written"
        );
    }
    fx.w.cleanup().await;
}
