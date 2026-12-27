//! CP3c release 2 (ADR-0111 "CP3c", ADR-0003 contract step): the migration that drops the legacy
//! per-unit rate and the `per_unit` mode. Each test rebuilds the pre-drop state in a scratch
//! database (the column, the three-value mode CHECK, `pipeline_per_unit_check`, the owner's
//! `per_unit` pipeline at 8000 and its deals), runs the migration SQL, and checks the
//! result. Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::{Value, json};
use sqlx::PgPool;

use crate::pricing_deals::patch;
use crate::pricing_read::world;
use crate::support::{DROP_PER_UNIT, Fx, cmd, member, restore_legacy_pipeline};

/// The owner's data before the migration: `world()` (a priced deal, an override, a one-time deal,
/// a valueless one, a won and a lost) plus D-7, a typed 90000 on a company of 15 seats, on a
/// pipeline rebuilt as `per_unit` at 8000.
async fn legacy_world() -> Fx {
    let fx = world().await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Hollis Freight", "custom": {"seats": 15}, "deal": {}})),
        )
        .await
        .unwrap();
    patch(&fx, "D-7", json!({"value_cents": 90_000}))
        .await
        .unwrap();
    restore_legacy_pipeline(fx.test.admin()).await;
    fx
}

async fn migrate(pool: &PgPool) {
    sqlx::raw_sql(DROP_PER_UNIT).execute(pool).await.unwrap();
}

/// Every deal and price snapshot row, whole.
async fn deal_rows(pool: &PgPool) -> (Vec<Value>, Vec<Value>) {
    let deals = sqlx::query_scalar("SELECT to_jsonb(d) FROM crm.deal d ORDER BY d.number")
        .fetch_all(pool)
        .await
        .unwrap();
    let prices = sqlx::query_scalar(
        "SELECT to_jsonb(dp) FROM crm.deal_price dp ORDER BY dp.deal_id, dp.stripe_price_id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    (deals, prices)
}

async fn has_column(pool: &PgPool) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
         WHERE table_schema = 'crm' AND table_name = 'pipeline' AND column_name = 'unit_price_cents')",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn has_constraint(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conrelid = 'crm.pipeline'::regclass AND conname = $1)",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// T1.1: the helper's state is the one before the migration, and a `stripe` write is accepted there.
