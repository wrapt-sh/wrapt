//! The Revenue plugin purge handler at module level (PL7 plan T4), with the fakes of the seams
//! (no ClickHouse): the schema list, the fence first, the dbt stop, the missing warehouse
//! configuration, the archive before the sealing keys. The whole flow, the warehouse and the
//! graph are in `crates/apps/app/tests/plugins/revenue_plugin_states.rs` and `revenue_plugin_clickhouse.rs`.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_revenue::{PURGE_DELETE_ORDER, PURGE_KEPT_TABLES, RevenuePluginPurge};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};

use crate::support::World;

struct NoSearch;

#[async_trait]
impl SearchService for NoSearch {
    async fn query(&self, _: &Ctx, _: SearchRequest) -> Result<SearchResults, SearchError> {
        Err(SearchError::Internal(String::new()))
    }

    async fn purge_module(&self, _: &Ctx, _: &str) -> Result<u64, SearchError> {
        Ok(0)
    }
}

pub(crate) async fn run(w: &World) -> Result<(), PurgeFailure> {
    let cx = w.system_cx();
    RevenuePluginPurge::new(w.deps.clone(), Arc::new(NoSearch))
        .purge(PurgeCtx {
            plugin: "revenue",
            cx: &cx,
        })
        .await
}

pub(crate) async fn count(w: &World, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn fence_set(w: &World) -> bool {
    count(
        w,
        "SELECT count(*) FROM revenue.purge_fence WHERE purging_since IS NOT NULL",
    )
    .await
        == 1
}

async fn build(w: &World, number: i64, status: &str) {
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger) \
         VALUES ($1, $2, $3, 'incremental', $4, 'dirty')",
    )
    .bind(Uuid::now_v7())
    .bind(number)
    .bind(format!("revenue_b{number}"))
    .bind(status)
    .execute(w.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn the_delete_order_and_the_keepers_are_exactly_the_tables_of_the_schema() {
    let w = World::new().await;
    let mut found: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'revenue' AND table_type = 'BASE TABLE' \
           AND table_name NOT LIKE '\\_%' ORDER BY 1",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    let mut listed: Vec<String> = PURGE_DELETE_ORDER
        .iter()
        .chain(PURGE_KEPT_TABLES)
        .map(|t| (*t).to_owned())
        .collect();
    found.sort();
    listed.sort();
    assert_eq!(
        listed, found,
        "a new table must join DELETE_ORDER or the keepers"
    );
}

#[tokio::test]
async fn the_purge_sets_the_fence_first_and_stops_a_running_dbt_invocation() {
    let w = World::with_runner().await;
    build(&w, 7, "running").await;
    // The invocation of the build is live in the runner.
    w.runner.script(wrapt_revenue::testing::RunScript {
        running_polls: 100,
        ..Default::default()
    });
    let handle = wrapt_revenue::DbtRunner::start(
        &w.runner,
        wrapt_revenue::DbtInvocation {
            build_db: "revenue_b7".into(),
            command: wrapt_revenue::DbtCommand::Run,
            vars: Default::default(),
            timezone: "UTC".into(),
            settings: Default::default(),
        },
    )
    .await
    .unwrap();
    assert!(handle.0.contains("revenue_b7"));
    assert!(w.runner.is_live("revenue_b7"));

    // The runner cannot stop it: the purge fails, the fence is already set, the build is not
    // claimed cancelled.
    w.runner.fail_next_stop();
    let err = run(&w).await.unwrap_err();
    assert_eq!(err, PurgeFailure("a build is still running".into()));
    assert!(fence_set(&w).await, "the fence comes first");
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM revenue.build WHERE status = 'running'"
        )
        .await,
        1
    );

    // The retry stops it and marks it cancelled; the warehouse step then refuses, because the
    // build proves a warehouse was provisioned and this world has no ClickHouse configuration.
    assert_eq!(
        run(&w).await.unwrap_err(),
        PurgeFailure("clickhouse not configured".into())
    );
    assert!(!w.runner.is_live("revenue_b7"));
    assert_eq!(w.runner.stopped(), ["revenue_b7"]);
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM revenue.build WHERE status = 'cancelled'"
        )
        .await,
        1
    );
    assert!(fence_set(&w).await, "the fence stays");
}

