//! Web statistics, session aggregates, the live feed and funnel drop-off lists (plan DT4 B3, D8,
//! D10, D12, D15): the compiled SQL on a small hand-checked dataset whose numbers are pinned.
//! Sessions rows are inserted directly (DT3b's job is not used). Needs
//! `WRAPT_TEST_CLICKHOUSE_*`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::needless_pass_by_value
)]

use crate::fixture;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics::compile::funnel::{
    DropoffRow, DropoffTotalRow, FunnelInput, FunnelRow, compile_funnel_with, shape_dropoff,
    shape_funnel,
};
use wrapt_analytics::compile::web::{
    LiveInput, LiveSqlRow, SessionsInput, SessionsSqlRow, WebDimEventRow, WebDimSessionRow,
    WebEventRow, WebInput, WebRows, WebSessionRow, compile_live, compile_sessions,
    compile_web_stats, shape_live, shape_sessions, shape_web_stats,
};
use wrapt_analytics::compile::{Dbs, exec_rows};
use wrapt_analytics_api::{
    FunnelQuery, LiveQuery, SessionsQuery, WebStatsPoint, WebStatsQuery, WebStatsRow,
};
use wrapt_core::Timestamp;

use fixture::{BASE_MS, Consent, DAY_MS, Env, Ev, Fixture, NS_TOUCAN, PROP_TOUCAN, Person, pid};

const HOUR: i64 = 3_600_000;
const MIN: i64 = 60_000;
const TO: &str = "2026-08-06T00:00:00Z";
const FROM: &str = "2026-08-03T00:00:00Z";

fn at(day: i64, hour: i64, minute: i64) -> i64 {
    BASE_MS + day * DAY_MS + hour * HOUR + minute * MIN
}

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn empty_fixture(events: Vec<Ev>, persons: Vec<Person>) -> Fixture {
    Fixture {
        events,
        persons,
        accounts: Vec::new(),
        members: Vec::new(),
        links: Vec::new(),
        overrides: Vec::new(),
        company_links: Vec::new(),
        companies: Vec::new(),
        data_through_ms: at(10, 0, 0),
    }
}

struct World {
    env: Env,
    dbs: Dbs,
}

fn ids() -> (Vec<u16>, std::collections::BTreeMap<String, u16>) {
    (
        vec![PROP_TOUCAN],
        [("web".to_owned(), PROP_TOUCAN)].into_iter().collect(),
    )
}

/// One event of the dataset.
struct Pv {
    n: u128,
    event: &'static str,
    ts: i64,
    anon: &'static str,
    person: Uuid,
    path: &'static str,
    country: &'static str,
    device: &'static str,
    cookieless_hash: u64,
    session: &'static str,
    tweak: fn(&mut Ev),
}

fn pv(n: u128, ts: i64, anon: &'static str, path: &'static str) -> Pv {
    Pv {
        n,
        event: "$pageview",
        ts,
        anon,
        person: Uuid::nil(),
        path,
        country: "DE",
        device: "desktop",
        cookieless_hash: 0,
        session: "",
        tweak: |_| {},
    }
}

fn event_of(p: &Pv) -> Ev {
    let mut e = Env::bare_event(p.n, NS_TOUCAN, PROP_TOUCAN, p.event, p.ts);
    e.anonymous_id = p.anon.to_owned();
    e.person_id = p.person;
    e.path = p.path.to_owned();
    e.country = p.country.to_owned();
    e.device_type = p.device.to_owned();
    e.session_id = p.session.to_owned();
    e.source_web = true;
    if p.cookieless_hash != 0 {
        e.cookieless = true;
        e.visitor_hash = p.cookieless_hash;
    }
    (p.tweak)(&mut e);
    e
}

/// The pageview events of the dataset (see the module comment of each number below).
fn dataset() -> Vec<Ev> {
    let mut list = vec![
        // Visitor a1 (cookie): two pageviews on day 0, one on day 1.
        Pv {
            session: "s1",
            ..pv(1, at(0, 10, 0), "a1", "/pricing")
        },
        Pv {
            session: "s1",
            ..pv(2, at(0, 10, 5), "a1", "/docs")
        },
        Pv {
            session: "s2",
            ..pv(3, at(1, 9, 0), "a1", "/pricing")
        },
        // Visitor a2 (cookie), US, mobile.
        Pv {
            session: "s3",
            country: "US",
            device: "mobile",
            ..pv(4, at(0, 11, 0), "a2", "/pricing")
        },
        // A cookie-less visitor (hash 777) on two days: one daily key each.
        Pv {
            cookieless_hash: 777,
            person: pid(701),
            ..pv(5, at(0, 12, 0), "", "/docs")
        },
        Pv {
            cookieless_hash: 777,
            person: pid(702),
            ..pv(6, at(1, 12, 0), "", "/docs")
        },
        // An identified person without a cookie (server side).
        Pv {
            person: pid(9),
            ..pv(7, at(1, 15, 0), "", "/docs")
        },
        // `exempt` consent counts in aggregate reports.
        Pv {
            tweak: |e| e.consent = Consent::Exempt,
            ..pv(8, at(0, 13, 0), "a7", "/pricing")
        },
        // A click is not a pageview.
        Pv {
            event: "click",
            ..pv(9, at(0, 10, 10), "a1", "/pricing")
        },
        // Out: a bot, internal traffic, staging, denied consent, outside the range, another
        // property.
        Pv {
            tweak: |e| e.is_bot = true,
            ..pv(20, at(0, 10, 30), "a3", "/pricing")
        },
        Pv {
            tweak: |e| e.is_internal = true,
            ..pv(21, at(0, 10, 31), "a4", "/pricing")
        },
        Pv {
            tweak: |e| e.environment = "staging".to_owned(),
            ..pv(22, at(0, 10, 32), "a5", "/pricing")
        },
        Pv {
            tweak: |e| e.consent = Consent::Denied,
            ..pv(23, at(0, 10, 33), "a6", "/pricing")
        },
        Pv {
            ..pv(24, at(3, 10, 0), "a1", "/pricing")
        },
        Pv {
            tweak: |e| e.property_id = 99,
            ..pv(25, at(0, 10, 34), "a8", "/pricing")
        },
    ]
    .iter()
    .map(event_of)
    .collect::<Vec<_>>();
    // The same event twice (the same uuid): counted once.
    list.push(list[0].clone());
    list
}

