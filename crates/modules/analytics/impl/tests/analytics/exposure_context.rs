//! The exposure context columns (plan DT4 A2, D13): `experiment_exposures` keeps
//! staging and internal exposures, and says which they are, so the query layer can drop them
//! before first-exposure and crossover aggregation. Needs `WRAPT_TEST_CLICKHOUSE_*` (the
//! tests skip without it and fail under `CI`).
//!
//! Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use clickhouse::{Client, Row};
use uuid::Uuid;
use wrapt_analytics_clickhouse::SCHEMA;
use wrapt_analytics_ingest::insert::{INSERT_SETTINGS, TOKEN_SETTING, token};
use wrapt_analytics_ingest::rows::{EventRow, enums::*};
use wrapt_clickhouse::migrate::{Migration, SchemaSpec, run};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_clickhouse::{ClickHouse, Databases};

struct Env {
    _ch: TestClickHouse,
    handle: ClickHouse,
    dbs: Databases,
}

impl Env {
    async fn new(name: &str) -> Option<Self> {
        let ch = TestClickHouse::require(name)?;
        ch.ensure_dict_user().await;
        let dbs = ch.databases(&["analytics", "dim"]);
        let handle = ch.handle(dbs.clone());
        let migrations: Vec<Migration> = SCHEMA
            .migrations
            .iter()
            .map(|m| Migration {
                version: m.version,
                name: m.name,
                sql: m.sql,
            })
            .collect();
        let migrations: &'static [Migration] = Box::leak(migrations.into_boxed_slice());
        let spec = SchemaSpec {
            owner: SCHEMA.owner,
            databases: SCHEMA.databases,
            ledger_database: SCHEMA.ledger_database,
            migrations,
        };
        run(&handle, &spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
        Some(Self {
            _ch: ch,
            handle,
            dbs,
        })
    }

    fn db(&self) -> String {
        self.dbs.get("analytics").unwrap().to_owned()
    }

    /// The insert client with the pinned settings and the batch's token.
    fn insert_client(&self, token: &str) -> Client {
        let mut client = self.handle.insert_client().with_database(self.db());
        for (name, value) in INSERT_SETTINGS {
            client = client.with_setting(*name, *value);
        }
        client.with_setting(TOKEN_SETTING, token)
    }

    async fn insert<T>(&self, table: &str, token: &str, rows: &[T])
    where
        T: Row + clickhouse::RowOwned + clickhouse::RowWrite,
    {
        let mut insert = self.insert_client(token).insert::<T>(table).await.unwrap();
        for row in rows {
            insert.write(row).await.unwrap();
        }
        insert.end().await.unwrap();
    }
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0000 + n)
}

const BATCH: u128 = 0x99;

/// Now in milliseconds: the receipts tables drop rows older than 7 days (their TTL), so the rows
/// must be received "now".
fn now_ms() -> i64 {
    use wrapt_core::time::{Clock, SystemClock};
    SystemClock.now().as_jiff().as_millisecond()
}

fn event(n: u128) -> EventRow {
    EventRow {
        uuid: id(n),
        property_id: 7,
        namespace: "acme.example".into(),
        event: "$pageview".into(),
        timestamp: now_ms(),
        received_at: now_ms(),
        batch_id: id(BATCH),
        source: SOURCE_WEB,
        environment: "production".into(),
        anonymous_id: "anon-1".into(),
        user_id: "user-42".into(),
        person_id: id(5),
        account_id: "acct-1".into(),
        session_id: "s-1".into(),
        visitor_hash: u64::MAX,
        id_mode: ID_MODE_COOKIE,
        consent_analytics: CONSENT_GRANTED,
        consent_ad_storage: CONSENT_DENIED,
        consent_ad_user_data: CONSENT_GRANTED,
        consent_ad_personalization: CONSENT_UNKNOWN,
        host: "www.acme.example".into(),
        path: "/pricing".into(),
        url_query: "a=1".into(),
        referrer: "https://search.example/?q=x".into(),
        referrer_domain: "search.example".into(),
        referrer_class: "search".into(),
        utm_source: "news".into(),
        utm_medium: "email".into(),
        utm_campaign: "launch".into(),
        utm_term: "t".into(),
        utm_content: "c".into(),
        click_id_type: "gclid".into(),
        click_id: "G1".into(),
        country: *b"DE",
        region: "BE".into(),
        city: "Berlin".into(),
        asn: 64496,
        browser: "Firefox".into(),
        browser_version: "140".into(),
        os: "Linux".into(),
        device_type: "desktop".into(),
        screen_width: 1440,
        locale: "en".into(),
        app_version: "1.2.3".into(),
        lib: "web-sdk".into(),
        lib_version: "1.4.0".into(),
        is_bot: 1,
        bot_reason: "webdriver".into(),
        is_internal: 1,
        schema_status: SCHEMA_UNPLANNED,
        schema_reason: String::new(),
        properties: r#"{"value":1.5,"currency":"EUR","plan":"team"}"#.into(),
    }
}

fn exposure(n: u128, environment: &str, internal: u8) -> EventRow {
    EventRow {
        event: "experiment_exposure".into(),
        environment: environment.into(),
        is_bot: 0,
        bot_reason: String::new(),
        is_internal: internal,
        consent_analytics: CONSENT_GRANTED,
        properties: r#"{"experiment_key":"AB-1","experiment_id":"0190a5c0-0000-7000-8000-0000000000aa","phase":"1","variation_key":"treatment","variation_index":"1","unit_type":"account","unit_id":"acct-1","flag_key":"new_onboarding","hash_version":"1","sdk":"server-sdk","sdk_version":"1.0.0","source":"server"}"#.into(),
        ..event(n)
    }
}

async fn context(env: &Env) -> Vec<(String, u8)> {
    env.handle
        .client()
        .query_raw(&format!(
            "SELECT environment, is_internal FROM {}.experiment_exposures ORDER BY uuid",
            env.db()
        ))
        .fetch_all::<(String, u8)>()
        .await
        .unwrap()
}

#[tokio::test]
async fn staging_and_internal_exposures_land_with_their_context() {
    let Some(env) = Env::new("exposure_context").await else {
        return;
    };
    let rows = vec![
        exposure(1, "production", 0),
        exposure(2, "staging", 0),
        exposure(3, "production", 1),
        // Bots stay out of the raw table, as before.
        EventRow {
            is_bot: 1,
            ..exposure(4, "production", 0)
        },
    ];
    env.insert("events", &token(id(BATCH), None), &rows).await;
    assert_eq!(
        context(&env).await,
        vec![
            ("production".to_owned(), 0),
            ("staging".to_owned(), 0),
            ("production".to_owned(), 1),
        ]
    );
}

#[tokio::test]
async fn the_exposure_context_migration_runs_again_cleanly() {
    let Some(env) = Env::new("exposure_context_rerun").await else {
        return;
    };
    let migration = SCHEMA
        .migrations
        .iter()
        .find(|m| m.name == "exposure_context")
        .expect("the exposure_context migration exists");
    let sql = migration.sql.replace("${analytics}", &env.db());
    for statement in sql.split(";\n").map(str::trim).filter(|s| !s.is_empty()) {
        env.handle.execute(statement).await.unwrap();
    }
    env.insert(
        "events",
        &token(id(BATCH), None),
        &[exposure(1, "staging", 1)],
    )
    .await;
    assert_eq!(context(&env).await, vec![("staging".to_owned(), 1)]);
}
