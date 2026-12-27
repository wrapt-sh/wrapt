//! Client tests (plan T1.4). The server-bound tests need `WRAPT_TEST_CLICKHOUSE_*`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_clickhouse::{ClickHouse, ClickHouseConfig};
use wrapt_config::Secret;

#[tokio::test]
async fn ping_succeeds() {
    let Some(t) = TestClickHouse::require("ping_succeeds") else {
        return;
    };
    t.handle(wrapt_clickhouse::Databases::default())
        .ping()
        .await
        .unwrap();
}

#[tokio::test]
async fn execute_reports_server_errors_without_the_password() {
    let Some(t) = TestClickHouse::require("execute_reports_server_errors") else {
        return;
    };
    let ch = t.handle(wrapt_clickhouse::Databases::default());
    let err = ch
        .execute("SELECT * FROM nope_no_such_table_1")
        .await
        .unwrap_err();
    assert!(!err.is_unreachable(), "{err}");
    assert!(!err.to_string().contains(t.config().password.expose()));
}

/// `events.properties JSON` receives a `String` and reads back as typed paths.
#[derive(Debug, clickhouse::Row, serde::Serialize)]
struct EventRow {
    #[serde(with = "clickhouse::serde::uuid")]
    uuid: uuid::Uuid,
    name: String,
    properties: String,
}

#[tokio::test]
async fn json_as_string_insert_path() {
    let Some(t) = TestClickHouse::require("json_as_string_insert_path") else {
        return;
    };
    let dbs = t.databases(&["fx"]);
    let fx = dbs.get("fx").unwrap().to_owned();
    let ch = t.handle(dbs);

    ch.execute(&format!("CREATE DATABASE {fx}")).await.unwrap();
    ch.execute(&format!(
        "CREATE TABLE {fx}.events (uuid UUID, name String, properties JSON) \
         ENGINE = MergeTree ORDER BY uuid"
    ))
    .await
    .unwrap();

    let id = uuid::Uuid::parse_str("0192a000-0000-7000-8000-00000000c0de").unwrap();
    // `insert` quotes its argument as one identifier, so name the database on the client.
    let client = ch.client().with_database(&fx);
    let mut insert = client.insert::<EventRow>("events").await.unwrap();
    insert
        .write(&EventRow {
            uuid: id,
            name: "page_view".to_owned(),
            properties: r#"{"a": 41, "b": {"c": "x"}}"#.to_owned(),
        })
        .await
        .unwrap();
    insert.end().await.unwrap();

    let a: i64 = client
        .query_raw(&format!("SELECT properties.a::Int64 FROM {fx}.events"))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(a, 41);
    let c: String = client
        .query_raw(&format!("SELECT properties.b.c::String FROM {fx}.events"))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(c, "x");
}

#[test]
fn connect_rejects_unconfigured_and_invalid_urls() {
    let err = ClickHouse::connect(&ClickHouseConfig::new("", Secret::new("x"))).unwrap_err();
    assert!(err.to_string().contains("empty"), "{err}");
    assert!(
        ClickHouse::connect(&ClickHouseConfig::new("ftp://h.example", Secret::new("x"))).is_err()
    );
    // No IO: building the handle for a closed port succeeds.
    assert!(
        ClickHouse::connect(&ClickHouseConfig::new(
            "http://127.0.0.1:1",
            Secret::new("x")
        ))
        .is_ok()
    );
}

#[test]
fn debug_of_config_and_handle_redact_the_password() {
    let config = ClickHouseConfig::new("http://h.example:8123", Secret::new("canary-pw-9902"));
    assert!(!format!("{config:?}").contains("canary-pw-9902"));
    let ch = ClickHouse::connect(&config).unwrap();
    assert!(!format!("{ch:?}").contains("canary-pw-9902"));
}

#[tokio::test]
async fn unreachable_url_error_has_no_password() {
    let config = ClickHouseConfig::new("http://127.0.0.1:1", Secret::new("canary-pw-9902"));
    let ch = ClickHouse::connect(&config).unwrap();
    let err = ch.ping().await.unwrap_err();
    assert!(err.is_unreachable(), "{err}");
    let text = format!("{err} {err:?}");
    assert!(text.contains("http://127.0.0.1:1"), "{text}");
    assert!(!text.contains("canary-pw-9902"), "{text}");
}

#[derive(Debug, clickhouse::Row, serde::Serialize)]
struct HintedRow {
    #[serde(with = "clickhouse::serde::uuid")]
    uuid: uuid::Uuid,
    properties: String,
}

/// A JSON column with type hints like `analytics.events`: the validated client's header is
/// refused by the server, `insert_client()` works.
#[tokio::test]
async fn type_hinted_json_inserts_through_insert_client() {
    let Some(t) = TestClickHouse::require("type_hinted_json_inserts_through_insert_client") else {
        return;
    };
    let dbs = t.databases(&["fx"]);
    let fx = dbs.get("fx").unwrap().to_owned();
    let ch = t.handle(dbs);
    ch.execute(&format!("CREATE DATABASE {fx}")).await.unwrap();
    ch.execute(&format!(
        "CREATE TABLE {fx}.hinted (uuid UUID, properties JSON(max_dynamic_paths = 1024, \
         max_dynamic_types = 16, value Nullable(Float64), currency LowCardinality(String))) \
         ENGINE = MergeTree ORDER BY uuid"
    ))
    .await
    .unwrap();
    let id = uuid::Uuid::parse_str("0192a000-0000-7000-8000-00000000c0df").unwrap();
    let row = || HintedRow {
        uuid: id,
        properties: r#"{"value": 12.5, "currency": "USD"}"#.to_owned(),
    };

    // The validated client announces the type without `max_dynamic_types`; the server refuses.
    let validated = ch.client().with_database(&fx);
    let failed = async {
        let mut insert = validated.insert::<HintedRow>("hinted").await?;
        insert.write(&row()).await?;
        insert.end().await
    }
    .await;
    assert!(failed.is_err(), "the validated insert should be refused");

    let client = ch.insert_client().with_database(&fx);
    let mut insert = client.insert::<HintedRow>("hinted").await.unwrap();
    insert.write(&row()).await.unwrap();
    insert.end().await.unwrap();

    let currency: String = client
        .query_raw(&format!(
            "SELECT properties.currency::String FROM {fx}.hinted"
        ))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(currency, "USD");
    let value: Option<f64> = client
        .query_raw(&format!(
            "SELECT properties.value::Nullable(Float64) FROM {fx}.hinted"
        ))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(value, Some(12.5));
}