struct Session {
    key: &'static str,
    start: i64,
    millis: i64,
    anon: &'static str,
    person: Uuid,
    cookieless_hash: u64,
    id_mode: &'static str,
    pageviews: u16,
    engaged_ms: u32,
    bounce: u8,
    engaged: u8,
    entry: &'static str,
    referrer: &'static str,
    channel: &'static str,
    country: &'static str,
    device: &'static str,
    consent: &'static str,
    goals: &'static [&'static str],
    bot: u8,
    internal: u8,
    version: u64,
    deleted: u8,
    property: u16,
}

fn session(key: &'static str, start: i64) -> Session {
    Session {
        key,
        start,
        millis: 3_000,
        anon: "",
        person: Uuid::nil(),
        cookieless_hash: 0,
        id_mode: "cookie",
        pageviews: 1,
        engaged_ms: 0,
        bounce: 0,
        engaged: 0,
        entry: "/docs",
        referrer: "",
        channel: "direct",
        country: "DE",
        device: "desktop",
        consent: "granted",
        goals: &[],
        bot: 0,
        internal: 0,
        version: 1,
        deleted: 0,
        property: PROP_TOUCAN,
    }
}

/// The sessions rows. Totals per UTC day (in range): day 0 has s1, s3, s4, s7; day 1 has s2,
/// s5, s6.
fn sessions() -> Vec<Session> {
    vec![
        Session {
            millis: 300_000,
            anon: "a1",
            pageviews: 2,
            engaged_ms: 30_000,
            engaged: 1,
            entry: "/pricing",
            referrer: "google.example",
            channel: "organic_search",
            goals: &["signup", "trial"],
            ..session("s1", at(0, 10, 0))
        },
        // An older version of s2 is replaced by this one (FINAL).
        Session {
            anon: "a1",
            engaged_ms: 99_999,
            entry: "/pricing",
            version: 1,
            ..session("s2", at(1, 9, 0))
        },
        Session {
            anon: "a1",
            engaged_ms: 3_000,
            bounce: 1,
            entry: "/pricing",
            version: 2,
            ..session("s2", at(1, 9, 0))
        },
        Session {
            millis: 2_000,
            anon: "a2",
            engaged_ms: 2_000,
            bounce: 1,
            entry: "/pricing",
            referrer: "ads.example",
            channel: "paid_search",
            country: "US",
            device: "mobile",
            goals: &["signup"],
            ..session("s3", at(0, 11, 0))
        },
        // Cookie-less sessions: the key is the hash of the visitor hash and the first event time.
        Session {
            millis: 12_000,
            cookieless_hash: 777,
            person: pid(701),
            id_mode: "cookieless",
            engaged_ms: 12_000,
            engaged: 1,
            ..session("", at(0, 12, 0))
        },
        Session {
            millis: 1_000,
            cookieless_hash: 777,
            person: pid(702),
            id_mode: "cookieless",
            engaged_ms: 1_000,
            bounce: 1,
            ..session("", at(1, 12, 0))
        },
        Session {
            millis: 15_000,
            person: pid(9),
            id_mode: "server",
            engaged_ms: 15_000,
            engaged: 1,
            consent: "not_required",
            ..session("s6", at(1, 15, 0))
        },
        Session {
            millis: 1_000,
            anon: "a7",
            engaged_ms: 1_000,
            bounce: 1,
            entry: "/pricing",
            referrer: "partner.example",
            channel: "referral",
            consent: "exempt",
            ..session("s7", at(0, 13, 0))
        },
        // Out: bot, internal, denied, deleted, outside the range, another property.
        Session {
            anon: "b1",
            bot: 1,
            goals: &["signup"],
            ..session("x1", at(0, 14, 0))
        },
        Session {
            anon: "b2",
            internal: 1,
            ..session("x2", at(0, 14, 1))
        },
        Session {
            anon: "b3",
            consent: "denied",
            ..session("x3", at(0, 14, 2))
        },
        Session {
            anon: "b4",
            version: 1,
            ..session("x4", at(0, 14, 3))
        },
        Session {
            anon: "b4",
            version: 2,
            deleted: 1,
            ..session("x4", at(0, 14, 3))
        },
        Session {
            anon: "b5",
            ..session("x5", at(3, 14, 0))
        },
        Session {
            anon: "b6",
            property: 99,
            ..session("x6", at(0, 14, 4))
        },
    ]
}

/// The sessions rows, and for each one a production event that belongs to it (the sessions table
/// carries no environment, so the reports keep a session only when a production event has its
/// key). The event is not a pageview, so the figures of the pageview-based reports stay as they
/// were.
async fn insert_sessions(env: &Env, rows: &[Session]) {
    let a = env.analytics();
    let mut markers = Vec::new();
    for (i, s) in rows.iter().enumerate() {
        let mut e = Env::bare_event(
            0x9000 + i as u128,
            NS_TOUCAN,
            s.property,
            "session_marker",
            s.start,
        );
        if s.cookieless_hash != 0 {
            e.cookieless = true;
            e.visitor_hash = s.cookieless_hash;
        } else {
            e.session_id = s.key.to_owned();
        }
        markers.push(e);
    }
    env.insert_events(&markers).await;
    for s in rows {
        let key = if s.cookieless_hash != 0 {
            format!(
                "toString(cityHash64(toUInt64({}), toInt64({})))",
                s.cookieless_hash, s.start
            )
        } else {
            format!("'{}'", s.key)
        };
        let sql = format!(
            "INSERT INTO {a}.sessions (property_id, namespace, session_key, key_date, person_id, \
             anonymous_id, id_mode, start, `end`, engaged_ms, pageviews, events, is_bounce, \
             is_engaged, entry_path, exit_path, referrer_domain, channel, country, device_type, \
             browser, os, consent_analytics, goals, is_bot, is_internal, version, is_deleted) \
             SELECT {prop}, '{ns}', {key}, toDate(fromUnixTimestamp64Milli({start}, 'UTC')), \
             '{person}', '{anon}', '{mode}', fromUnixTimestamp64Milli({start}, 'UTC'), \
             fromUnixTimestamp64Milli({end}, 'UTC'), {eng}, {pv}, {pv}, {bounce}, {engaged}, \
             '{entry}', '{entry}', '{referrer}', '{channel}', '{country}', '{device}', \
             'Firefox', 'Linux', '{consent}', [{goals}], {bot}, {internal}, {version}, {deleted}",
            prop = s.property,
            ns = NS_TOUCAN,
            start = s.start,
            end = s.start + s.millis,
            person = s.person,
            anon = s.anon,
            mode = s.id_mode,
            eng = s.engaged_ms,
            pv = s.pageviews,
            bounce = s.bounce,
            engaged = s.engaged,
            entry = s.entry,
            referrer = s.referrer,
            channel = s.channel,
            country = s.country,
            device = s.device,
            consent = s.consent,
            goals = s
                .goals
                .iter()
                .map(|g| format!("'{g}'"))
                .collect::<Vec<_>>()
                .join(", "),
            bot = s.bot,
            internal = s.internal,
            version = s.version,
            deleted = s.deleted,
        );
        env.handle.execute(&sql).await.unwrap();
    }
}