#[tokio::test]
async fn a_missing_clickhouse_configuration_fails_unless_no_warehouse_was_provisioned() {
    let w = World::new().await;
    assert!(w.deps.clickhouse.is_none());
    // Nothing provisioned: the purge passes.
    run(&w).await.unwrap();
    // A source (a warehouse id) exists: a missing configuration is not a deletion.
    w.bare_source("demo").await;
    assert_eq!(
        run(&w).await.unwrap_err(),
        PurgeFailure("clickhouse not configured".into())
    );
    assert_eq!(count(&w, "SELECT count(*) FROM revenue.source").await, 1);
}

#[tokio::test]
async fn the_sealing_keys_stay_while_archive_objects_remain_and_go_after_them() {
    let w = World::new().await;
    let source = w.bare_source("kept").await;
    sqlx::query("INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, salt) VALUES ($1, 'cus_PL7Erased01', '\\x01')")
        .bind(source.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO revenue.pii_key (source_id, stripe_customer_id, key_ref, wrapped_key) VALUES ($1, 'cus_PL7Erased01', 'ref', '\\x02')")
        .bind(source.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    use wrapt_revenue::RawArchive;
    w.archive
        .put("stripe/kept/a.zst", b"x".to_vec())
        .await
        .unwrap();

    // The archive is down: objects remain, so the keys must remain too. (A source exists, so the
    // missing ClickHouse configuration fails first; make Postgres prove "no warehouse" by
    // marking the source as an earlier purge's leftover.)
    sqlx::query("UPDATE revenue.source SET warehouse_id = 'purged:' || id::text")
        .execute(w.test.admin())
        .await
        .unwrap();
    w.archive.fail_writes(true);
    assert!(run(&w).await.is_err());
    assert_eq!(count(&w, "SELECT count(*) FROM revenue.pii_key").await, 1);
    assert_eq!(w.archive.keys().len(), 1);

    w.archive.fail_writes(false);
    run(&w).await.unwrap();
    assert!(w.archive.keys().is_empty());
    assert_eq!(count(&w, "SELECT count(*) FROM revenue.pii_key").await, 0);
    assert_eq!(
        count(&w, "SELECT count(*) FROM revenue.privacy_tombstone").await,
        1
    );
    let (label, account): (String, String) =
        sqlx::query_as("SELECT label, stripe_account_id FROM revenue.source")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(label, "Purged");
    assert!(account.starts_with("purged:"));
}

/// A failed build whose best-effort cleanup failed keeps its
/// container, so the purge asks the runner about it too (the workflow clears the handle).
#[tokio::test]
async fn a_failed_build_whose_cleanup_failed_still_has_its_container_stopped() {
    let w = World::with_runner().await;
    build(&w, 7, "failed").await;
    w.runner.script(wrapt_revenue::testing::RunScript {
        running_polls: 100,
        ..Default::default()
    });
    wrapt_revenue::DbtRunner::start(
        &w.runner,
        wrapt_revenue::DbtInvocation {
            build_db: "revenue_b7".into(),
            command: wrapt_revenue::DbtCommand::Run,
            vars: Default::default(),
            timezone: "UTC".into(),
            settings: Default::default(),
        },
    )
    .await
    .unwrap();
    assert!(w.runner.is_live("revenue_b7"));

    // The runner cannot stop it yet: the purge fails.
    w.runner.fail_next_stop();
    assert_eq!(
        run(&w).await.unwrap_err(),
        PurgeFailure("a build is still running".into())
    );
    // The retry stops it; the build keeps its final status.
    let _ = run(&w).await;
    assert!(!w.runner.is_live("revenue_b7"));
    assert_eq!(w.runner.stopped(), ["revenue_b7"]);
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM revenue.build WHERE status = 'failed'"
        )
        .await,
        1
    );
}

/// After a restart with no runner a detached container may survive,
/// and "no runner" cannot check it, so the purge refuses while build rows could have one.
#[tokio::test]
async fn the_purge_fails_without_a_runner_while_build_rows_could_have_a_live_invocation() {
    let w = World::new().await;
    // No build rows: nothing to check, the purge passes.
    run(&w).await.unwrap();
    for (number, status) in [(1, "running"), (2, "failed"), (3, "cancelled")] {
        sqlx::query("DELETE FROM revenue.build")
            .execute(w.test.admin())
            .await
            .unwrap();
        build(&w, number, status).await;
        assert_eq!(
            run(&w).await.unwrap_err(),
            PurgeFailure("cannot check running builds".into()),
            "{status}"
        );
        assert_eq!(count(&w, "SELECT count(*) FROM revenue.build").await, 1);
        assert_eq!(
            count(
                &w,
                "SELECT count(*) FROM revenue.build WHERE status = 'cancelled' AND error_code IS NOT NULL"
            )
            .await,
            0,
            "{status}: not claimed cancelled"
        );
    }
}

