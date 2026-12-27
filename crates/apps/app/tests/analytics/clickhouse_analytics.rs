//! The analytics ClickHouse schema (DT2 plan T4): objects, the dedupe rule, the exposure view,
//! erasure, retention, identity resolution and the JSON-as-string insert path, against databases
//! the app's own schema spec migrated into a random prefix. Needs `WRAPT_TEST_CLICKHOUSE_*`
//! (the tests skip without it, and fail under `CI`) and `WRAPT_TEST_DATABASE_URL` (the app is
//! built on a template database; the ClickHouse side is migrated with the app's mapped spec).
//!
//! Fictional data only: `.example` hosts and invented UUIDs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use clickhouse::Row;
use serde::Serialize;
use uuid::Uuid;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::{Databases, run};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_testkit::TestDb;

/// A migrated test environment: prefixed databases, the handle and the names.
struct Env {
    _ch: TestClickHouse,
    handle: ClickHouse,
    dbs: Databases,
    _test: TestDb,
}

impl Env {
    /// Builds the app with the injected handle, then migrates the app's registered schema.
    async fn new(name: &str) -> Option<Self> {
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
        let test = TestDb::new().await.unwrap();
        let app = Box::pin(build_with(
            support::config(&test, &[]),
            ProcessRole::Server,
            Overrides {
                db: Some(support::app_pool(&test).await),
                clickhouse: Some(handle),
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        let handle = app
            .platform
            .clickhouse
            .clone()
            .expect("the injected handle");
        assert_eq!(app.clickhouse_schemas.len(), 3);
        for spec in &app.clickhouse_schemas {
            run(&handle, spec, handle.databases(), &ch.lock())
                .await
                .unwrap();
        }
        Some(Self {
            _ch: ch,
            handle,
            dbs,
            _test: test,
        })
    }

    fn a(&self) -> String {
        self.dbs.get("analytics").unwrap().to_owned()
    }

    fn d(&self) -> String {
        self.dbs.get("dim").unwrap().to_owned()
    }

    async fn exec(&self, sql: &str) {
        self.handle
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    async fn scalar<T>(&self, sql: &str) -> T
    where
        T: clickhouse::RowOwned + clickhouse::RowRead,
    {
        self.handle
            .client()
            .query_raw(sql)
            .fetch_one::<T>()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    async fn strings(&self, sql: &str) -> Vec<String> {
        self.handle
            .client()
            .query_raw(sql)
            .fetch_all::<String>()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    async fn insert_events(&self, rows: &[Event]) {
        // `insert_client` skips schema validation, which the type-hinted `properties` needs.
        let mut insert = self
            .handle
            .insert_client()
            .with_database(self.a())
            .insert::<Event>("events")
            .await
            .unwrap();
        for row in rows {
            insert.write(row).await.unwrap();
        }
        insert.end().await.unwrap();
    }
}

/// Every column of `analytics.events` without a default (the client refuses a row that leaves one
/// out). `_inserted_at` is filled by the server. `Enum8` columns are `i8`.
#[derive(Debug, Clone, Row, Serialize)]
struct Event {
    #[serde(with = "clickhouse::serde::uuid")]
    uuid: Uuid,
    property_id: u16,
    namespace: String,
    event: String,
    /// `DateTime64(3)`: milliseconds since the epoch.
    timestamp: i64,
    received_at: i64,
    #[serde(with = "clickhouse::serde::uuid")]
    batch_id: Uuid,
    /// 1 web, 2 app, 3 server, 4 cli, 5 import.
    source: i8,
    environment: String,
    anonymous_id: String,
    user_id: String,
    #[serde(with = "clickhouse::serde::uuid")]
    person_id: Uuid,
    account_id: String,
    session_id: String,
    visitor_hash: u64,
    /// 1 cookie, 2 cookieless, 3 server, 4 import.
    id_mode: i8,
    /// 0 unknown, 1 granted, 2 denied, 3 not_required, 4 exempt.
    consent_analytics: i8,
    consent_ad_storage: i8,
    consent_ad_user_data: i8,
    consent_ad_personalization: i8,
    host: String,
    path: String,
    url_query: String,
    referrer: String,
    referrer_domain: String,
    referrer_class: String,
    utm_source: String,
    utm_medium: String,
    utm_campaign: String,
    utm_term: String,
    utm_content: String,
    click_id_type: String,
    click_id: String,
    country: [u8; 2],
    region: String,
    city: String,
    asn: u32,
    browser: String,
    browser_version: String,
    os: String,
    device_type: String,
    screen_width: u16,
    locale: String,
    app_version: String,
    lib: String,
    lib_version: String,
    is_bot: u8,
    bot_reason: String,
    is_internal: u8,
    /// 1 planned, 2 unplanned, 3 violation.
    schema_status: i8,
    /// A JSON document as text (ADR-0060 "JSON as string").
    properties: String,
}

const GRANTED: i8 = 1;
const DENIED: i8 = 2;
const EXEMPT: i8 = 4;

fn now_ms() -> i64 {
    use wrapt_core::time::{Clock, SystemClock};
    SystemClock.now().as_jiff().as_millisecond()
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0000 + n)
}

fn event(n: u128, name: &str, person: Uuid, batch: Uuid) -> Event {
    Event {
        uuid: id(n),
        property_id: 7,
        namespace: "toucan".to_owned(),
        event: name.to_owned(),
        timestamp: now_ms(),
        received_at: now_ms(),
        batch_id: batch,
        source: 1,
        environment: "production".to_owned(),
        anonymous_id: format!("anon-{person}"),
        user_id: String::new(),
        person_id: person,
        account_id: String::new(),
        session_id: String::new(),
        visitor_hash: 0,
        id_mode: 1,
        consent_analytics: GRANTED,
        consent_ad_storage: 0,
        consent_ad_user_data: 0,
        consent_ad_personalization: 0,
        host: "www.example".to_owned(),
        path: "/pricing".to_owned(),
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
        country: *b"ZZ",
        region: String::new(),
        city: String::new(),
        asn: 0,
        browser: "Firefox".to_owned(),
        browser_version: "140".to_owned(),
        os: "Linux".to_owned(),
        device_type: "desktop".to_owned(),
        screen_width: 1440,
        locale: "en".to_owned(),
        app_version: String::new(),
        lib: "web-sdk".to_owned(),
        lib_version: "1.4.0".to_owned(),
        is_bot: 0,
        bot_reason: String::new(),
        is_internal: 0,
        schema_status: 1,
        properties: "{}".to_owned(),
    }
}

/// ADR-0061's `experiment_exposure` payload: numbers are JSON numbers, `handoff_mismatch` is a
/// boolean the view ignores.
fn exposure_properties(experiment: &str, unit: &str) -> String {
    format!(
        r#"{{"experiment_key":"{experiment}","experiment_id":"{}","phase":2,"variation_key":"treatment","variation_index":1,"unit_type":"visitor","unit_id":"{unit}","flag_key":"checkout_cta","hash_version":3,"sdk":"web-sdk","sdk_version":"1.4.0","source":"browser","handoff_mismatch":true}}"#,
        id(900)
    )
}

fn exposure(n: u128, person: Uuid, unit: &str) -> Event {
    Event {
        properties: exposure_properties("checkout-cta", unit),
        ..event(n, "experiment_exposure", person, id(500))
    }
}

#[tokio::test]
async fn t4_1_the_expected_objects_exist_and_every_dictionary_loads() {
    let Some(env) = Env::new("t4_1_objects").await else {
        return;
    };
    let (a, d) = (env.a(), env.d());
    for (db, expected) in [
        (
            &a,
            vec![
                ("account_members", "ReplacingMergeTree"),
                ("accounts", "ReplacingMergeTree"),
                ("consent_batches_mv", "MaterializedView"),
                ("consent_records", "MergeTree"),
                ("erased_subjects", "ReplacingMergeTree"),
                ("events", "ReplacingMergeTree"),
                ("experiment_exposures", "ReplacingMergeTree"),
                ("experiment_exposures_mv", "MaterializedView"),
                ("forward_context", "MergeTree"),
                ("identify_pii_queue", "MergeTree"),
                ("identity_links", "ReplacingMergeTree"),
                ("ingest_batches", "SummingMergeTree"),
                ("ingest_batches_mv", "MaterializedView"),
                ("ingest_counters", "SummingMergeTree"),
                ("ingest_side_batches", "SummingMergeTree"),
                ("metric_daily", "ReplacingMergeTree"),
                ("pageviews_daily", "MergeTree"),
                ("pageviews_daily_v", "View"),
                ("person_overrides", "ReplacingMergeTree"),
                ("persons", "ReplacingMergeTree"),
                ("pii_batches_mv", "MaterializedView"),
                ("schema_migrations", "ReplacingMergeTree"),
                ("sessions", "ReplacingMergeTree"),
                ("sessions_hourly", "MergeTree"),
                ("sessions_hourly_v", "View"),
                ("unit_account_v", "View"),
            ],
        ),
        (
            &d,
            vec![
                ("account_company", "ReplacingMergeTree"),
                ("company_domains", "ReplacingMergeTree"),
                ("company_domains_by_project", "ReplacingMergeTree"),
                ("company_redirects", "ReplacingMergeTree"),
                ("crm_companies", "ReplacingMergeTree"),
                ("crm_company_facets", "ReplacingMergeTree"),
                ("crm_company_firmographics", "ReplacingMergeTree"),
                ("directory_companies", "ReplacingMergeTree"),
                ("person_email", "ReplacingMergeTree"),
                ("property_project", "ReplacingMergeTree"),
            ],
        ),
    ] {
        let found = env
            .strings(&format!(
                "SELECT name || ' ' || engine FROM system.tables \
                 WHERE database = '{db}' AND engine != 'Dictionary' ORDER BY name"
            ))
            .await;
        let expected: Vec<String> = expected
            .into_iter()
            .map(|(name, engine)| format!("{name} {engine}"))
            .collect();
        assert_eq!(found, expected, "tables of {db}");
    }

    let dictionaries = env
        .strings(&format!(
            "SELECT database || '.' || name FROM system.dictionaries \
             WHERE database IN ('{a}', '{d}') ORDER BY 1"
        ))
        .await;
    let expected = vec![
        format!("{d}.account_company_dict"),
        format!("{d}.company_domains_by_project_dict"),
        format!("{d}.company_domains_dict"),
        format!("{d}.company_redirects_dict"),
        format!("{a}.erased_subjects_dict"),
        format!("{a}.person_account_dict"),
        format!("{a}.person_domain_dict"),
        format!("{a}.person_overrides_dict"),
        format!("{d}.property_project_dict"),
    ];
    let mut sorted = expected.clone();
    sorted.sort();
    assert_eq!(dictionaries, sorted);

    // A bare `SYSTEM RELOAD DICTIONARIES` leaves lazy dictionaries NOT_LOADED: reload by name.
    for dictionary in &expected {
        env.exec(&format!("SYSTEM RELOAD DICTIONARY {dictionary}"))
            .await;
        let (db, name) = dictionary.split_once('.').unwrap();
        let status = env
            .strings(&format!(
                "SELECT status || '|' || last_exception FROM system.dictionaries \
                 WHERE database = '{db}' AND name = '{name}'"
            ))
            .await;
        assert_eq!(status, ["LOADED|"], "{dictionary}");
    }
}

#[tokio::test]
async fn t4_2_the_dedupe_rule_keeps_one_row_per_uuid_and_batches_are_counted() {
    let Some(env) = Env::new("t4_2_dedupe").await else {
        return;
    };
    let a = env.a();
    let person = id(1);
    let (batch_one, batch_two) = (id(11), id(12));
    env.exec(&format!("SYSTEM STOP MERGES {a}.events")).await;

    env.insert_events(&[
        event(100, "page_view", person, batch_one),
        event(101, "page_view", person, batch_one),
    ])
    .await;
    // The same client uuid again in a later batch (a retry): a second part, later _inserted_at.
    tokio::time::sleep(Duration::from_millis(20)).await;
    env.insert_events(&[event(100, "page_view", person, batch_two)])
        .await;

    assert_eq!(
        env.scalar::<u64>(&format!("SELECT count() FROM {a}.events"))
            .await,
        3
    );
    assert_eq!(
        env.scalar::<u64>(&format!(
            "SELECT count() FROM (SELECT uuid FROM {a}.events ORDER BY _inserted_at DESC LIMIT 1 BY uuid)"
        ))
        .await,
        2,
        "LIMIT 1 BY uuid"
    );

    env.exec(&format!("SYSTEM START MERGES {a}.events")).await;
    env.exec(&format!("OPTIMIZE TABLE {a}.events FINAL")).await;
    assert_eq!(
        env.scalar::<u64>(&format!("SELECT count() FROM {a}.events"))
            .await,
        2,
        "after OPTIMIZE FINAL"
    );
    // The surviving copy of the duplicated uuid is the later batch.
    assert_eq!(
        env.scalar::<String>(&format!(
            "SELECT toString(batch_id) FROM {a}.events WHERE uuid = '{}'",
            id(100)
        ))
        .await,
        batch_two.to_string()
    );

    let batches = env
        .strings(&format!(
            "SELECT toString(batch_id) || ' ' || toString(sum(rows)) FROM {a}.ingest_batches \
             GROUP BY batch_id ORDER BY batch_id"
        ))
        .await;
    assert_eq!(
        batches,
        [format!("{batch_one} 2"), format!("{batch_two} 1")],
        "ingest_batches counts every received row, including the retry"
    );
}

#[tokio::test]
async fn t4_3_only_granted_non_bot_exposures_reach_experiment_exposures() {
    let Some(env) = Env::new("t4_3_exposure_mv").await else {
        return;
    };
    let a = env.a();
    let person = id(2);

    let granted = exposure(200, person, "visitor-a.example");
    let denied = Event {
        consent_analytics: DENIED,
        ..exposure(201, person, "visitor-b.example")
    };
    let exempt = Event {
        consent_analytics: EXEMPT,
        ..exposure(202, person, "visitor-c.example")
    };
    let bot = Event {
        is_bot: 1,
        ..exposure(203, person, "visitor-d.example")
    };
    let page_view = event(204, "page_view", person, id(500));
    env.insert_events(&[granted.clone(), denied, exempt, bot, page_view])
        .await;

    assert_eq!(
        env.scalar::<u64>(&format!("SELECT count() FROM {a}.experiment_exposures"))
            .await,
        1
    );
    let row = env
        .strings(&format!(
            "SELECT concat(namespace, '|', toString(property_id), '|', experiment_key, '|', \
               toString(experiment_id), '|', toString(phase), '|', variation_key, '|', \
               toString(variation_index), '|', unit_type, '|', unit_id, '|', toString(person_id), '|', \
               flag_key, '|', toString(hash_version), '|', sdk, '|', sdk_version, '|', source, '|', \
               toString(consent_analytics), '|', toString(uuid)) \
             FROM {a}.experiment_exposures"
        ))
        .await;
    assert_eq!(
        row,
        [format!(
            "toucan|7|checkout-cta|{}|2|treatment|1|visitor|visitor-a.example|{person}|checkout_cta|3|web-sdk|1.4.0|browser|granted|{}",
            id(900),
            granted.uuid
        )]
    );
}

#[tokio::test]
async fn t4_4_erased_subjects_are_not_copied_and_lightweight_delete_hides_their_events() {
    let Some(env) = Env::new("t4_4_erasure").await else {
        return;
    };
    let a = env.a();
    let (erased, kept) = (id(3), id(4));

    env.insert_events(&[
        event(300, "page_view", erased, id(500)),
        event(301, "page_view", kept, id(500)),
    ])
    .await;

    env.exec(&format!(
        "INSERT INTO {a}.erased_subjects (person_id, erased_at) VALUES ('{erased}', now())"
    ))
    .await;
    env.exec(&format!(
        "SYSTEM RELOAD DICTIONARY {a}.erased_subjects_dict"
    ))
    .await;

    env.insert_events(&[
        exposure(302, erased, "visitor-e.example"),
        exposure(303, kept, "visitor-f.example"),
    ])
    .await;
    let exposures = env
        .strings(&format!(
            "SELECT toString(person_id) FROM {a}.experiment_exposures"
        ))
        .await;
    assert_eq!(
        exposures,
        [kept.to_string()],
        "the erased person is not copied"
    );

    // ADR-0061: the lightweight delete is keyed on the sort-key prefix and the person.
    env.exec(&format!(
        "DELETE FROM {a}.events WHERE cityHash64(person_id) IN (cityHash64(toUUID('{erased}'))) \
         AND person_id IN ('{erased}')"
    ))
    .await;
    let remaining = env
        .strings(&format!(
            "SELECT DISTINCT toString(person_id) FROM {a}.events ORDER BY 1"
        ))
        .await;
    assert_eq!(remaining, [kept.to_string()]);
    assert_eq!(
        env.scalar::<u64>(&format!(
            "SELECT count() FROM {a}.events WHERE person_id = '{erased}'"
        ))
        .await,
        0
    );
}

#[tokio::test]
async fn t4_5_retention_clauses_are_part_of_the_table_definitions() {
    let Some(env) = Env::new("t4_5_ttl").await else {
        return;
    };
    let a = env.a();
    // `create_table_query` spells `INTERVAL n UNIT` as `toIntervalUnit(n)`.
    for (table, ttl, drop_parts) in [
        ("events", "toIntervalMonth(25)", true),
        ("experiment_exposures", "toIntervalMonth(25)", false),
        ("sessions", "toIntervalMonth(25)", false),
        ("ingest_batches", "toIntervalDay(7)", false),
        ("identify_pii_queue", "toIntervalDay(7)", false),
        ("forward_context", "toIntervalDay(8)", false),
        ("consent_records", "toIntervalYear(3)", false),
        ("erased_subjects", "toIntervalDay(60)", false),
    ] {
        let create = env
            .scalar::<String>(&format!(
                "SELECT create_table_query FROM system.tables WHERE database = '{a}' AND name = '{table}'"
            ))
            .await;
        let ttl_clause = create
            .split(" TTL ")
            .nth(1)
            .unwrap_or_else(|| panic!("{table} has no TTL: {create}"));
        assert!(ttl_clause.contains(ttl), "{table}: {create}");
        assert_eq!(
            create.contains("ttl_only_drop_parts = 1"),
            drop_parts,
            "{table}: {create}"
        );
    }
}

#[derive(Debug, Row, Serialize)]
struct Override {
    #[serde(with = "clickhouse::serde::uuid")]
    old_person_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    person_id: Uuid,
    version: u64,
    is_deleted: u8,
}

/// What `person_overrides_dict` resolves `old` to (`old` itself when there is no override).
async fn resolve(env: &Env, old: Uuid) -> String {
    env.scalar::<String>(&format!(
        "SELECT toString(dictGetOrDefault('{}.person_overrides_dict', 'person_id', tuple(toUUID('{old}')), toUUID('{old}')))",
        env.a()
    ))
    .await
}

async fn insert_override(env: &Env, old: Uuid, new: Uuid, version: u64, is_deleted: u8) {
    let mut insert = env
        .handle
        .client()
        .with_database(env.a())
        .insert::<Override>("person_overrides")
        .await
        .unwrap();
    insert
        .write(&Override {
            old_person_id: old,
            person_id: new,
            version,
            is_deleted,
        })
        .await
        .unwrap();
    insert.end().await.unwrap();
}

/// Creates the overrides dictionary again from its own definition, refreshed every 1 to 2 seconds
/// instead of 30 to 60. The refresh itself is the scheduled, incremental one: `SYSTEM RELOAD
/// DICTIONARY` cannot stand in for it, because it loads the whole table.
async fn refresh_overrides_often(env: &Env) {
    let a = env.a();
    let shipped = env
        .scalar::<String>(&format!("SHOW CREATE DICTIONARY {a}.person_overrides_dict"))
        .await;
    let often = shipped
        .replacen("CREATE DICTIONARY", "CREATE OR REPLACE DICTIONARY", 1)
        .replacen("LIFETIME(MIN 30 MAX 60)", "LIFETIME(MIN 1 MAX 2)", 1);
    assert!(
        often.contains("OR REPLACE") && often.contains("MAX 2)") && often.contains("UPDATE_FIELD"),
        "the shipped definition changed: {shipped}"
    );
    env.exec(&often).await;
}

/// Polls until the dictionary resolves `old` to `expected`. ClickHouse looks for dictionaries that
/// are due every five seconds.
async fn resolves_to(env: &Env, old: Uuid, expected: Uuid, step: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let got = resolve(env, old).await;
        if got == expected.to_string() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{step}: the dictionary still resolves {old} to {got}, expected {expected}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn no_dictionary_exception(env: &Env) {
    let exception = env
        .scalar::<String>(&format!(
            "SELECT last_exception FROM system.dictionaries WHERE database = '{}' AND name = 'person_overrides_dict'",
            env.a()
        ))
        .await;
    assert_eq!(exception, "");
}

#[tokio::test]
async fn t4_6_identity_overrides_refresh_incrementally_and_tombstones_remove_them() {
    let Some(env) = Env::new("t4_6_identity").await else {
        return;
    };
    let (a_id, b_id, c_id) = (id(61), id(62), id(63));
    refresh_overrides_often(&env).await;

    // Load: A -> B.
    insert_override(&env, a_id, b_id, 1, 0).await;
    env.exec(&format!(
        "SYSTEM RELOAD DICTIONARY {}.person_overrides_dict",
        env.a()
    ))
    .await;
    assert_eq!(resolve(&env, a_id).await, b_id.to_string());
    no_dictionary_exception(&env).await;

    // Incremental: a version-2 row A -> C, then a replay of version 1 (A -> B, a newer
    // `updated_at` but an older version, ADR-0062's idempotent replays). One refresh sees both;
    // the replay must not bring B back (if it did, the dictionary would stay on B and the poll times out).
    insert_override(&env, a_id, c_id, 2, 0).await;
    insert_override(&env, a_id, b_id, 1, 0).await;
    resolves_to(&env, a_id, c_id, "version 2 and a replayed version 1").await;
    no_dictionary_exception(&env).await;

    // A version-3 tombstone: A resolves to itself.
    insert_override(&env, a_id, c_id, 3, 1).await;
    resolves_to(&env, a_id, a_id, "tombstone").await;
    no_dictionary_exception(&env).await;

    // The account view: a `user` row and a `visitor` row for fictional members.
    let a = env.a();
    let person = id(64);
    env.exec(&format!(
        "INSERT INTO {a}.persons (namespace, person_id, user_id, version, is_deleted) \
         VALUES ('toucan', '{person}', 'user-1.example', 1, 0)"
    ))
    .await;
    env.exec(&format!(
        "INSERT INTO {a}.account_members (namespace, account_id, person_id, first_seen, last_seen, version, is_deleted) \
         VALUES ('toucan', 'acct-1', '{person}', '2026-10-01 00:00:00', '2026-10-02 00:00:00', 1, 0)"
    ))
    .await;
    env.exec(&format!(
        "INSERT INTO {a}.identity_links (namespace, anonymous_id, anon_person_id, person_id, first_seen, version, is_deleted) \
         VALUES ('toucan', 'anon-1', '{}', '{person}', '2026-10-03 00:00:00', 1, 0)",
        id(65)
    ))
    .await;
    let rows = env
        .strings(&format!(
            "SELECT unit_type || ' ' || unit_id || ' ' || account_id FROM {a}.unit_account_v ORDER BY unit_type"
        ))
        .await;
    assert_eq!(
        rows,
        ["user user-1.example acct-1", "visitor anon-1 acct-1"]
    );
}

#[tokio::test]
async fn t4_7_a_json_string_inserted_through_the_platform_handle_is_queryable_and_feeds_the_view() {
    let Some(env) = Env::new("t4_7_json_as_string").await else {
        return;
    };
    let a = env.a();
    // The same handle `Platform::clickhouse` carries; `client()` has the JSON-as-string settings.
    let person = id(7);
    env.insert_events(&[exposure(700, person, "visitor-g.example")])
        .await;

    assert_eq!(
        env.scalar::<String>(&format!(
            "SELECT properties.experiment_key::String FROM {a}.events WHERE uuid = '{}'",
            id(700)
        ))
        .await,
        "checkout-cta"
    );
    assert_eq!(
        env.scalar::<u64>(&format!(
            "SELECT count() FROM {a}.experiment_exposures WHERE experiment_key = 'checkout-cta'"
        ))
        .await,
        1
    );
    // A JSON number stays a number in the document.
    assert_eq!(
        env.scalar::<i64>(&format!(
            "SELECT properties.phase::Int64 FROM {a}.events WHERE uuid = '{}'",
            id(700)
        ))
        .await,
        2
    );
}