async fn world(name: &str, with_sessions: bool) -> Option<World> {
    let env = Env::new(name).await?;
    let dbs = env.compile_dbs();
    let fx = empty_fixture(dataset(), Vec::new());
    env.load(&fx).await;
    if with_sessions {
        insert_sessions(&env, &sessions()).await;
    }
    Some(World { env, dbs })
}

fn web_query(extra: Value) -> WebStatsQuery {
    let mut q = json!({"range": {"from": FROM, "to": TO}, "timezone": "UTC"});
    if let Value::Object(map) = extra {
        for (k, v) in map {
            q[k] = v;
        }
    }
    serde_json::from_value(q).unwrap()
}

struct Answer {
    series: Vec<WebStatsPoint>,
    top: Vec<(String, Vec<WebStatsRow>)>,
    estimate: bool,
    share: Option<f64>,
}

async fn web(w: &World, query: &WebStatsQuery) -> Result<Answer, wrapt_core::FieldError> {
    web_in(w, query, ts(FROM), ts(TO)).await
}

async fn web_in(
    w: &World,
    query: &WebStatsQuery,
    from: Timestamp,
    to: Timestamp,
) -> Result<Answer, wrapt_core::FieldError> {
    let (property_ids, property_slugs) = ids();
    let compiled = compile_web_stats(&WebInput {
        query,
        dbs: &w.dbs,
        namespace: NS_TOUCAN,
        property_ids,
        property_slugs,
        timezone: "UTC",
        from,
        to,
    })?;
    let h = &w.env.handle;
    let series_events: Vec<WebEventRow> = exec_rows(h, &compiled.series_events, &[]).await.unwrap();
    let series_sessions: Vec<WebSessionRow> =
        exec_rows(h, &compiled.series_sessions, &[]).await.unwrap();
    let mut tops = Vec::new();
    for top in &compiled.tops {
        let events: Vec<WebDimEventRow> = match &top.events {
            Some(c) => exec_rows(h, c, &[]).await.unwrap(),
            None => Vec::new(),
        };
        let sessions: Vec<WebDimSessionRow> = exec_rows(h, &top.sessions, &[]).await.unwrap();
        tops.push((events, sessions));
    }
    let shaped = shape_web_stats(
        &compiled.shape,
        &WebRows {
            series_events,
            series_sessions,
            tops,
        },
    );
    Ok(Answer {
        series: shaped.series,
        top: shaped
            .top
            .into_iter()
            .map(|t| (t.dimension, t.rows))
            .collect(),
        estimate: shaped.estimate,
        share: shaped.cookieless_share,
    })
}

fn point(a: &Answer, day: i64) -> &WebStatsPoint {
    let t = ts(FROM).as_jiff().as_millisecond() + day * DAY_MS;
    a.series
        .iter()
        .find(|p| p.t.as_jiff().as_millisecond() == t)
        .unwrap()
}

fn rows<'a>(a: &'a Answer, dimension: &str) -> &'a [WebStatsRow] {
    &a.top.iter().find(|(d, _)| d == dimension).unwrap().1
}

fn row(r: &[WebStatsRow], value: &str) -> WebStatsRow {
    r.iter().find(|r| r.value == value).cloned().unwrap()
}

fn close(a: Option<f64>, b: f64) -> bool {
    a.is_some_and(|a| (a - b).abs() < 1e-9)
}

// ---------------------------------------------------------------------------------------------
// web_stats.

#[tokio::test]
async fn web_stats_series_pins_visitors_sessions_pageviews_bounce_and_engaged_time() {
    let Some(w) = world("web_series", true).await else {
        return;
    };
    let a = web(&w, &web_query(json!({"grain": "day"}))).await.unwrap();
    assert_eq!(a.series.len(), 3);
    // Day 0: pageviews E1 E2 E4 E5 E8 (the click, the bot, the internal, the staging, the denied
    // and the other-property events are out; the duplicate counts once); visitors a1, a2, a7 and
    // one cookie-less key.
    let d0 = point(&a, 0);
    assert_eq!((d0.visitors, d0.pageviews, d0.sessions), (4, 5, 4));
    assert!(close(d0.bounce_rate, 0.5));
    assert!(close(d0.engaged_time_ms, 11_250.0));
    // Day 1: a1, one cookie-less key and the identified person; bounces s2 and s5 of s2 s5 s6.
    let d1 = point(&a, 1);
    assert_eq!((d1.visitors, d1.pageviews, d1.sessions), (3, 3, 3));
    assert!(close(d1.bounce_rate, 2.0 / 3.0));
    assert!(close(d1.engaged_time_ms, 19_000.0 / 3.0));
    // Day 2: nothing; the rates are null, the counts zero.
    let d2 = point(&a, 2);
    assert_eq!((d2.visitors, d2.pageviews, d2.sessions), (0, 0, 0));
    assert_eq!((d2.bounce_rate, d2.engaged_time_ms), (None, None));
    // Daily buckets are not an estimate.
    assert!(!a.estimate);
}

#[tokio::test]
async fn web_stats_multi_day_buckets_sum_daily_cookieless_keys_and_say_estimate() {
    let Some(w) = world("web_estimate", true).await else {
        return;
    };
    let a = web(&w, &web_query(json!({"grain": "week"}))).await.unwrap();
    assert_eq!(a.series.len(), 1);
    // a1, a2, a7, the person and two daily cookie-less keys.
    assert_eq!(a.series[0].visitors, 6);
    assert_eq!(a.series[0].sessions, 7);
    assert!(a.estimate);
    assert!(close(a.share, 2.0 / 6.0));
}