// ---- PL7 follow-ups T4: the kept source's key is released, erasure carries over ----

use serde_json::json;
use wrapt_core::principal::DataClass;
use wrapt_revenue_api::{CreateSource, RevenueAdmin};

use crate::support::admin;

const TOMBSTONE_KEY: &str = "^purged_[0-9a-f]{24}$";

/// Marks every source as a leftover warehouse-wise, so a purge passes without ClickHouse (as the
/// sealing-keys test does).
async fn no_warehouse(w: &World) {
    sqlx::query("UPDATE revenue.source SET warehouse_id = 'purged:' || id::text")
        .execute(w.test.admin())
        .await
        .unwrap();
}

pub(crate) async fn erase(w: &World, source: Uuid, customer: &str, salt: &[u8]) {
    sqlx::query(
        "INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, salt, mutations_issued_at) \
         VALUES ($1, $2, $3, now())",
    )
    .bind(source)
    .bind(customer)
    .bind(salt)
    .execute(w.test.admin())
    .await
    .unwrap();
}

/// A source `demo` with a tombstone and ledger, customer-link and key rows.
async fn demo_with_history(w: &World) -> Uuid {
    let source = w.bare_source("demo").await;
    erase(w, source.id, "cus_PL7Erased01", &[7, 7, 7]).await;
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id) VALUES ($1, $2, 'cus_PL7Live01')",
    )
    .bind(Uuid::now_v7())
    .bind(source.id)
    .execute(w.test.admin())
    .await
    .unwrap();
    sqlx::query("INSERT INTO revenue.pii_key (source_id, stripe_customer_id, key_ref, wrapped_key) VALUES ($1, 'cus_PL7Erased01', 'ref', '\\x02')")
        .bind(source.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO revenue.stripe_event (source_id, event_id, event_type, created_at, received_via) \
         VALUES ($1, 'evt_PL7_1', 'customer.created', now(), 'webhook')",
    )
    .bind(source.id)
    .execute(w.test.admin())
    .await
    .unwrap();
    no_warehouse(w).await;
    source.id
}

const NEW_ACCOUNT: &str = "acct_PL7Again01";

async fn reconnect(
    w: &World,
    key: &str,
) -> Result<wrapt_revenue_api::SourceSummary, wrapt_revenue_api::RevenueError> {
    let connection = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_00c0_0777);
    w.integrations
        .add_stripe(connection, NEW_ACCOUNT, &json!({"account_id": NEW_ACCOUNT}));
    // The fence of the finished purge is cleared by the enable that follows it.
    sqlx::query("UPDATE revenue.purge_fence SET purging_since = NULL")
        .execute(w.test.admin())
        .await
        .unwrap();
    wrapt_revenue::service(w.deps.clone())
        .create_source(
            &w.cx(admin(&[DataClass::Revenue])),
            CreateSource {
                connection_id: connection,
                key: Some(key.to_owned()),
                label: None,
                project: None,
            },
        )
        .await
}

