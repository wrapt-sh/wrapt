//! The `revenue_dict` push (plan DT7c D10, task E1). Needs `WRAPT_TEST_CLICKHOUSE_*` (the tests
//! skip without it, and fail under `CI`).

use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_revenue::dict::{DictTable, enqueue_push};

use crate::archive::world;
use crate::support::World;

async fn tx(w: &World) -> Tx {
    Tx::begin(&w.deps.db, wrapt_revenue::SCHEMA, &w.system_cx())
        .await
        .unwrap()
}

/// Runs `sql` (with `source` as `$1`) and the enqueue in one transaction, like a service would.
pub(crate) async fn change(w: &World, table: DictTable, sql: &'static str, source: Uuid) {
    let mut t = tx(w).await;
    sqlx::query(sql)
        .bind(source)
        .execute(&mut *t)
        .await
        .unwrap();
    enqueue_push(&w.deps, &mut t, table).await.unwrap();
    t.commit().await.unwrap();
}

async fn dirty(w: &World) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT dirty_since IS NOT NULL FROM revenue.build_state")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn clean(w: &World) {
    sqlx::query("UPDATE revenue.build_state SET dirty_since = NULL")
        .execute(w.test.admin())
        .await
        .unwrap();
}

pub(crate) async fn final_rows(w: &World, table: &str, cols: &str) -> Vec<String> {
    let ch = w.ch.as_ref().unwrap();
    ch.strings(&format!(
        "SELECT formatRowNoNewline('JSONEachRow', {cols}) FROM {}.{table} FINAL ORDER BY ALL",
        ch.dbs.get("revenue_dict").unwrap()
    ))
    .await
}

pub(crate) async fn reload(w: &World, dict: &str) {
    let ch = w.ch.as_ref().unwrap();
    ch.handle
        .client()
        .query_raw(&format!(
            "SYSTEM RELOAD DICTIONARY {}.{dict}",
            ch.dbs.get("revenue_dict").unwrap()
        ))
        .execute()
        .await
        .unwrap();
}

pub(crate) const SEAT_INSERT: &str = "INSERT INTO revenue.seat_setting (source_id, seat_metadata_key, unlimited_free_threshold, version) VALUES ($1, 'plan_name', 500, 3)";