#[tokio::test]
async fn web_stats_top_lists_pin_channel_country_referrer_device_and_page() {
    let Some(w) = world("web_top", true).await else {
        return;
    };
    let a = web(&w, &web_query(json!({}))).await.unwrap();
    let dims: Vec<&str> = a.top.iter().map(|(d, _)| d.as_str()).collect();
    assert_eq!(dims, ["channel", "page", "country", "referrer", "device"]);

    // Channel: most visitors first, ties by value.
    let channel = rows(&a, "channel");
    let order: Vec<&str> = channel.iter().map(|r| r.value.as_str()).collect();
    assert_eq!(
        order,
        ["direct", "organic_search", "paid_search", "referral"]
    );
    let direct = row(channel, "direct");
    assert_eq!(
        (direct.visitors, direct.sessions, direct.pageviews),
        (4, 4, 4)
    );
    assert!(close(direct.bounce_rate, 0.5));
    assert!(close(direct.engaged_time_ms, 7_750.0));
    let organic = row(channel, "organic_search");
    assert_eq!(
        (organic.visitors, organic.sessions, organic.pageviews),
        (1, 1, 2)
    );
    assert!(close(organic.bounce_rate, 0.0));
    assert!(close(organic.engaged_time_ms, 30_000.0));
    let referral = row(channel, "referral");
    assert!(close(referral.bounce_rate, 1.0));

    // Page: pageview events by path; the session figures are of sessions that entered there.
    let page = rows(&a, "page");
    let order: Vec<&str> = page.iter().map(|r| r.value.as_str()).collect();
    assert_eq!(order, ["/docs", "/pricing"]);
    let docs = row(page, "/docs");
    assert_eq!((docs.visitors, docs.pageviews, docs.sessions), (4, 4, 3));
    assert!(close(docs.bounce_rate, 1.0 / 3.0));
    assert!(close(docs.engaged_time_ms, 28_000.0 / 3.0));
    let pricing = row(page, "/pricing");
    assert_eq!(
        (pricing.visitors, pricing.pageviews, pricing.sessions),
        (3, 4, 4)
    );
    assert!(close(pricing.bounce_rate, 0.75));
    assert!(close(pricing.engaged_time_ms, 9_000.0));

    // Country, referrer ("(none)" for none) and device.
    let country = rows(&a, "country");
    assert_eq!(
        (row(country, "DE").visitors, row(country, "DE").sessions),
        (5, 6)
    );
    assert_eq!(
        (row(country, "US").visitors, row(country, "US").sessions),
        (1, 1)
    );
    let referrer = rows(&a, "referrer");
    assert_eq!(row(referrer, "(none)").sessions, 4);
    assert_eq!(row(referrer, "google.example").sessions, 1);
    let device = rows(&a, "device");
    assert_eq!(row(device, "desktop").sessions, 6);
    assert_eq!(row(device, "mobile").sessions, 1);
}

#[tokio::test]
async fn web_stats_top_limits_the_rows_and_dimensions_pick_the_lists() {
    let Some(w) = world("web_top_n", true).await else {
        return;
    };
    let a = web(
        &w,
        &web_query(json!({"top": 2, "dimensions": ["channel", "device"]})),
    )
    .await
    .unwrap();
    let dims: Vec<&str> = a.top.iter().map(|(d, _)| d.as_str()).collect();
    assert_eq!(dims, ["channel", "device"]);
    assert_eq!(rows(&a, "channel").len(), 2);
}

#[tokio::test]
async fn web_stats_filters_apply_to_events_and_sessions() {
    let Some(w) = world("web_filter", true).await else {
        return;
    };
    let a = web(
        &w,
        &web_query(json!({
            "grain": "week",
            "filters": [{"field": "country", "op": "eq", "value": "US"}],
        })),
    )
    .await
    .unwrap();
    assert_eq!(
        (
            a.series[0].visitors,
            a.series[0].pageviews,
            a.series[0].sessions
        ),
        (1, 1, 1)
    );
}

#[tokio::test]
async fn web_stats_include_internal_opts_in_to_internal_traffic() {
    let Some(w) = world("web_internal", true).await else {
        return;
    };
    let a = web(
        &w,
        &web_query(json!({"grain": "week", "include_internal": true})),
    )
    .await
    .unwrap();
    // The internal pageview (a4) and the internal session (x2) are in.
    assert_eq!(a.series[0].pageviews, 9);
    assert_eq!(a.series[0].sessions, 8);
}

#[tokio::test]
async fn an_empty_sessions_table_gives_zeros_and_no_error() {
    let Some(w) = world("web_empty", false).await else {
        return;
    };
    let a = web(&w, &web_query(json!({"grain": "day"}))).await.unwrap();
    let d0 = point(&a, 0);
    assert_eq!((d0.visitors, d0.pageviews, d0.sessions), (4, 5, 0));
    assert_eq!((d0.bounce_rate, d0.engaged_time_ms), (None, None));
    let channel = rows(&a, "channel");
    assert!(channel.is_empty());
    // Pages still come from the pageview events.
    assert_eq!(rows(&a, "page").len(), 2);
    let (property_ids, property_slugs) = ids();
    let query: SessionsQuery =
        serde_json::from_value(json!({"range": {"from": FROM, "to": TO}, "dimension": "channel"}))
            .unwrap();
    let c = compile_sessions(&SessionsInput {
        query: &query,
        dbs: &w.dbs,
        namespace: NS_TOUCAN,
        property_ids,
        property_slugs,
        from: ts(FROM),
        to: ts(TO),
    })
    .unwrap();
    let got: Vec<SessionsSqlRow> = exec_rows(&w.env.handle, &c.compiled, &[]).await.unwrap();
    assert!(shape_sessions(&got).is_empty());
}

#[tokio::test]
async fn web_stats_validation_errors_name_their_pointers() {
    let Some(w) = world("web_invalid", false).await else {
        return;
    };
    let bad = |extra: Value| async { web(&w, &web_query(extra)).await.err().unwrap() };
    let e = bad(json!({"dimensions": ["channel", "planet"]})).await;
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/dimensions/1", "unknown_dimension")
    );
    let e = bad(json!({"top": 101})).await;
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/top", "invalid_limit")
    );
    let e = bad(json!({"top": 0})).await;
    assert_eq!(e.code.as_str(), "invalid_limit");
    let e = bad(json!({"filters": [{"field": "path", "op": "eq", "value": "/x"}]})).await;
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/filters/0/field", "unsupported_filter")
    );
    let e = bad(json!({"dimensions": []})).await;
    assert_eq!(e.pointer.as_str(), "/dimensions");
}

// ---------------------------------------------------------------------------------------------
// sessions.