async fn key_of(w: &World, id: Uuid) -> String {
    sqlx::query_scalar("SELECT key FROM revenue.source WHERE id = $1")
        .bind(id)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_purged_source_key_can_be_connected_again() {
    let w = World::new().await;
    let old = demo_with_history(&w).await;
    run(&w).await.unwrap();
    let kept = key_of(&w, old).await;
    assert!(regex_match(&w, &kept).await, "kept key {kept}");

    let again = reconnect(&w, "demo").await.unwrap();
    assert_eq!(again.key, "demo");
    assert_ne!(again.id, old);

    // A second purge attempt leaves the finished tombstone's key alone.
    sqlx::query("UPDATE revenue.source SET warehouse_id = 'purged:' || id::text")
        .execute(w.test.admin())
        .await
        .unwrap();
    run(&w).await.unwrap();
    assert_eq!(key_of(&w, old).await, kept);
    w.test.close().await.unwrap();
}

async fn regex_match(w: &World, key: &str) -> bool {
    sqlx::query_scalar("SELECT $1 ~ $2")
        .bind(key)
        .bind(TOMBSTONE_KEY)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn source_id_tables(w: &World) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.columns \
         WHERE table_schema = 'revenue' AND column_name = 'source_id' ORDER BY 1",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn history_from_before_the_purge_does_not_come_back() {
    let w = World::new().await;
    let old = demo_with_history(&w).await;
    run(&w).await.unwrap();
    let new = reconnect(&w, "demo").await.unwrap().id;

    for table in source_id_tables(&w).await {
        let sql = format!("SELECT count(*) FROM revenue.{table} WHERE source_id = $1");
        let old_rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.clone()))
            .bind(old)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
        if table != "privacy_tombstone" {
            assert_eq!(old_rows, 0, "{table} still references the old source");
        }
        let new_rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(new)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
        if !matches!(table.as_str(), "seat_setting" | "privacy_tombstone") {
            assert_eq!(new_rows, 0, "{table}: the new source starts empty");
        }
    }
    assert_eq!(
        count(&w, "SELECT count(*) FROM revenue.customer_link").await,
        0
    );
    assert_eq!(count(&w, "SELECT count(*) FROM revenue.pii_key").await, 0);
    assert_eq!(
        count(&w, "SELECT count(*) FROM revenue.stripe_event").await,
        0
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_erased_customer_stays_erased_under_the_new_source() {
    let w = World::new().await;
    let old = demo_with_history(&w).await;
    run(&w).await.unwrap();
    let new = reconnect(&w, "demo").await.unwrap().id;

    // The lookups of mapping, archive and replay all read `privacy_tombstone` by source id.
    let erased: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revenue.privacy_tombstone WHERE source_id = $1 AND stripe_customer_id = 'cus_PL7Erased01')",
    )
    .bind(new)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(erased, "the customer is erased under the new source");
    let salt: Vec<u8> =
        sqlx::query_scalar("SELECT salt FROM revenue.privacy_tombstone WHERE source_id = $1")
            .bind(new)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(salt, vec![7, 7, 7]);
    let same: bool = sqlx::query_scalar(
        "SELECT n.erased_at = o.erased_at AND n.mutations_issued_at IS NOT NULL AND n.mutations_issued_at = o.mutations_issued_at \
         FROM revenue.privacy_tombstone n, revenue.privacy_tombstone o WHERE n.source_id = $1 AND o.source_id = $2",
    )
    .bind(new)
    .bind(old)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(same, "erased_at and mutations_issued_at are copied");
    // The old ledger row stays.
    assert_eq!(
        count(&w, "SELECT count(*) FROM revenue.privacy_tombstone").await,
        2
    );
    w.test.close().await.unwrap();
}

fn candidate(id: Uuid, n: u8) -> String {
    format!("(SELECT 'purged_' || substr(md5('{id}' || ':' || '{n}'), 1, 24))")
}

#[tokio::test]
async fn a_squatted_or_colliding_tombstone_key_does_not_block_the_purge() {
    let w = World::new().await;
    // Two retained sources, a collides with b's tombstone, c is squatted by a live source.
    let a = w.bare_source("alpha").await.id;
    let b = w.bare_source("beta").await.id;
    let c = w.bare_source("gamma").await.id;
    let squatter = w.bare_source("squat").await.id;
    for id in [a, b, c] {
        erase(&w, id, "cus_PL7Erased01", &[1]).await;
    }
    let text = |sql: String| {
        let w = &w;
        async move {
            sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
                .fetch_one(w.test.admin())
                .await
                .unwrap()
        }
    };
    let a0 = text(format!("SELECT {}", candidate(a, 0))).await;
    let a1 = text(format!("SELECT {}", candidate(a, 1))).await;
    let c0 = text(format!("SELECT {}", candidate(c, 0))).await;
    let b0 = text(format!("SELECT {}", candidate(b, 0))).await;
    // b holds a's attempt-0 candidate (a is handled first, ordered by id), the squatter holds c's.
    for (id, key) in [(b, &a0), (squatter, &c0)] {
        sqlx::query("UPDATE revenue.source SET key = $2 WHERE id = $1")
            .bind(id)
            .bind(key)
            .execute(w.test.admin())
            .await
            .unwrap();
    }
    no_warehouse(&w).await;
    run(&w).await.unwrap();

    assert_eq!(key_of(&w, a).await, a1, "a moves to attempt 1");
    // b held a's candidate without it being b's own, so it is not a finished tombstone: it moves
    // to its own candidate once a has taken attempt 1.
    assert_eq!(key_of(&w, b).await, b0, "b moves to its own candidate");
    assert_eq!(key_of(&w, c).await, c0, "the squatter was deleted first");
    assert_eq!(
        count(&w, "SELECT count(*) FROM revenue.source").await,
        3,
        "the squatter is gone"
    );
    w.test.close().await.unwrap();
}

