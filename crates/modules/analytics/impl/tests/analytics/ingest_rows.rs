//! The ingest library's row structs against a real ClickHouse (DT3a A2): the structs list the
//! tables' columns in order, every row type survives an insert with the pinned settings and a
//! select, and a consent insert and a trait insert each produce a receipt in
//! `ingest_side_batches`. The databases are migrated with DT2's schema plus the receipts
//! migration. Needs `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it and fail under `CI`).
//!
//! Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use clickhouse::{Client, Row};
use uuid::Uuid;
use wrapt_analytics_clickhouse::SCHEMA;
use wrapt_analytics_ingest::insert::{INSERT_SETTINGS, TOKEN_SETTING, token};
use wrapt_analytics_ingest::rows::{
    ConsentRecordRow, EventRow, ForwardContextRow, IdentifyPiiRow, enums::*,
};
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

    async fn select<T>(&self, table: &str, order: &str) -> Vec<T>
    where
        T: Row + clickhouse::RowOwned + clickhouse::RowRead,
    {
        let columns = <T as Row>::COLUMN_NAMES.join(", ");
        self.handle
            .insert_client()
            .with_database(self.db())
            .query_raw(&format!("SELECT {columns} FROM {table} ORDER BY {order}"))
            .fetch_all::<T>()
            .await
            .unwrap()
    }

    async fn columns(&self, table: &str) -> Vec<String> {
        self.handle
            .client()
            .query_raw(&format!(
                "SELECT name FROM system.columns WHERE database = '{}' AND table = '{table}' \
                 AND name != '_inserted_at' ORDER BY position",
                self.db()
            ))
            .fetch_all::<String>()
            .await
            .unwrap()
    }

    async fn receipts(&self, batch: Uuid) -> Vec<(String, u64)> {
        self.handle
            .client()
            .query_raw(&format!(
                "SELECT kind, sum(rows) FROM {}.ingest_side_batches WHERE batch_id = '{batch}' \
                 GROUP BY kind ORDER BY kind",
                self.db()
            ))
            .fetch_all::<(String, u64)>()
            .await
            .unwrap()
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

fn consent(n: u128) -> ConsentRecordRow {
    ConsentRecordRow {
        property_id: 7,
        anonymous_id: "anon-1".into(),
        visitor_hash: 42,
        region: "DE".into(),
        mode: "consent_required".into(),
        policy_version: 3,
        signals_before: r#"{"analytics":"unknown"}"#.into(),
        signals_after: r#"{"analytics":"granted"}"#.into(),
        source: "banner".into(),
        banner_version: "2".into(),
        timestamp: 1_792_000_000_000,
        uuid: id(n),
        batch_id: id(BATCH),
    }
}

fn pii(n: u128) -> IdentifyPiiRow {
    IdentifyPiiRow {
        namespace: "acme.example".into(),
        person_id: id(5),
        user_id: "user-42".into(),
        anonymous_id: "anon-1".into(),
        traits: r#"{"plan":"team"}"#.into(),
        received_at: 1_792_000_000_456,
        uuid: id(n),
        batch_id: id(BATCH),
    }
}

#[tokio::test]
async fn the_row_structs_list_the_table_columns_in_order() {
    let Some(env) = Env::new("rows_columns").await else {
        return;
    };
    for (table, columns) in [
        ("events", EventRow::COLUMN_NAMES),
        ("consent_records", ConsentRecordRow::COLUMN_NAMES),
        ("identify_pii_queue", IdentifyPiiRow::COLUMN_NAMES),
        ("forward_context", ForwardContextRow::COLUMN_NAMES),
    ] {
        assert_eq!(env.columns(table).await, columns, "{table}");
    }
}

#[tokio::test]
async fn an_event_survives_an_insert_with_the_pinned_settings() {
    let Some(env) = Env::new("rows_event").await else {
        return;
    };
    let rows = vec![event(1), event(2)];
    env.insert("events", &token(id(BATCH), None), &rows).await;
    let back: Vec<EventRow> = env.select("events", "uuid").await;
    assert_eq!(back.len(), 2);
    for (sent, got) in rows.iter().zip(back) {
        // ClickHouse renders a JSON column itself: compare the documents, not the text.
        let sent_props: serde_json::Value = serde_json::from_str(&sent.properties).unwrap();
        let got_props: serde_json::Value = serde_json::from_str(&got.properties).unwrap();
        assert_eq!(sent_props, got_props);
        let got = EventRow {
            properties: sent.properties.clone(),
            ..got
        };
        assert_eq!(&got, sent);
    }
    // DT2's receipt for the event part.
    let rows_received: u64 = env
        .handle
        .client()
        .query_raw(&format!(
            "SELECT sum(rows) FROM {}.ingest_batches WHERE batch_id = '{}'",
            env.db(),
            id(BATCH)
        ))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(rows_received, 2);
}

#[tokio::test]
async fn consent_traits_and_forward_context_survive_an_insert() {
    let Some(env) = Env::new("rows_side").await else {
        return;
    };
    let consents = vec![consent(0x101), consent(0x102)];
    env.insert(
        "consent_records",
        &token(id(BATCH), Some("consent")),
        &consents,
    )
    .await;
    let back: Vec<ConsentRecordRow> = env.select("consent_records", "uuid").await;
    assert_eq!(back, consents);

    let traits = vec![pii(0x201)];
    env.insert(
        "identify_pii_queue",
        &token(id(BATCH), Some("pii")),
        &traits,
    )
    .await;
    let back: Vec<IdentifyPiiRow> = env.select("identify_pii_queue", "uuid").await;
    assert_eq!(back, traits);

    let forward = vec![ForwardContextRow {
        uuid: id(1),
        property_id: 7,
        user_agent: "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0".into(),
    }];
    env.insert(
        "forward_context",
        &token(id(BATCH), Some("forward")),
        &forward,
    )
    .await;
    let back: Vec<ForwardContextRow> = env.select("forward_context", "uuid").await;
    assert_eq!(back, forward);
}

#[tokio::test]
async fn a_consent_insert_and_a_trait_insert_each_produce_a_receipt() {
    let Some(env) = Env::new("rows_receipts").await else {
        return;
    };
    assert!(env.receipts(id(BATCH)).await.is_empty());
    env.insert(
        "consent_records",
        &token(id(BATCH), Some("consent")),
        &[consent(0x101), consent(0x102), consent(0x103)],
    )
    .await;
    assert_eq!(
        env.receipts(id(BATCH)).await,
        vec![("consent".to_owned(), 3)]
    );
    env.insert(
        "identify_pii_queue",
        &token(id(BATCH), Some("pii")),
        &[pii(0x201)],
    )
    .await;
    assert_eq!(
        env.receipts(id(BATCH)).await,
        vec![("consent".to_owned(), 3), ("pii".to_owned(), 1)]
    );
    // Another batch has its own receipts.
    assert!(env.receipts(id(0x98)).await.is_empty());
}