async fn sessions_by(
    w: &World,
    dimension: &str,
    extra: Value,
) -> Vec<wrapt_analytics_api::SessionsRow> {
    let mut q = json!({"range": {"from": FROM, "to": TO}, "dimension": dimension});
    if let Value::Object(map) = extra {
        for (k, v) in map {
            q[k] = v;
        }
    }
    let query: SessionsQuery = serde_json::from_value(q).unwrap();
    let (property_ids, property_slugs) = ids();
    let c = compile_sessions(&SessionsInput {
        query: &query,
        dbs: &w.dbs,
        namespace: NS_TOUCAN,
        property_ids,
        property_slugs,
        from: ts(FROM),
        to: ts(TO),
    })
    .unwrap();
    let got: Vec<SessionsSqlRow> = exec_rows(&w.env.handle, &c.compiled, &[]).await.unwrap();
    shape_sessions(&got)
}

#[tokio::test]
async fn sessions_aggregate_by_dimension_with_pinned_rates() {
    let Some(w) = world("web_sessions", true).await else {
        return;
    };
    let by_channel = sessions_by(&w, "channel", json!({})).await;
    let order: Vec<&str> = by_channel.iter().map(|r| r.value.as_str()).collect();
    assert_eq!(
        order,
        ["direct", "organic_search", "paid_search", "referral"]
    );
    let direct = &by_channel[0];
    assert_eq!((direct.sessions, direct.pageviews), (4, 4));
    assert!(close(direct.bounce_rate, 0.5));
    assert!(close(direct.engaged_rate, 0.5));
    assert!(close(direct.avg_duration_ms, 7_750.0));
    assert!(close(direct.engaged_time_ms, 7_750.0));

    let by_page = sessions_by(&w, "page", json!({"limit": 1})).await;
    assert_eq!(by_page.len(), 1);
    assert_eq!(
        (by_page[0].value.as_str(), by_page[0].sessions),
        ("/pricing", 4)
    );

    let by_referrer = sessions_by(&w, "referrer", json!({})).await;
    assert_eq!(by_referrer[0].value, "(none)");
    assert_eq!(by_referrer[0].sessions, 4);

    // Version 1 of s2 (99999 engaged ms) was replaced; the deleted session is gone.
    let by_country = sessions_by(&w, "country", json!({})).await;
    assert_eq!(by_country.iter().map(|r| r.sessions).sum::<u64>(), 7);
}

#[tokio::test]
async fn sessions_validation_errors() {
    let Some(w) = world("web_sessions_invalid", false).await else {
        return;
    };
    let (property_ids, property_slugs) = ids();
    let run = |q: Value| {
        let query: SessionsQuery = serde_json::from_value(q).unwrap();
        compile_sessions(&SessionsInput {
            query: &query,
            dbs: &w.dbs,
            namespace: NS_TOUCAN,
            property_ids: property_ids.clone(),
            property_slugs: property_slugs.clone(),
            from: ts(FROM),
            to: ts(TO),
        })
        .err()
        .unwrap()
    };
    let e = run(json!({"range": {"from": FROM, "to": TO}, "dimension": "planet"}));
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/dimension", "unknown_dimension")
    );
    let e = run(json!({"range": {"from": FROM, "to": TO}, "dimension": "channel", "limit": 1001}));
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/limit", "invalid_limit")
    );
}

// ---------------------------------------------------------------------------------------------
// live.

async fn live(
    w: &World,
    extra: Value,
    with_ids: bool,
) -> (Vec<wrapt_analytics_api::LiveEvent>, Option<String>, String) {
    let query: LiveQuery = serde_json::from_value(extra).unwrap();
    let (property_ids, property_slugs) = ids();
    let c = compile_live(&LiveInput {
        query: &query,
        dbs: &w.dbs,
        namespace: NS_TOUCAN,
        property_ids,
        property_slugs,
        from: ts(FROM),
        to: ts(TO),
        with_ids,
    })
    .unwrap();
    let got: Vec<LiveSqlRow> = exec_rows(&w.env.handle, &c, &[]).await.unwrap();
    let (events, cursor) = shape_live(&got, with_ids, query.after.as_deref());
    (events, cursor, c.sql)
}

#[tokio::test]
async fn live_returns_the_latest_events_after_a_cursor() {
    let Some(w) = world("web_live", false).await else {
        return;
    };
    let (events, cursor, _) = live(&w, json!({"limit": 3}), true).await;
    let names: Vec<(&str, i64)> = events
        .iter()
        .map(|e| (e.path.as_str(), e.timestamp.as_jiff().as_millisecond()))
        .collect();
    // E7 (day 1 15:00), E6 (day 1 12:00), E3 (day 1 09:00).
    assert_eq!(
        names,
        [
            ("/docs", at(1, 15, 0)),
            ("/docs", at(1, 12, 0)),
            ("/pricing", at(1, 9, 0))
        ]
    );
    let cursor = cursor.unwrap();
    // Nothing is newer than the newest.
    let (none, same, _) = live(&w, json!({"after": cursor}), true).await;
    assert!(none.is_empty());
    assert_eq!(same.as_deref(), Some(cursor.as_str()));

    // After E4 (day 0, 11:00): the latest three of the five newer events.
    let e4 = Env::bare_event(4, NS_TOUCAN, PROP_TOUCAN, "$pageview", at(0, 11, 0));
    let after = format!("{}:{}", at(0, 11, 0), e4.uuid);
    let (events, _, _) = live(&w, json!({"after": after, "limit": 3}), true).await;
    assert_eq!(
        events
            .iter()
            .map(|e| e.timestamp.as_jiff().as_millisecond())
            .collect::<Vec<_>>(),
        [at(1, 15, 0), at(1, 12, 0), at(1, 9, 0)]
    );
    let (events, _, _) = live(&w, json!({"after": after}), true).await;
    assert_eq!(events.len(), 5);
    // Default exclusions: no bot, internal, staging, denied; exempt stays; the click is a row.
    let (all, _, _) = live(&w, json!({"limit": 100}), true).await;
    assert_eq!(all.len(), 9);
    assert!(all.iter().any(|e| e.event == "click"));
}