#[tokio::test]
async fn a_seat_setting_change_is_pushed_with_its_version_and_marks_the_build_dirty() {
    let w = world!("dict_seat");
    let source = w.bare_source("dt7c").await;
    clean(&w).await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    assert!(dirty(&w).await);
    w.run_jobs(false).await;
    let rows = final_rows(
        &w,
        "seat_settings",
        "source_id, seat_metadata_key, unlimited_free_threshold, version, is_deleted",
    )
    .await;
    assert_eq!(
        rows,
        [
            r#"{"source_id":"dt7c","seat_metadata_key":"plan_name","unlimited_free_threshold":500,"version":3,"is_deleted":0}"#
        ]
    );
    reload(&w, "seat_settings_dict").await;
    let ch = w.ch.as_ref().unwrap();
    let key = ch
        .strings(&format!(
            "SELECT dictGetString('{}.seat_settings_dict', 'seat_metadata_key', 'dt7c')",
            ch.dbs.get("revenue_dict").unwrap()
        ))
        .await;
    assert_eq!(key, ["plan_name"]);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_removed_row_is_pushed_as_deleted_and_the_dictionary_drops_it() {
    let w = world!("dict_delete");
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    w.run_jobs(false).await;
    change(
        &w,
        DictTable::SeatSettings,
        "DELETE FROM revenue.seat_setting WHERE source_id = $1",
        source.id,
    )
    .await;
    w.run_jobs(false).await;
    let ch = w.ch.as_ref().unwrap();
    let db = ch.dbs.get("revenue_dict").unwrap().to_owned();
    let raw = ch
        .strings(&format!(
            "SELECT concat(toString(is_deleted), ':', toString(version)) FROM {db}.seat_settings"
        ))
        .await;
    assert!(raw.contains(&"1:4".to_owned()), "{raw:?}");
    reload(&w, "seat_settings_dict").await;
    let found = ch
        .strings(&format!(
            "SELECT toString(dictHas('{db}.seat_settings_dict', 'dt7c'))"
        ))
        .await;
    assert_eq!(found, ["0"]);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_soft_deleted_price_override_is_deleted_in_the_dictionary_and_marks_dirty() {
    let w = world!("dict_price");
    let source = w.bare_source("dt7c").await;
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO revenue.price_override (id, source_id, price_id, override_category) VALUES ($1, $2, 'price_DT7c01', 'team')")
        .bind(id)
        .bind(source.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    clean(&w).await;
    change(
        &w,
        DictTable::PriceOverrides,
        "SELECT 1 WHERE $1::uuid IS NOT NULL",
        source.id,
    )
    .await;
    assert!(
        dirty(&w).await,
        "a price override change marks the build dirty"
    );
    w.run_jobs(false).await;
    reload(&w, "price_overrides_dict").await;
    let ch = w.ch.as_ref().unwrap();
    let db = ch.dbs.get("revenue_dict").unwrap().to_owned();
    let q = format!(
        "SELECT dictGetString('{db}.price_overrides_dict', 'override_category', ('dt7c', 'price_DT7c01'))"
    );
    assert_eq!(ch.strings(&q).await, ["team"]);
    clean(&w).await;
    sqlx::query(
        "UPDATE revenue.price_override SET deleted_at = now(), version = version + 1 WHERE id = $1",
    )
    .bind(id)
    .execute(w.test.admin())
    .await
    .unwrap();
    change(
        &w,
        DictTable::PriceOverrides,
        "SELECT 1 WHERE $1::uuid IS NOT NULL",
        source.id,
    )
    .await;
    w.run_jobs(false).await;
    reload(&w, "price_overrides_dict").await;
    assert_eq!(ch.strings(&q).await, [""]);
    assert!(dirty(&w).await);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_mrr_override_is_pushed_and_marks_the_build_dirty() {
    let w = world!("dict_mrr");
    let source = w.bare_source("dt7c").await;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.mrr_override (id, source_id, stripe_subscription_id, stripe_customer_id, mrr_cents, currency, effective_from, effective_to, reason, version)
         VALUES ($1, $2, 'sub_DT7c01', 'cus_DT7cAcme01', 4200, 'usd', '2026-01-01T00:00:00Z', NULL, 'invoiced by hand', 2)",
    )
    .bind(id)
    .bind(source.id)
    .execute(w.test.admin())
    .await
    .unwrap();
    clean(&w).await;
    change(
        &w,
        DictTable::MrrOverrides,
        "SELECT 1 WHERE $1::uuid IS NOT NULL",
        source.id,
    )
    .await;
    assert!(dirty(&w).await);
    w.run_jobs(false).await;
    let rows = final_rows(
        &w,
        "subscription_mrr_overrides",
        "source_id, id, stripe_subscription_id, stripe_customer_id, mrr_cents, currency, toUnixTimestamp(effective_from) AS f, effective_to, version, is_deleted",
    )
    .await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(row["id"], id.to_string());
    assert_eq!(row["stripe_subscription_id"], "sub_DT7c01");
    assert_eq!(row["mrr_cents"], 4200);
    assert_eq!(row["version"], 2);
    assert!(row["effective_to"].is_null());
    assert_eq!(row["f"], 1_767_225_600);
    assert!(
        !row.to_string().contains("invoiced by hand"),
        "no reason text is pushed"
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_exclusion_is_pushed_and_marks_the_build_dirty() {
    let w = world!("dict_exclusion");
    let source = w.bare_source("dt7c").await;
    sqlx::query("INSERT INTO revenue.exclusion (id, source_id, pattern, note) VALUES ($1, $2, '%@test.example', 'internal')")
        .bind(Uuid::now_v7())
        .bind(source.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    clean(&w).await;
    change(
        &w,
        DictTable::Exclusions,
        "SELECT 1 WHERE $1::uuid IS NOT NULL",
        source.id,
    )
    .await;
    assert!(dirty(&w).await);
    w.run_jobs(false).await;
    let rows = final_rows(&w, "exclusions", "source_id, pattern, is_deleted").await;
    assert_eq!(
        rows,
        [r#"{"source_id":"dt7c","pattern":"%@test.example","is_deleted":0}"#]
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_full_push_is_idempotent() {
    let w = world!("dict_full");
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    sqlx::query(
        "INSERT INTO revenue.exclusion (id, source_id, pattern) VALUES ($1, $2, 'a@b.example')",
    )
    .bind(Uuid::now_v7())
    .bind(source.id)
    .execute(w.test.admin())
    .await
    .unwrap();
    w.run_jobs(false).await;
    wrapt_revenue::dict::push_all(&w.deps).await.unwrap();
    let cols = "source_id, pattern, version, is_deleted";
    let seat = "source_id, seat_metadata_key, unlimited_free_threshold, version, is_deleted";
    let before = (
        final_rows(&w, "seat_settings", seat).await,
        final_rows(&w, "exclusions", cols).await,
    );
    for _ in 0..2 {
        wrapt_revenue::dict::push_all(&w.deps).await.unwrap();
    }
    let after = (
        final_rows(&w, "seat_settings", seat).await,
        final_rows(&w, "exclusions", cols).await,
    );
    assert_eq!(before, after);
    assert_eq!(before.1.len(), 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_closed_customer_link_is_pushed_as_deleted_and_the_dictionary_drops_it() {
    let w = world!("dict_links");
    let source = w.bare_source("dt7c").await;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_ref, account_method, account_confidence, valid_from)
         VALUES ($1, $2, 'cus_DT7cAcme01', 'acct:DT7c-acme', 'manual', 1, '2026-01-01T00:00:00Z')",
    )
    .bind(id)
    .bind(source.id)
    .execute(w.test.admin())
    .await
    .unwrap();
    change(
        &w,
        DictTable::CustomerLinks,
        "SELECT 1 WHERE $1::uuid IS NOT NULL",
        source.id,
    )
    .await;
    w.run_jobs(false).await;
    reload(&w, "customer_links_dict").await;
    let ch = w.ch.as_ref().unwrap();
    let db = ch.dbs.get("revenue_dict").unwrap().to_owned();
    let q = format!(
        "SELECT dictGetString('{db}.customer_links_dict', 'account_ref', ('dt7c', 'cus_DT7cAcme01'))"
    );
    assert_eq!(ch.strings(&q).await, ["acct:DT7c-acme"]);
    // The link closes (a history row is kept in Postgres); no current row is left.
    change(
        &w,
        DictTable::CustomerLinks,
        "UPDATE revenue.customer_link SET valid_to = now() WHERE source_id = $1",
        source.id,
    )
    .await;
    w.run_jobs(false).await;
    reload(&w, "customer_links_dict").await;
    assert_eq!(ch.strings(&q).await, [""]);
    let versions = ch
        .strings(&format!(
            "SELECT toString(max(version)) FROM {db}.customer_links WHERE stripe_customer_id = 'cus_DT7cAcme01'"
        ))
        .await;
    let min = ch
        .strings(&format!(
            "SELECT toString(min(version)) FROM {db}.customer_links WHERE stripe_customer_id = 'cus_DT7cAcme01'"
        ))
        .await;
    assert!(versions[0].parse::<u64>().unwrap() > min[0].parse::<u64>().unwrap());
    w.test.close().await.unwrap();
}

// ---- PJ7 T7: the source to project dictionary (ADR-0112) --------------------------------------

async fn project_row(w: &World, slug: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(w.test.admin())
        .await
        .unwrap();
    id
}

async fn source_project_of(w: &World, key: &str) -> String {
    reload(w, "source_project_dict").await;
    let ch = w.ch.as_ref().unwrap();
    ch.strings(&format!(
        "SELECT toString(dictGetOrDefault('{}.source_project_dict', 'project_id', '{key}', toUUID('00000000-0000-0000-0000-000000000000')))",
        ch.dbs.get("revenue_dict").unwrap()
    ))
    .await
    .remove(0)
}

#[tokio::test]
async fn a_source_is_pushed_with_its_project_and_a_move_updates_it_on_the_next_push() {
    let w = world!("dict_source_project");
    let a = project_row(&w, "alpha").await;
    let b = project_row(&w, "beta").await;
    let one = w.bare_source("dt7a").await;
    let two = w.bare_source("dt7b").await;
    sqlx::query("UPDATE revenue.source SET project_id = $2 WHERE id = $1")
        .bind(one.id)
        .bind(a)
        .execute(w.test.admin())
        .await
        .unwrap();
    // `two` has no project yet: it reads as the first project.
    clean(&w).await;
    change(
        &w,
        DictTable::SourceProject,
        "SELECT 1 WHERE $1::uuid IS NOT NULL",
        one.id,
    )
    .await;
    assert!(
        !dirty(&w).await,
        "no dbt model reads source_project: a project change must not trigger a build"
    );
    w.run_jobs(false).await;
    assert_eq!(source_project_of(&w, "dt7a").await, a.to_string());
    assert_eq!(
        source_project_of(&w, "dt7b").await,
        wrapt_projects_api::DEFAULT_PROJECT_ID.to_string()
    );
    // A project move: Postgres changes, the next push updates the dictionary.
    sqlx::query("UPDATE revenue.source SET project_id = $2 WHERE id = $1")
        .bind(one.id)
        .bind(b)
        .execute(w.test.admin())
        .await
        .unwrap();
    change(
        &w,
        DictTable::SourceProject,
        "SELECT 1 WHERE $1::uuid IS NOT NULL",
        two.id,
    )
    .await;
    w.run_jobs(false).await;
    assert_eq!(source_project_of(&w, "dt7a").await, b.to_string());
    // The pushed record accepts the new table name (the CHECK list).
    let recorded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM revenue.dict_pushed WHERE table_name = 'source_project'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(recorded, 2);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_full_push_writes_sources_created_without_a_push() {
    let w = world!("dict_source_connect");
    let source = w.bare_source("dt7c").await;
    // The full schedule writes the sources that were created without a push (the seed's demo
    // source); the project is the first project.
    wrapt_revenue::dict::push_all(&w.deps).await.unwrap();
    assert_eq!(
        source_project_of(&w, &source.key).await,
        wrapt_projects_api::DEFAULT_PROJECT_ID.to_string()
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_clickhouse_migrations_add_tables_and_leave_raw_stripe_and_marts_alone() {
    let w = world!("dict_source_project_schema");
    let ch = w.ch.as_ref().unwrap();
    let dict_db = ch.dbs.get("revenue_dict").unwrap().to_owned();
    let columns = ch
        .strings(&format!(
            "SELECT groupConcat(',')(name || ' ' || type) FROM (SELECT name, type FROM system.columns WHERE database = '{dict_db}' AND table = 'source_project' ORDER BY position)"
        ))
        .await;
    assert_eq!(
        columns,
        [
            "source_id String,project_id UUID,version UInt64,is_deleted UInt8,updated_at DateTime64(3, 'UTC')"
        ]
    );
    let engine = ch
        .strings(&format!(
            "SELECT engine_full FROM system.tables WHERE database = '{dict_db}' AND name = 'source_project'"
        ))
        .await;
    assert!(
        engine[0].starts_with("ReplacingMergeTree(version, is_deleted)"),
        "{engine:?}"
    );
    assert!(engine[0].contains("ORDER BY source_id"), "{engine:?}");
    // Additive only: no revenue ClickHouse migration alters or rewrites an existing table.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../clickhouse/migrations");
    let newest = std::fs::read_to_string(dir.join("20261113130000_source_project.sql")).unwrap();
    let upper = newest.to_ascii_uppercase();
    for forbidden in ["ALTER TABLE", "DROP ", "TRUNCATE", "INSERT INTO", "RENAME"] {
        assert!(
            !upper.contains(forbidden),
            "{forbidden} in the source_project migration"
        );
    }
    w.test.close().await.unwrap();
}
