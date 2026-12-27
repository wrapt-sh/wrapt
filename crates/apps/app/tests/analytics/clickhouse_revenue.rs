//! The revenue ClickHouse schema (DT7b plan T3, DT7c B1/B2): the app's registered schema applies
//! and is idempotent, the twelve `revenue_raw` tables carry the ADR-0074 §3 standard columns, the
//! `revenue_dict` dictionaries follow their source tables (ADR-0073 §2, ADR-0075 §1), and the
//! `revenue_api` publication table and placeholder views exist with the ADR-0075 §4 shapes. Needs
//! `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it, and fail under `CI`) and
//! `WRAPT_TEST_DATABASE_URL` (the app is built to read its registered schema).
//!
//! Fictional data only: source `demo`, ids with the `DT7bSeed` / `DT7c` infix.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::{Databases, SchemaSpec, run};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_revenue_clickhouse::SCHEMA;
use wrapt_testkit::TestDb;

const RAW_TABLES: [&str; 12] = [
    "stripe_customers",
    "stripe_products",
    "stripe_prices",
    "stripe_subscriptions",
    "stripe_subscription_items",
    "stripe_invoices",
    "stripe_invoice_lines",
    "stripe_charges",
    "stripe_refunds",
    "stripe_balance_transactions",
    "stripe_credit_notes",
    "stripe_checkout_sessions",
];

const STANDARD: [&str; 8] = [
    "source_id",
    "id",
    "deleted",
    "payload",
    "_fetched_at",
    "_fetch_reason",
    "_event_id",
    "_api_version",
];

struct Env {
    ch: TestClickHouse,
    handle: ClickHouse,
    dbs: Databases,
    spec: SchemaSpec,
    _test: TestDb,
}