#[tokio::test]
async fn live_ids_exist_only_for_callers_with_the_pii_class() {
    let Some(w) = world("web_live_pii", false).await else {
        return;
    };
    let (with, _, sql_with) = live(&w, json!({"limit": 100}), true).await;
    let a1 = with.iter().find(|e| e.visitor_id.as_deref() == Some("a1"));
    assert!(a1.is_some());
    assert!(with.iter().any(|e| e.person_id.is_some()));
    assert!(sql_with.contains("anonymous_id"));

    let (without, _, sql_without) = live(&w, json!({"limit": 100}), false).await;
    assert_eq!(without.len(), with.len());
    assert!(without.iter().all(|e| e.visitor_id.is_none()
        && e.person_id.is_none()
        && e.user_id.is_none()
        && e.account_id.is_none()));
    // The statement does not even read the columns: empty literals stand in for them.
    for alias in ["visitor_id", "person_id", "user_id", "account_id"] {
        assert!(sql_without.contains(&format!("'' AS {alias}")), "{alias}");
    }
    assert!(!sql_without.contains("anonymous_id"));
    assert!(!sql_without.contains("toString(person_id)"));
    assert!(!sql_without.contains("account_id AS"));
    // The JSON has no id keys at all.
    let json = serde_json::to_value(&without[0]).unwrap();
    for key in ["visitor_id", "person_id", "user_id", "account_id"] {
        assert!(json.get(key).is_none(), "{key}");
    }
}

#[tokio::test]
async fn live_validation_errors() {
    let Some(w) = world("web_live_invalid", false).await else {
        return;
    };
    let (property_ids, property_slugs) = ids();
    let run = |q: Value| {
        let query: LiveQuery = serde_json::from_value(q).unwrap();
        compile_live(&LiveInput {
            query: &query,
            dbs: &w.dbs,
            namespace: NS_TOUCAN,
            property_ids: property_ids.clone(),
            property_slugs: property_slugs.clone(),
            from: ts(FROM),
            to: ts(TO),
            with_ids: false,
        })
        .err()
        .unwrap()
    };
    let e = run(json!({"limit": 101}));
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/limit", "invalid_limit")
    );
    let e = run(json!({"limit": 0}));
    assert_eq!(e.code.as_str(), "invalid_limit");
    let e = run(json!({"after": "yesterday"}));
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/after", "invalid_cursor")
    );
}

// ---------------------------------------------------------------------------------------------
// Funnel drop-offs.

fn funnel_events() -> (Vec<Ev>, Vec<Person>) {
    let mut events = Vec::new();
    let mut n = 100_u128;
    let mut add = |account: &str, person: u128, name: &str, minute: i64| {
        n += 1;
        let mut e = Env::bare_event(n, NS_TOUCAN, PROP_TOUCAN, name, at(0, 9, minute));
        e.account_id = account.to_owned();
        e.person_id = pid(person);
        e.source_web = false;
        events.push(e);
    };
    // Accounts: acc-1 reaches pay; acc-2 and acc-4 stop at activate; acc-3 at signup.
    for (account, person, steps) in [
        ("acc-1", 1_u128, 3),
        ("acc-2", 2, 2),
        ("acc-3", 3, 1),
        ("acc-4", 4, 2),
    ] {
        for (i, name) in ["signup", "activate", "pay"].iter().take(steps).enumerate() {
            add(account, person, name, i64::try_from(i).unwrap() * 5);
        }
    }
    let persons = (1..=4_u128)
        .map(|p| Person {
            namespace: NS_TOUCAN.to_owned(),
            id: pid(p),
            user_id: format!("usr-{p}"),
            first_touch_channel: "direct".to_owned(),
            email_domain: "example.test".to_owned(),
            deleted: false,
        })
        .collect();
    (events, persons)
}

async fn dropoff_world(name: &str) -> Option<World> {
    let env = Env::new(name).await?;
    let dbs = env.compile_dbs();
    let (events, persons) = funnel_events();
    env.load(&empty_fixture(events, persons)).await;
    Some(World { env, dbs })
}

fn funnel_query(unit: &str, order: &str, dropoff: Value) -> FunnelQuery {
    serde_json::from_value(json!({
        "steps": [{"event": "signup"}, {"event": "activate"}, {"event": "pay"}],
        "window": "1d", "unit": unit, "order": order,
        "range": {"from": FROM, "to": TO},
        "dropoff": dropoff,
    }))
    .unwrap()
}

async fn dropoff(
    w: &World,
    query: &FunnelQuery,
    pii: bool,
) -> Result<wrapt_analytics_api::Dropoff, wrapt_core::FieldError> {
    let (property_ids, property_slugs) = ids();
    let compiled = compile_funnel_with(
        &FunnelInput {
            query,
            dbs: &w.dbs,
            namespace: NS_TOUCAN,
            property_ids,
            property_slugs,
            from: ts(FROM),
            to: ts(TO),
        },
        pii,
    )?;
    let d = compiled.dropoff.as_ref().unwrap();
    let units: Vec<DropoffRow> = match &d.units {
        Some(c) => exec_rows(&w.env.handle, c, &[]).await.unwrap(),
        None => Vec::new(),
    };
    let total: Vec<DropoffTotalRow> = exec_rows(&w.env.handle, &d.total, &[]).await.unwrap();
    // The funnel itself still answers.
    let funnel_rows: Vec<FunnelRow> = exec_rows(&w.env.handle, &compiled.compiled, &[])
        .await
        .unwrap();
    let shaped = shape_funnel(&compiled.shape, &funnel_rows);
    assert_eq!(
        shaped[0].steps.iter().map(|s| s.count).collect::<Vec<_>>(),
        [4, 3, 1]
    );
    Ok(shape_dropoff(d, &units, &total))
}

#[tokio::test]
async fn dropoff_lists_account_units_that_reached_a_step_and_went_no_further() {
    let Some(w) = dropoff_world("web_dropoff_acc").await else {
        return;
    };
    for order in ["ordered", "strict", "any_order"] {
        let q = funnel_query("account", order, json!({"step": 2}));
        let d = dropoff(&w, &q, false).await.unwrap();
        assert_eq!((d.step, d.total), (2, 2), "{order}");
        let units: Vec<&str> = d.units.iter().map(|u| u.unit.as_str()).collect();
        assert_eq!(units, ["acc-2", "acc-4"], "{order}");
        assert!(d.units.iter().all(|u| u.user_id.is_none()));

        let q = funnel_query("account", order, json!({"step": 1}));
        let d = dropoff(&w, &q, false).await.unwrap();
        assert_eq!(
            d.units.iter().map(|u| u.unit.as_str()).collect::<Vec<_>>(),
            ["acc-3"],
            "{order}"
        );
    }
    // The limit cuts the list, not the total.
    let q = funnel_query("account", "ordered", json!({"step": 2, "limit": 1}));
    let d = dropoff(&w, &q, false).await.unwrap();
    assert_eq!((d.total, d.units.len()), (2, 1));
}

