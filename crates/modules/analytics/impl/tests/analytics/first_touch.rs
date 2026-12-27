//! Touches of a person (WEB-FR-33; DT5b first touch, DT5c D2 last non-direct touch): the fields of
//! the person's earliest session and of its latest non-direct session, over the anonymous ids
//! that resolve to the person, counting only sessions with consent `not_required` or `granted`.
//! Needs
//! `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::fixture;

use uuid::Uuid;
use wrapt_analytics::{refresh_for_sessions, refresh_persons};

use fixture::{BASE_MS, DAY_MS, Env, NS_TOUCAN};

const USER: u128 = 0x7001;
const ANON: u128 = 0x7002;
const LONELY: u128 = 0x7003;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0000 + n)
}

async fn run(env: &Env, sql: &str) {
    env.handle.execute(sql).await.unwrap();
}

async fn person(env: &Env, n: u128, version: u64) {
    let a = env.analytics();
    run(
        env,
        &format!(
            "INSERT INTO {a}.persons (namespace, person_id, user_id, properties, email_domain, \
             email_sha256, email_hmac, first_seen, first_touch_channel, first_touch_source, \
             first_touch_campaign, version, is_deleted) VALUES ('{NS_TOUCAN}', '{}', 'user-{n}', \
             '{{}}', 'mail.example', repeat('0', 64), repeat('0', 64), \
             fromUnixTimestamp64Milli({BASE_MS}), '', '', '', {version}, 0)",
            id(n)
        ),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn session(
    env: &Env,
    key: &str,
    owner: u128,
    day: i64,
    channel: &str,
    source: &str,
    campaign: &str,
    version: u64,
) {
    let a = env.analytics();
    run(
        env,
        &format!(
            "INSERT INTO {a}.sessions (property_id, namespace, session_key, key_date, person_id, \
             anonymous_id, id_mode, start, `end`, utm_source, utm_campaign, channel, consent_analytics, \
             version, is_deleted) SELECT 1, '{NS_TOUCAN}', '{key}', toDate(fromUnixTimestamp64Milli({ms}, 'UTC')), \
             '{}', 'anon', 'cookie', fromUnixTimestamp64Milli({ms}, 'UTC'), \
             fromUnixTimestamp64Milli({ms}, 'UTC'), '{source}', '{campaign}', '{channel}', 'granted', {version}, 0",
            id(owner),
            ms = BASE_MS + day * DAY_MS,
        ),
    )
    .await;
}

async fn override_link(env: &Env, old: u128, new: u128, version: u64) {
    let a = env.analytics();
    run(
        env,
        &format!(
            "INSERT INTO {a}.person_overrides (old_person_id, person_id, version, is_deleted) \
             VALUES ('{}', '{}', {version}, 0)",
            id(old),
            id(new)
        ),
    )
    .await;
}

async fn touch(env: &Env, n: u128) -> (String, String, String) {
    let a = env.analytics();
    let rows = env
        .handle
        .client()
        .query_raw(&format!(
            "SELECT concat(first_touch_channel, '|', first_touch_source, '|', first_touch_campaign) \
               FROM {a}.persons FINAL WHERE person_id = '{}'",
            id(n)
        ))
        .fetch_all::<String>()
        .await
        .unwrap();
    let text = rows.first().cloned().unwrap();
    let mut parts = text.split('|').map(str::to_owned);
    (
        parts.next().unwrap(),
        parts.next().unwrap(),
        parts.next().unwrap(),
    )
}

fn triple(a: &str, b: &str, c: &str) -> (String, String, String) {
    (a.to_owned(), b.to_owned(), c.to_owned())
}

#[tokio::test]
async fn the_earliest_session_wins_and_a_person_without_sessions_stays_empty() {
    let Some(env) = Env::new("first_touch_earliest").await else {
        return;
    };
    person(&env, USER, 5).await;
    person(&env, LONELY, 6).await;
    // Written out of order: the later session first.
    session(&env, "late", USER, 9, "Email", "mail.example", "spring", 10).await;
    session(
        &env,
        "early",
        USER,
        3,
        "Paid Search",
        "g.example",
        "launch",
        10,
    )
    .await;
    // A bot session before both does not count.
    run(
        &env,
        &format!(
            "INSERT INTO {a}.sessions (property_id, namespace, session_key, key_date, person_id, \
             start, `end`, channel, utm_source, is_bot, consent_analytics, version, is_deleted) \
             SELECT 1, '{NS_TOUCAN}', 'bot', toDate(fromUnixTimestamp64Milli({ms}, 'UTC')), '{}', \
             fromUnixTimestamp64Milli({ms}, 'UTC'), fromUnixTimestamp64Milli({ms}, 'UTC'), \
             'Referral', 'bot.example', 1, 'granted', 10, 0",
            id(USER),
            a = env.analytics(),
            ms = BASE_MS + DAY_MS,
        ),
    )
    .await;

    refresh_persons(&env.handle, &env.analytics(), &[id(USER), id(LONELY)])
        .await
        .unwrap();
    assert_eq!(
        touch(&env, USER).await,
        triple("Paid Search", "g.example", "launch")
    );
    assert_eq!(touch(&env, LONELY).await, triple("", "", ""));

    // A replay changes nothing: no new row for the person.
    refresh_persons(&env.handle, &env.analytics(), &[id(USER)])
        .await
        .unwrap();
    let count = env
        .handle
        .client()
        .query_raw(&format!(
            "SELECT count() FROM {}.persons WHERE person_id = '{}'",
            env.analytics(),
            id(USER)
        ))
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert_eq!(count, 2, "the original row and one refresh");
}

#[tokio::test]
async fn an_anonymous_session_before_identification_counts_after_the_merge() {
    let Some(env) = Env::new("first_touch_merge").await else {
        return;
    };
    person(&env, USER, 5).await;
    session(&env, "after-login", USER, 8, "Direct", "", "", 10).await;
    session(&env, "anon-visit", ANON, 2, "Organic Search", "", "", 10).await;

    // Before the link, the anonymous session belongs to another person.
    refresh_persons(&env.handle, &env.analytics(), &[id(USER)])
        .await
        .unwrap();
    assert_eq!(touch(&env, USER).await, triple("Direct", "", ""));

    // The identity push writes the override, then re-derives.
    override_link(&env, ANON, USER, 7).await;
    refresh_persons(&env.handle, &env.analytics(), &[id(USER)])
        .await
        .unwrap();
    assert_eq!(touch(&env, USER).await, triple("Organic Search", "", ""));
}

#[tokio::test]
async fn a_session_rewrite_re_derives_through_the_sessions_version() {
    let Some(env) = Env::new("first_touch_rewrite").await else {
        return;
    };
    person(&env, USER, 5).await;
    override_link(&env, ANON, USER, 7).await;
    session(&env, "s1", ANON, 2, "Organic Search", "", "", 10).await;
    refresh_for_sessions(&env.handle, &env.analytics(), 1, 10)
        .await
        .unwrap();
    assert_eq!(touch(&env, USER).await, triple("Organic Search", "", ""));

    // The session job rewrites the session with new rules (a newer version): the person follows.
    session(&env, "s1", ANON, 2, "Paid Social", "fb.example", "q4", 20).await;
    refresh_for_sessions(&env.handle, &env.analytics(), 1, 20)
        .await
        .unwrap();
    assert_eq!(
        touch(&env, USER).await,
        triple("Paid Social", "fb.example", "q4")
    );
}

// -- last non-direct touch and the rest of the first touch (DT5c D2) -----------------------------

/// A session with every attribution field and an explicit consent.
struct Full<'a> {
    key: &'a str,
    owner: u128,
    day: i64,
    channel: &'a str,
    source: &'a str,
    medium: &'a str,
    campaign: &'a str,
    landing: &'a str,
    click_id_type: &'a str,
    consent: &'a str,
    version: u64,
}

impl<'a> Full<'a> {
    fn new(key: &'a str, owner: u128, day: i64, channel: &'a str) -> Self {
        Self {
            key,
            owner,
            day,
            channel,
            source: "",
            medium: "",
            campaign: "",
            landing: "/",
            click_id_type: "",
            consent: "granted",
            version: 10,
        }
    }

    async fn put(&self, env: &Env) {
        let a = env.analytics();
        run(
            env,
            &format!(
                "INSERT INTO {a}.sessions (property_id, namespace, session_key, key_date, person_id, \
                 anonymous_id, id_mode, start, `end`, utm_source, utm_medium, utm_campaign, entry_path, \
                 click_id_type, channel, consent_analytics, version, is_deleted) \
                 SELECT 1, '{NS_TOUCAN}', '{}', toDate(fromUnixTimestamp64Milli({ms}, 'UTC')), '{}', \
                 'anon', 'cookie', fromUnixTimestamp64Milli({ms}, 'UTC'), fromUnixTimestamp64Milli({ms}, 'UTC'), \
                 '{}', '{}', '{}', '{}', '{}', '{}', '{}', {}, 0",
                self.key,
                id(self.owner),
                self.source,
                self.medium,
                self.campaign,
                self.landing,
                self.click_id_type,
                self.channel,
                self.consent,
                self.version,
                ms = BASE_MS + self.day * DAY_MS,
            ),
        )
        .await;
    }
}

/// `first_channel|first_medium|first_landing|first_cit|first_at_day` and the same for the last,
/// where a NULL time is `-` and a time is the day offset from the base.
async fn touches(env: &Env, n: u128) -> (String, String) {
    let a = env.analytics();
    let day = |col: &str| {
        format!(
            "ifNull(toString(intDiv(toUnixTimestamp64Milli({col}) - {BASE_MS}, {DAY_MS})), '-')"
        )
    };
    let rows = env
        .handle
        .client()
        .query_raw(&format!(
            "SELECT concat(first_touch_channel, '|', first_touch_source, '|', first_touch_medium, '|', \
                    first_touch_campaign, '|', first_touch_landing, '|', first_touch_click_id_type, '|', {}), \
                    concat(last_touch_channel, '|', last_touch_source, '|', last_touch_medium, '|', \
                    last_touch_campaign, '|', last_touch_landing, '|', last_touch_click_id_type, '|', {}) \
               FROM {a}.persons FINAL WHERE person_id = '{}'",
            day("first_touch_at"),
            day("last_touch_at"),
            id(n)
        ))
        .fetch_all::<(String, String)>()
        .await
        .unwrap();
    rows.first().cloned().unwrap()
}

async fn refresh(env: &Env, n: u128) {
    refresh_persons(&env.handle, &env.analytics(), &[id(n)])
        .await
        .unwrap();
}

#[tokio::test]
async fn the_last_non_direct_touch_skips_a_later_direct_session() {
    let Some(env) = Env::new("touch_last_non_direct").await else {
        return;
    };
    person(&env, USER, 5).await;
    let mut paid = Full::new("paid", USER, 3, "Paid Search");
    paid.source = "g.example";
    paid.medium = "cpc";
    paid.campaign = "launch";
    paid.landing = "/pricing";
    paid.click_id_type = "gclid";
    paid.put(&env).await;
    Full::new("organic-earlier", USER, 1, "Organic Search")
        .put(&env)
        .await;
    Full::new("direct-later", USER, 9, "Direct").put(&env).await;
    refresh(&env, USER).await;
    let (first, last) = touches(&env, USER).await;
    // The first touch is the earliest session (day 1), whatever its channel.
    assert_eq!(first, "Organic Search||||/||1");
    assert_eq!(last, "Paid Search|g.example|cpc|launch|/pricing|gclid|3");
}

#[tokio::test]
async fn all_direct_gives_direct_with_empty_fields_and_the_latest_time() {
    let Some(env) = Env::new("touch_all_direct").await else {
        return;
    };
    person(&env, USER, 5).await;
    Full::new("d1", USER, 2, "Direct").put(&env).await;
    Full::new("d2", USER, 6, "Direct").put(&env).await;
    refresh(&env, USER).await;
    let (first, last) = touches(&env, USER).await;
    assert_eq!(first, "Direct||||/||2");
    assert_eq!(last, "Direct||||||6");
}

#[tokio::test]
async fn a_merged_earlier_paid_session_moves_the_first_touch_and_keeps_the_last_non_direct() {
    let Some(env) = Env::new("touch_merge").await else {
        return;
    };
    person(&env, USER, 5).await;
    Full::new("after-login", USER, 8, "Direct").put(&env).await;
    let mut mail = Full::new("mail", USER, 10, "Email");
    mail.source = "news.example";
    mail.medium = "email";
    mail.put(&env).await;
    let mut paid = Full::new("anon-paid", ANON, 2, "Paid Search");
    paid.source = "g.example";
    paid.medium = "cpc";
    paid.click_id_type = "gclid";
    paid.put(&env).await;

    refresh(&env, USER).await;
    let (first, last) = touches(&env, USER).await;
    assert_eq!(first, "Direct||||/||8");
    assert_eq!(last, "Email|news.example|email||/||10");

    // The identity push links the anonymous id: the paid visit is now the first touch, and the
    // last non-direct touch is still the later email session.
    override_link(&env, ANON, USER, 7).await;
    refresh(&env, USER).await;
    let (first, last) = touches(&env, USER).await;
    assert_eq!(first, "Paid Search|g.example|cpc||/|gclid|2");
    assert_eq!(last, "Email|news.example|email||/||10");
}

#[tokio::test]
async fn a_session_without_counted_consent_never_counts() {
    let Some(env) = Env::new("touch_consent").await else {
        return;
    };
    person(&env, USER, 5).await;
    person(&env, LONELY, 6).await;
    // USER: an exempt paid session first, then a not_required organic one.
    let mut exempt = Full::new("exempt", USER, 1, "Paid Search");
    exempt.consent = "exempt";
    exempt.put(&env).await;
    let mut denied = Full::new("denied", USER, 2, "Paid Social");
    denied.consent = "denied";
    denied.put(&env).await;
    let mut organic = Full::new("organic", USER, 5, "Organic Search");
    organic.consent = "not_required";
    organic.put(&env).await;
    // LONELY has only an exempt session.
    let mut only = Full::new("only-exempt", LONELY, 3, "Referral");
    only.consent = "exempt";
    only.put(&env).await;

    refresh_persons(&env.handle, &env.analytics(), &[id(USER), id(LONELY)])
        .await
        .unwrap();
    let (first, last) = touches(&env, USER).await;
    assert_eq!(first, "Organic Search||||/||5");
    assert_eq!(last, "Organic Search||||/||5");
    let (first, last) = touches(&env, LONELY).await;
    assert_eq!(
        first, "||||||-",
        "no counted session: empty values and NULL times"
    );
    assert_eq!(last, "||||||-");
}

#[tokio::test]
async fn a_replay_writes_nothing_and_a_changed_value_writes_once() {
    let Some(env) = Env::new("touch_replay").await else {
        return;
    };
    person(&env, USER, 5).await;
    let mut paid = Full::new("paid", USER, 3, "Paid Search");
    paid.source = "g.example";
    paid.put(&env).await;
    let rows = |env: &Env| {
        let a = env.analytics();
        let q = format!(
            "SELECT count() FROM {a}.persons WHERE person_id = '{}'",
            id(USER)
        );
        let handle = env.handle.clone();
        async move {
            handle
                .client()
                .query_raw(&q)
                .fetch_one::<u64>()
                .await
                .unwrap()
        }
    };
    refresh(&env, USER).await;
    assert_eq!(rows(&env).await, 2, "the original row and one refresh");
    refresh(&env, USER).await;
    refresh(&env, USER).await;
    assert_eq!(rows(&env).await, 2, "replays write nothing");

    // A later non-direct session changes only the last touch: one more row.
    let mut later = Full::new("later", USER, 7, "Email");
    later.source = "news.example";
    later.put(&env).await;
    refresh(&env, USER).await;
    assert_eq!(rows(&env).await, 3);
    let (first, last) = touches(&env, USER).await;
    assert_eq!(first, "Paid Search|g.example|||/||3");
    assert_eq!(last, "Email|news.example|||/||7");
}