#[tokio::test]
async fn before_the_migration_the_pipeline_is_per_unit_with_a_rate() {
    let fx = legacy_world().await;
    let pool = fx.test.admin();
    let (mode, rate): (String, Option<i64>) = sqlx::query_as(
        "SELECT value_mode, unit_price_cents FROM crm.pipeline WHERE slug = 'sales'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((mode.as_str(), rate), ("per_unit", Some(8000)));
    assert!(has_constraint(pool, "pipeline_per_unit_check").await);
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE crm.pipeline SET value_mode = 'stripe'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let (deals, prices) = deal_rows(pool).await;
    assert_eq!(deals.len(), 7);
    assert!(!prices.is_empty());
}

/// T1.2: the column and the per-unit CHECK are gone, nothing is `per_unit`, the pipeline keeps
/// everything else, and the mode CHECK takes `manual` and `stripe` only.
#[tokio::test]
async fn the_migration_drops_the_rate_and_turns_per_unit_into_stripe() {
    let fx = legacy_world().await;
    let pool = fx.test.admin();
    let before: Value = sqlx::query_scalar(
        "SELECT to_jsonb(p) - 'value_mode' - 'unit_price_cents' FROM crm.pipeline p \
         WHERE slug = 'sales'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    migrate(pool).await;
    assert!(!has_column(pool).await, "the column is gone");
    assert!(!has_constraint(pool, "pipeline_per_unit_check").await);
    assert!(!has_constraint(pool, "pipeline_unit_price_cents_check").await);
    let per_unit: i64 =
        sqlx::query_scalar("SELECT count(*) FROM crm.pipeline WHERE value_mode = 'per_unit'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(per_unit, 0);
    let after: Value = sqlx::query_scalar(
        "SELECT to_jsonb(p) - 'value_mode' FROM crm.pipeline p WHERE slug = 'sales'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        after, before,
        "no other column changes, the version included"
    );
    let mode: String =
        sqlx::query_scalar("SELECT value_mode FROM crm.pipeline WHERE slug = 'sales'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(mode, "stripe");
    assert_eq!(after["unit_field_key"], "seats");
    for rejected in ["per_unit", "other"] {
        let error = sqlx::query("UPDATE crm.pipeline SET value_mode = $1")
            .bind(rejected)
            .execute(pool)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("pipeline_value_mode_check"),
            "{rejected}: {error}"
        );
    }
    for accepted in ["manual", "stripe"] {
        sqlx::query("UPDATE crm.pipeline SET value_mode = $1")
            .bind(accepted)
            .execute(pool)
            .await
            .unwrap();
    }
}

/// T1.3: no deal and no price snapshot changes, and the migration has no statement on `crm.deal`.
#[tokio::test]
async fn the_migration_leaves_every_deal_and_price_as_it_was() {
    let fx = legacy_world().await;
    let pool = fx.test.admin();
    let before = deal_rows(pool).await;
    migrate(pool).await;
    assert_eq!(deal_rows(pool).await, before);
    let statements: String = DROP_PER_UNIT
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!statements.contains("crm.deal"), "{statements}");
    assert!(statements.contains("DROP COLUMN unit_price_cents"));
}

/// T1.4: a `manual` and a `stripe` pipeline are untouched; a second `per_unit` pipeline (a legacy
/// row of another project) becomes `stripe` too.
#[tokio::test]
async fn other_pipelines_are_untouched_and_every_per_unit_row_becomes_stripe() {
    let fx = legacy_world().await;
    let pool = fx.test.admin();
    let project: uuid::Uuid =
        sqlx::query_scalar("SELECT project_id FROM crm.pipeline WHERE slug = 'sales'")
            .fetch_one(pool)
            .await
            .unwrap();
    for (slug, mode, field, rate) in [
        ("legacy-sales", "per_unit", Some("seats"), Some(2500_i64)),
        ("manual-sales", "manual", None, None),
        ("stripe-sales", "stripe", Some("seats"), None),
    ] {
        sqlx::query(
            "INSERT INTO crm.pipeline (id, slug, name, value_mode, unit_field_key, \
             unit_price_cents, project_id) VALUES ($1, $2, $2, $3, $4, $5, $6)",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(slug)
        .bind(mode)
        .bind(field)
        .bind(rate)
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    }
    let rows = |pool: PgPool| async move {
        sqlx::query_as::<_, (String, String)>(
            "SELECT slug, value_mode FROM crm.pipeline ORDER BY slug",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let others = |pool: PgPool| async move {
        sqlx::query_scalar::<_, Value>(
            "SELECT to_jsonb(p) FROM crm.pipeline p WHERE slug IN ('manual-sales', 'stripe-sales') \
             ORDER BY slug",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let before = others(pool.clone()).await;
    migrate(pool).await;
    let modes = rows(pool.clone()).await;
    assert_eq!(
        modes,
        [
            ("legacy-sales".to_owned(), "stripe".to_owned()),
            ("manual-sales".to_owned(), "manual".to_owned()),
            ("sales".to_owned(), "stripe".to_owned()),
            ("stripe-sales".to_owned(), "stripe".to_owned()),
        ]
    );
    let after: Vec<Value> = others(pool.clone())
        .await
        .into_iter()
        .map(|mut v| {
            v.as_object_mut().unwrap().remove("unit_price_cents");
            v
        })
        .collect();
    let before: Vec<Value> = before
        .into_iter()
        .map(|mut v| {
            v.as_object_mut().unwrap().remove("unit_price_cents");
            v
        })
        .collect();
    assert_eq!(after, before);
}

// Release 1's runtime statements, copied verbatim.
const R1_LOAD_RULE: &str = "SELECT id, value_mode, unit_field_key, unit_field_entity, \
     include_one_time, project_id FROM crm.pipeline WHERE id = $1";
const R1_READ_RULE: &str = "SELECT value_mode, unit_field_key, unit_field_entity, unit_label, \
     unit_label_plural, include_one_time FROM crm.pipeline WHERE id = $1";
const R1_VIEW_PIPELINE: &str = "SELECT id, slug, name, value_mode, unit_field_key, lost_reasons, \
     lead_user_id, version FROM crm.pipeline WHERE id = $1";
const R1_PROVISION: &str = "INSERT INTO crm.pipeline (id, slug, name, value_mode, lost_reasons, project_id) \
     VALUES ($1, $2, 'Sales', 'manual', \
             ARRAY['No budget', 'Chose a competitor', 'Building in-house', 'No response', 'Not a fit'], $3) \
     ON CONFLICT DO NOTHING RETURNING id";
const R1_SAVE_RULE: &str = "UPDATE crm.pipeline SET value_mode = $2, unit_field_key = $3, unit_field_entity = $4, \
     unit_label = $5, unit_label_plural = $6, include_one_time = $7 WHERE id = $1";
const R1_GUARD: &str = "SELECT count(*) FROM crm.deal d JOIN crm.pipeline p ON p.id = d.pipeline_id \
     WHERE d.deleted_at IS NULL AND NOT d.value_is_manual AND d.value_cents IS NOT NULL \
       AND p.value_mode <> 'manual' \
       AND NOT EXISTS (SELECT 1 FROM crm.deal_price dp WHERE dp.deal_id = d.id)";

/// Release 1's `ValueMode::parse`: it knows `manual`, `per_unit` and `stripe`.
fn release_1_parses(value: &str) -> bool {
    matches!(value, "manual" | "per_unit" | "stripe")
}

/// T1.5: release 1's statements still run against the migrated schema, so a rollback to it works,
/// and its reader accepts every stored mode.
#[tokio::test]
async fn release_1_statements_still_run_after_the_migration() {
    let fx = legacy_world().await;
    let pool = fx.test.admin();
    migrate(pool).await;
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM crm.pipeline WHERE slug = 'sales'")
        .fetch_one(pool)
        .await
        .unwrap();
    for select in [R1_LOAD_RULE, R1_READ_RULE, R1_VIEW_PIPELINE] {
        let rows = sqlx::query(select).bind(id).fetch_all(pool).await.unwrap();
        assert_eq!(rows.len(), 1, "{select}");
    }
    let project: uuid::Uuid =
        sqlx::query_scalar("SELECT project_id FROM crm.pipeline WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
    let made: Option<uuid::Uuid> = sqlx::query_scalar(R1_PROVISION)
        .bind(uuid::Uuid::now_v7())
        .bind("rollback-sales")
        .bind(project)
        .fetch_optional(pool)
        .await
        .unwrap();
    assert!(made.is_some());
    for mode in ["stripe", "manual"] {
        sqlx::query(R1_SAVE_RULE)
            .bind(id)
            .bind(mode)
            .bind("seats")
            .bind("company")
            .bind("seat")
            .bind("seats")
            .bind(false)
            .execute(pool)
            .await
            .unwrap();
    }
    let _: i64 = sqlx::query_scalar(R1_GUARD).fetch_one(pool).await.unwrap();
    let modes: Vec<String> = sqlx::query_scalar("SELECT value_mode FROM crm.pipeline")
        .fetch_all(pool)
        .await
        .unwrap();
    assert!(!modes.is_empty() && modes.iter().all(|m| release_1_parses(m)));
}