#[tokio::test]
async fn dropoff_user_ids_need_the_pii_class() {
    let Some(w) = dropoff_world("web_dropoff_user").await else {
        return;
    };
    let q = funnel_query("user", "ordered", json!({"step": 2}));
    let with = dropoff(&w, &q, true).await.unwrap();
    assert_eq!(with.total, 2);
    let users: Vec<Option<&str>> = with.units.iter().map(|u| u.user_id.as_deref()).collect();
    assert_eq!(users, [Some("usr-2"), Some("usr-4")]);

    let without = dropoff(&w, &q, false).await.unwrap();
    assert_eq!(without.total, 2);
    assert!(without.units.is_empty());

    // The statement that lists ids is not even compiled without the class.
    let (property_ids, property_slugs) = ids();
    let compiled = compile_funnel_with(
        &FunnelInput {
            query: &q,
            dbs: &w.dbs,
            namespace: NS_TOUCAN,
            property_ids,
            property_slugs,
            from: ts(FROM),
            to: ts(TO),
        },
        false,
    )
    .unwrap();
    assert!(compiled.dropoff.unwrap().units.is_none());
}

#[tokio::test]
async fn dropoff_validation_errors() {
    let Some(w) = dropoff_world("web_dropoff_invalid").await else {
        return;
    };
    let (property_ids, property_slugs) = ids();
    let run = |q: FunnelQuery| {
        compile_funnel_with(
            &FunnelInput {
                query: &q,
                dbs: &w.dbs,
                namespace: NS_TOUCAN,
                property_ids: property_ids.clone(),
                property_slugs: property_slugs.clone(),
                from: ts(FROM),
                to: ts(TO),
            },
            true,
        )
        .err()
        .unwrap()
    };
    let e = run(funnel_query(
        "account",
        "ordered",
        json!({"step": 1, "limit": 101}),
    ));
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/dropoff/limit", "invalid_limit")
    );
    let e = run(funnel_query(
        "account",
        "ordered",
        json!({"step": 1, "limit": 0}),
    ));
    assert_eq!(e.code.as_str(), "invalid_limit");
    // Steps are 1 to the number of steps minus one: step 3 of 3 has no next step.
    let e = run(funnel_query("account", "ordered", json!({"step": 3})));
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/dropoff/step", "invalid_step")
    );
    let e = run(funnel_query("account", "ordered", json!({"step": 0})));
    assert_eq!(e.code.as_str(), "invalid_step");
}

// ---------------------------------------------------------------------------------------------
// DT5 D12 additions (DT4b B3): goals, consent_analytics, include_bots, minute ranges.

async fn sessions_try(
    w: &World,
    q: Value,
) -> Result<Vec<wrapt_analytics_api::SessionsRow>, wrapt_core::FieldError> {
    let mut q = q;
    q["range"] = json!({"from": FROM, "to": TO});
    let query: SessionsQuery = serde_json::from_value(q).unwrap();
    let (property_ids, property_slugs) = ids();
    let c = compile_sessions(&SessionsInput {
        query: &query,
        dbs: &w.dbs,
        namespace: NS_TOUCAN,
        property_ids,
        property_slugs,
        from: ts(FROM),
        to: ts(TO),
    })?;
    let got: Vec<SessionsSqlRow> = exec_rows(&w.env.handle, &c.compiled, &[]).await.unwrap();
    Ok(shape_sessions(&got))
}

fn counts(rows: &[wrapt_analytics_api::SessionsRow]) -> Vec<(String, u64)> {
    rows.iter().map(|r| (r.value.clone(), r.sessions)).collect()
}

#[tokio::test]
async fn goals_break_down_sessions_once_per_goal_and_filter_by_membership() {
    let Some(w) = world("web_goals", true).await else {
        return;
    };
    // s1 has signup and trial, s3 has signup: a session with several goals counts once per goal;
    // a session without goals is in no row. The bot session (signup) is out by default.
    let by_goal = sessions_try(&w, json!({"dimension": "goals"}))
        .await
        .unwrap();
    assert_eq!(
        counts(&by_goal),
        [("signup".to_owned(), 2), ("trial".to_owned(), 1)]
    );
    assert_eq!(by_goal[0].pageviews, 3);
    // `goals contains <slug>` is array membership (has), not a substring test.
    let with_trial = sessions_try(
        &w,
        json!({"dimension": "channel",
               "filters": [{"field": "goals", "op": "contains", "value": "trial"}]}),
    )
    .await
    .unwrap();
    assert_eq!(counts(&with_trial), [("organic_search".to_owned(), 1)]);
    let substring = sessions_try(
        &w,
        json!({"dimension": "channel",
               "filters": [{"field": "goals", "op": "contains", "value": "tri"}]}),
    )
    .await
    .unwrap();
    assert!(substring.is_empty());
    let without = sessions_try(
        &w,
        json!({"dimension": "channel",
               "filters": [{"field": "goals", "op": "not_contains", "value": "signup"}]}),
    )
    .await
    .unwrap();
    assert_eq!(without.iter().map(|r| r.sessions).sum::<u64>(), 5);
    // Other operators and values are refused at the filter's pointer.
    let e = sessions_try(
        &w,
        json!({"dimension": "channel",
               "filters": [{"field": "goals", "op": "starts_with", "value": "si"}]}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/filters/0/op", "invalid_value")
    );
}

#[tokio::test]
async fn web_stats_breaks_down_by_goal_and_refuses_a_goal_filter() {
    let Some(w) = world("web_goals_stats", true).await else {
        return;
    };
    let a = web(&w, &web_query(json!({"dimensions": ["goals"]})))
        .await
        .unwrap();
    let goals = rows(&a, "goals");
    assert_eq!(
        (
            goals[0].value.as_str(),
            goals[0].visitors,
            goals[0].sessions
        ),
        ("signup", 2, 2)
    );
    assert_eq!((goals[1].value.as_str(), goals[1].sessions), ("trial", 1));
    // The page and visitor figures come from pageview events, which carry no goals.
    let e = web(
        &w,
        &web_query(json!({"filters": [{"field": "goals", "op": "contains", "value": "trial"}]})),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/filters/0/field", "unsupported_filter")
    );
}

#[tokio::test]
async fn consent_analytics_breaks_down_the_aggregate_traffic_without_denied() {
    let Some(w) = world("web_consent", true).await else {
        return;
    };
    let by = sessions_try(&w, json!({"dimension": "consent_analytics"}))
        .await
        .unwrap();
    // 5 granted, 1 exempt (s7), 1 not_required (s6); the denied session x3 never appears.
    assert_eq!(
        counts(&by),
        [
            ("granted".to_owned(), 5),
            ("exempt".to_owned(), 1),
            ("not_required".to_owned(), 1)
        ]
    );
    let a = web(&w, &web_query(json!({"dimensions": ["consent_analytics"]})))
        .await
        .unwrap();
    let list = rows(&a, "consent_analytics");
    assert_eq!(list.len(), 3);
    assert_eq!(row(list, "granted").sessions, 5);
    assert_eq!(row(list, "not_required").sessions, 1);
}

#[tokio::test]
async fn include_bots_is_off_by_default_and_adds_the_bot_share_when_on() {
    let Some(w) = world("web_bots", true).await else {
        return;
    };
    let off = web(&w, &web_query(json!({"grain": "week"}))).await.unwrap();
    assert_eq!((off.series[0].pageviews, off.series[0].sessions), (8, 7));
    let on = web(
        &w,
        &web_query(json!({"grain": "week", "include_bots": true})),
    )
    .await
    .unwrap();
    // The bot pageview (a3) and the bot session (x1) are in.
    assert_eq!((on.series[0].pageviews, on.series[0].sessions), (9, 8));
    let share = web(
        &w,
        &web_query(json!({"dimensions": ["is_bot"], "include_bots": true})),
    )
    .await
    .unwrap();
    let list = rows(&share, "is_bot");
    assert_eq!(row(list, "human").sessions, 7);
    assert_eq!(row(list, "bot").sessions, 1);
    // The same on the sessions kind.
    let by = sessions_try(&w, json!({"dimension": "is_bot", "include_bots": true}))
        .await
        .unwrap();
    assert_eq!(
        counts(&by),
        [("human".to_owned(), 7), ("bot".to_owned(), 1)]
    );
    let all = sessions_try(&w, json!({"dimension": "country", "include_bots": true}))
        .await
        .unwrap();
    assert_eq!(all.iter().map(|r| r.sessions).sum::<u64>(), 8);
    // The bot split of a query that excludes bots is meaningless: refused, with its pointer.
    let e = web(&w, &web_query(json!({"dimensions": ["is_bot"]})))
        .await
        .err()
        .unwrap();
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/dimensions/0", "requires_include_bots")
    );
    let e = sessions_try(&w, json!({"dimension": "is_bot"}))
        .await
        .unwrap_err();
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/dimension", "requires_include_bots")
    );
}