impl Env {
    /// Builds the app on the injected handle and migrates the schema the app registered.
    async fn new(name: &str) -> Option<Self> {
        let ch = TestClickHouse::require(name)?;
        ch.ensure_dict_user().await;
        let dbs = ch.databases(&["revenue_raw", "revenue_dict", "revenue_api"]);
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
        let spec = app
            .clickhouse_schemas
            .iter()
            .copied()
            .find(|s| s.owner == SCHEMA.owner)
            .expect("the revenue schema is registered");
        run(&handle, &spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
        Some(Self {
            ch,
            handle,
            dbs,
            spec,
            _test: test,
        })
    }

    fn api(&self) -> String {
        self.dbs.get("revenue_api").unwrap().to_owned()
    }

    fn raw(&self) -> String {
        self.dbs.get("revenue_raw").unwrap().to_owned()
    }

    fn dict(&self) -> String {
        self.dbs.get("revenue_dict").unwrap().to_owned()
    }

    async fn exec(&self, sql: &str) {
        self.handle
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    async fn strings(&self, sql: &str) -> Vec<String> {
        self.handle
            .client()
            .query_raw(sql)
            .fetch_all::<String>()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    async fn one(&self, sql: &str) -> String {
        self.strings(sql).await.remove(0)
    }

    async fn reload(&self) {
        for d in [
            "seat_settings_dict",
            "price_overrides_dict",
            "customer_links_dict",
        ] {
            self.exec(&format!("SYSTEM RELOAD DICTIONARY {}.{d}", self.dict()))
                .await;
        }
    }
}

#[tokio::test]
async fn the_schema_applies_and_applying_it_again_is_a_no_op() {
    let Some(env) = Env::new("rev_apply").await else {
        return;
    };
    let before = env
        .one(&format!(
            "SELECT toString(count()) FROM {}.schema_migrations",
            env.raw()
        ))
        .await;
    assert_eq!(before, SCHEMA.migrations.len().to_string());
    run(
        &env.handle,
        &env.spec,
        env.handle.databases(),
        &env.ch.lock(),
    )
    .await
    .unwrap();
    let after = env
        .one(&format!(
            "SELECT toString(count()) FROM {}.schema_migrations",
            env.raw()
        ))
        .await;
    assert_eq!(before, after);
}

#[tokio::test]
async fn every_raw_table_has_the_standard_columns() {
    let Some(env) = Env::new("rev_raw").await else {
        return;
    };
    for table in RAW_TABLES {
        let cols = env
            .strings(&format!(
                "SELECT name FROM system.columns WHERE database = '{}' AND table = '{table}'",
                env.raw()
            ))
            .await;
        assert!(!cols.is_empty(), "{table} does not exist");
        for want in STANDARD {
            assert!(cols.iter().any(|c| c == want), "{table} lacks {want}");
        }
    }
    let bt = env
        .strings(&format!(
            "SELECT name FROM system.columns WHERE database = '{}' AND table = 'stripe_balance_transactions'",
            env.raw()
        ))
        .await;
    assert!(bt.iter().any(|c| c == "stripe_source_id"));
}

const SEAT: &str = "(source_id, seat_metadata_key, unlimited_free_threshold, version) VALUES ('demo', 'seats_meta', 25, 1)";
const PRICE: &str = "(source_id, price_id, override_category, override_kind, override_unlimited, version) VALUES ('demo', 'price_DT7bSeed0001', 'addon', 'flat', 1, 1)";

#[tokio::test]
async fn dictionaries_follow_their_tables_and_unknown_keys_get_defaults() {
    let Some(env) = Env::new("rev_dict").await else {
        return;
    };
    let d = env.dict();
    env.exec(&format!("INSERT INTO {d}.seat_settings {SEAT}"))
        .await;
    env.exec(&format!("INSERT INTO {d}.price_overrides {PRICE}"))
        .await;
    env.reload().await;

    // The single-column key is passed bare, as the ported models do.
    let bare = |k: &str| {
        format!(
            "SELECT toString(dictGetOrDefault('{d}.seat_settings_dict', 'unlimited_free_threshold', '{k}', toUInt64(10000)))"
        )
    };
    assert_eq!(env.one(&bare("demo")).await, "25");
    assert_eq!(env.one(&bare("other")).await, "10000");
    let tup = |k: &str| {
        format!(
            "SELECT dictGetOrDefault('{d}.seat_settings_dict', 'seat_metadata_key', tuple('{k}'), 'product_name')"
        )
    };
    assert_eq!(env.one(&tup("demo")).await, "seats_meta");
    assert_eq!(env.one(&tup("other")).await, "product_name");

    let price = |p: &str| {
        format!(
            "SELECT concat(dictGetOrDefault('{d}.price_overrides_dict', 'override_category', ('demo', '{p}'), ''), '|', toString(dictGetOrDefault('{d}.price_overrides_dict', 'override_unlimited', ('demo', '{p}'), toInt8(-1))))"
        )
    };
    assert_eq!(env.one(&price("price_DT7bSeed0001")).await, "addon|1");
    assert_eq!(env.one(&price("price_DT7bSeed9999")).await, "|-1");
}

#[tokio::test]
async fn a_newer_deleted_row_brings_the_defaults_back() {
    let Some(env) = Env::new("rev_dict_del").await else {
        return;
    };
    let d = env.dict();
    env.exec(&format!("INSERT INTO {d}.seat_settings {SEAT}"))
        .await;
    env.exec(&format!("INSERT INTO {d}.price_overrides {PRICE}"))
        .await;
    env.exec(&format!(
        "INSERT INTO {d}.seat_settings (source_id, version, is_deleted) VALUES ('demo', 2, 1)"
    ))
    .await;
    env.exec(&format!(
        "INSERT INTO {d}.price_overrides (source_id, price_id, version, is_deleted) VALUES ('demo', 'price_DT7bSeed0001', 2, 1)"
    ))
    .await;
    env.reload().await;
    assert_eq!(
        env.one(&format!(
            "SELECT toString(dictGetOrDefault('{d}.seat_settings_dict', 'unlimited_free_threshold', 'demo', toUInt64(10000)))"
        ))
        .await,
        "10000"
    );
    assert_eq!(
        env.one(&format!(
            "SELECT toString(dictGetOrDefault('{d}.price_overrides_dict', 'override_unlimited', ('demo', 'price_DT7bSeed0001'), toInt8(-1)))"
        ))
        .await,
        "-1"
    );
}

#[tokio::test]
async fn the_push_tables_the_publication_table_and_the_dictionary_exist() {
    let Some(env) = Env::new("rev_objects").await else {
        return;
    };
    for (db, table, engine) in [
        (env.dict(), "exclusions", "ReplacingMergeTree"),
        (
            env.dict(),
            "subscription_mrr_overrides",
            "ReplacingMergeTree",
        ),
        (env.dict(), "customer_links", "ReplacingMergeTree"),
        (env.dict(), "customer_links_dict", "Dictionary"),
        (env.api(), "publication", "MergeTree"),
        (env.api(), "account_revenue_facts", "View"),
        (env.api(), "account_revenue_summary", "View"),
    ] {
        let got = env
            .strings(&format!(
                "SELECT engine FROM system.tables WHERE database = '{db}' AND name = '{table}'"
            ))
            .await;
        assert_eq!(got, [engine], "{db}.{table}");
    }
    let cols = env
        .one(&format!(
            "SELECT arrayStringConcat(groupArray(name), ',') FROM (SELECT name FROM system.columns WHERE database = '{}' AND table = 'subscription_mrr_overrides' ORDER BY position)",
            env.dict()
        ))
        .await;
    assert_eq!(
        cols,
        "source_id,id,stripe_subscription_id,stripe_customer_id,mrr_cents,currency,effective_from,effective_to,version,is_deleted,updated_at"
    );
    let publication = env
        .one(&format!(
            "SELECT arrayStringConcat(groupArray(concat(name, ' ', type)), ', ') FROM (SELECT name, type FROM system.columns WHERE database = '{}' AND table = 'publication' ORDER BY position)",
            env.api()
        ))
        .await;
    assert_eq!(
        publication,
        "generation UInt64, build UInt64, build_db String, data_through DateTime64(3, 'UTC'), published_at DateTime64(3, 'UTC')"
    );
}

const LINK: &str = "(source_id, stripe_customer_id, account_ref, company_key, account_method, account_confidence, version) VALUES ('demo', 'cus_DT7cAcme01', 'acct-DT7c-1', 'C-1', 'client_reference_id', 1, 1)";

#[tokio::test]
async fn a_pushed_customer_link_is_served_by_the_dictionary_and_a_newer_deleted_row_removes_it() {
    let Some(env) = Env::new("rev_links").await else {
        return;
    };
    let d = env.dict();
    let get = |attr: &str, id: &str| {
        format!(
            "SELECT dictGetOrDefault('{d}.customer_links_dict', '{attr}', ('demo', '{id}'), 'none')"
        )
    };
    env.exec(&format!("INSERT INTO {d}.customer_links {LINK}"))
        .await;
    env.reload().await;
    assert_eq!(
        env.one(&get("account_ref", "cus_DT7cAcme01")).await,
        "acct-DT7c-1"
    );
    assert_eq!(env.one(&get("company_key", "cus_DT7cAcme01")).await, "C-1");
    assert_eq!(env.one(&get("account_ref", "cus_DT7cOther")).await, "none");

    env.exec(&format!(
        "INSERT INTO {d}.customer_links (source_id, stripe_customer_id, version, is_deleted) VALUES ('demo', 'cus_DT7cAcme01', 2, 1)"
    ))
    .await;
    env.reload().await;
    assert_eq!(env.one(&get("account_ref", "cus_DT7cAcme01")).await, "none");
}

#[tokio::test]
async fn the_placeholder_views_have_the_adr_0075_shapes_and_no_rows() {
    let Some(env) = Env::new("rev_views").await else {
        return;
    };
    let a = env.api();
    let describe = |view: &str| {
        format!(
            "SELECT arrayStringConcat(groupArray(concat(name, ' ', type)), ', ') FROM (SELECT name, type FROM system.columns WHERE database = '{a}' AND table = '{view}' ORDER BY position)"
        )
    };
    assert_eq!(
        env.one(&describe("account_revenue_facts")).await,
        "source_id String, stripe_customer_id String, account_ref String, company_ref String, \
         event_ts DateTime('UTC'), \
         kind Enum8('new' = 1, 'expansion' = 2, 'contraction' = 3, 'churn' = 4, 'reactivation' = 5), \
         mrr_delta_cents Int64, mrr_after_cents Int64, billing_interval LowCardinality(String), \
         plan_key LowCardinality(String), currency LowCardinality(String), inferred UInt8"
    );
    assert_eq!(
        env.one(&describe("account_revenue_summary")).await,
        "account_ref String, company_ref String, source_id String, first_paid_at DateTime('UTC'), \
         initial_mrr_cents Int64, initial_interval LowCardinality(String), \
         current_mrr_cents Int64, status Enum8('paying' = 1, 'past_due' = 2, 'churned' = 3), \
         last_movement_at DateTime('UTC')"
    );
    for view in ["account_revenue_facts", "account_revenue_summary"] {
        assert_eq!(
            env.one(&format!("SELECT toString(count()) FROM {a}.{view}"))
                .await,
            "0"
        );
    }
}