// ---- more purge cases ----

/// The purged marker is the sanitized account, not the key. After an interrupted
/// purge the sanitized source still has an ordinary key, and a reconnect under another key
/// still gets the tombstones.
#[tokio::test]
async fn a_sanitized_source_with_an_ordinary_key_still_hands_its_tombstones_over() {
    let w = World::new().await;
    let old = w.bare_source("demo").await.id;
    erase(&w, old, "cus_PL7Erased01", &[9, 9]).await;
    sqlx::query(
        "UPDATE revenue.source SET label = 'Purged', stripe_account_id = 'purged:' || id::text, \
           warehouse_id = 'purged:' || id::text WHERE id = $1",
    )
    .bind(old)
    .execute(w.test.admin())
    .await
    .unwrap();
    let new = reconnect(&w, "other").await.unwrap().id;
    let salt: Vec<u8> = sqlx::query_scalar(
        "SELECT salt FROM revenue.privacy_tombstone WHERE source_id = $1 AND stripe_customer_id = 'cus_PL7Erased01'",
    )
    .bind(new)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(salt, vec![9, 9]);
    w.test.close().await.unwrap();
}

/// A user can create a source whose key has the tombstone shape; it is not a finished
/// tombstone and the purge still releases it.
#[tokio::test]
async fn a_user_chosen_key_of_the_tombstone_shape_is_still_released() {
    let w = World::new().await;
    let key = "purged_000000000000000000000000";
    let id = w.bare_source(key).await.id;
    erase(&w, id, "cus_PL7Erased01", &[1]).await;
    no_warehouse(&w).await;
    run(&w).await.unwrap();
    assert_ne!(key_of(&w, id).await, key);
    // The key is free again.
    w.bare_source(key).await;
    w.test.close().await.unwrap();
}

/// A reconnect under a released key must not reuse the warehouse identity, because the
/// graph keeps `stripe:<warehouse_id>:<customer>` reserved after the purge.
#[tokio::test]
async fn a_reconnected_key_gets_a_new_warehouse_identity_and_the_same_customer_can_be_registered() {
    let w = World::new().await;
    let old = w.bare_source("demo").await.id;
    erase(&w, old, "cus_PL7Erased01", &[1]).await;
    sqlx::query(
        "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, currency) \
         VALUES ($1, 'cus_PL7Live01', 100, 'paying', 'usd')",
    )
    .bind(old)
    .execute(w.test.admin())
    .await
    .unwrap();
    let late = wrapt_revenue::LateRevenue::new();
    late.set(w.deps.clone());
    let handlers = wrapt_revenue::apply_handlers(&late);
    let handler = handlers
        .iter()
        .find(|h| h.kind() == "revenue.mapping")
        .unwrap();
    let apply = || async {
        let cx = w.cx(admin(&[DataClass::Revenue]));
        let view = crate::agents::view(
            "revenue.mapping",
            json!({"kind": "mapping", "source": "demo", "customer_id": "cus_PL7Live01", "account_ref": "ns:acct", "evidence": "Fictional."}),
        );
        crate::agents::apply(handler, &cx, &view).await
    };
    apply().await.expect("registered before the purge");
    no_warehouse(&w).await;
    run(&w).await.unwrap();
    let new = reconnect(&w, "demo").await.unwrap().id;
    let warehouse: String =
        sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE id = $1")
            .bind(new)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(warehouse, format!("demo_{}", new.simple()));
    sqlx::query(
        "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, currency) \
         VALUES ($1, 'cus_PL7Live01', 100, 'paying', 'usd')",
    )
    .bind(new)
    .execute(w.test.admin())
    .await
    .unwrap();
    apply()
        .await
        .expect("registered again under the new source");
    w.test.close().await.unwrap();
}