#[tokio::test]
async fn minute_bounded_ranges_count_unique_visitors_with_the_visitor_key() {
    use wrapt_analytics::compile::resolve_range;
    use wrapt_analytics::compile::trend::{
        BreakdownInput, BreakdownSqlRow, TrendInput, TrendRow, compile_breakdown, compile_trend,
    };
    use wrapt_analytics_api::{BreakdownQuery, TimeRange, TrendQuery};

    let Some(w) = world("web_minutes", true).await else {
        return;
    };
    // `{last: 5m}` resolves to five whole minutes ending at the floored minute.
    let range: TimeRange = serde_json::from_value(json!({"last": "5m"})).unwrap();
    let now = Timestamp::from(jiff::Timestamp::from_millisecond(at(0, 10, 6) + 30_000).unwrap());
    let (from, to) = resolve_range(&range, now, "/range").unwrap();
    assert_eq!(
        (
            from.as_jiff().as_millisecond(),
            to.as_jiff().as_millisecond()
        ),
        (at(0, 10, 1), at(0, 10, 6))
    );
    // Day 0 10:00 to 10:06 holds a1's pageviews at 10:00 and 10:05, a click and nothing else.
    let (from, to) = (
        Timestamp::from(jiff::Timestamp::from_millisecond(at(0, 10, 1)).unwrap()),
        Timestamp::from(jiff::Timestamp::from_millisecond(at(0, 10, 6)).unwrap()),
    );
    let a = web_in(&w, &web_query(json!({"grain": "hour"})), from, to)
        .await
        .unwrap();
    assert_eq!(a.series.len(), 1);
    assert_eq!((a.series[0].visitors, a.series[0].pageviews), (1, 1));
    // The broader window sees the cookie-less visitor and a2 too: 10:00 to 11:30.
    let (from, to) = (
        Timestamp::from(jiff::Timestamp::from_millisecond(at(0, 10, 0)).unwrap()),
        Timestamp::from(jiff::Timestamp::from_millisecond(at(0, 11, 30)).unwrap()),
    );
    let a = web_in(&w, &web_query(json!({"grain": "hour"})), from, to)
        .await
        .unwrap();
    assert_eq!(a.series.iter().map(|p| p.visitors).sum::<u64>(), 2);

    // A breakdown (no grain bucket) of unique visitors over the same minutes.
    let q: BreakdownQuery = serde_json::from_value(json!({
        "measure": {"id": "A", "event": "$pageview",
                    "measure": {"type": "unique", "unit": "visitor"}},
        "fields": ["event"],
        "range": {"last": "5m"},
    }))
    .unwrap();
    let (property_ids, property_slugs) = ids();
    let c = compile_breakdown(&BreakdownInput {
        query: &q,
        dbs: &w.dbs,
        namespace: NS_TOUCAN,
        property_ids: property_ids.clone(),
        property_slugs: property_slugs.clone(),
        from: Timestamp::from(jiff::Timestamp::from_millisecond(at(0, 10, 1)).unwrap()),
        to: Timestamp::from(jiff::Timestamp::from_millisecond(at(0, 10, 6)).unwrap()),
    })
    .unwrap();
    let got: Vec<BreakdownSqlRow> = exec_rows(&w.env.handle, &c.compiled, &[]).await.unwrap();
    assert_eq!(got.len(), 1);
    assert!((got[0].value - 1.0).abs() < 1e-9);

    // A trend over unit visitor with an hour bucket.
    let t: TrendQuery = serde_json::from_value(json!({
        "series": [{"id": "A", "event": "$pageview",
                    "measure": {"type": "unique", "unit": "visitor"}}],
        "range": {"last": "5m"},
        "grain": "hour",
        "timezone": "UTC",
    }))
    .unwrap();
    let c = compile_trend(&TrendInput {
        query: &t,
        dbs: &w.dbs,
        namespace: NS_TOUCAN,
        property_ids,
        property_slugs,
        timezone: "UTC",
        from: Timestamp::from(jiff::Timestamp::from_millisecond(at(0, 10, 1)).unwrap()),
        to: Timestamp::from(jiff::Timestamp::from_millisecond(at(0, 10, 6)).unwrap()),
    })
    .unwrap();
    let rows: Vec<TrendRow> = exec_rows(&w.env.handle, &c.compiled, &[]).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!((rows[0].numerator - 1.0).abs() < 1e-9);
}
