//! The CP1 pricing migration (ADR-0111): new columns and tables, the ladder, N-1 safety.

use sqlx::Row;
use uuid::Uuid;
use wrapt_testkit::TestDb;

const MIGRATION: &str = include_str!("../../migrations/20261112183709_pricing.sql");
const SYSTEM: &str = "00000000-0000-7000-8000-000000000001";
const PIPELINE: &str = "019a1000-0000-7000-8000-000000000001";

async fn stage_pcts(test: &TestDb, pipeline: &str) -> Vec<(String, i32)> {
    sqlx::query(
        "SELECT key, win_probability_pct FROM crm.stage WHERE pipeline_id = $1::uuid ORDER BY position",
    )
    .bind(pipeline)
    .fetch_all(test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("key"), r.get("win_probability_pct")))
    .collect()
}

/// The `ValueMode` reader of the previous binary (CP3c release 1): it knows three values.
fn previous_reader(value: &str) -> bool {
    matches!(value, "manual" | "per_unit" | "stripe")
}

#[tokio::test]
async fn the_first_pipeline_gets_the_ladder_and_assumes_no_pricing_model() {
    let test = TestDb::new().await.unwrap();
    assert_eq!(
        stage_pcts(&test, PIPELINE).await,
        [
            ("inbound".to_owned(), 10),
            ("contacted".to_owned(), 35),
            ("demo".to_owned(), 55),
            ("pilot".to_owned(), 80),
            ("won".to_owned(), 100),
            ("lost".to_owned(), 0),
        ]
    );
    let row = sqlx::query(
        "SELECT value_mode, unit_field_key, unit_field_entity, unit_label, \
         unit_label_plural, include_one_time FROM crm.pipeline",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    // `pricing_drop.rs` covers a pipeline that had the legacy `per_unit` rule.
    assert_eq!(row.get::<String, _>("value_mode"), "manual");
    assert_eq!(row.get::<Option<String>, _>("unit_field_key"), None);
    assert_eq!(row.get::<String, _>("unit_field_entity"), "company");
    assert_eq!(row.get::<String, _>("unit_label"), "unit");
    assert_eq!(row.get::<String, _>("unit_label_plural"), "units");
    assert!(!row.get::<bool, _>("include_one_time"));
}

#[tokio::test]
async fn the_previous_reader_reads_every_migrated_pipeline() {
    let test = TestDb::new().await.unwrap();
    let modes: Vec<String> = sqlx::query_scalar("SELECT value_mode FROM crm.pipeline")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert!(!modes.is_empty());
    assert!(modes.iter().all(|m| previous_reader(m)));
}

#[tokio::test]
async fn the_check_accepts_stripe_and_nothing_else() {
    let test = TestDb::new().await.unwrap();
    sqlx::query("UPDATE crm.pipeline SET value_mode = 'stripe'")
        .execute(test.admin())
        .await
        .unwrap();
    assert!(
        sqlx::query("UPDATE crm.pipeline SET value_mode = 'other'")
            .execute(test.admin())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_migration_touches_no_deal_value() {
    // The only statements on crm.deal are the new columns (every value stays as it was).
    for line in MIGRATION.lines().filter(|l| l.contains("crm.deal ")) {
        assert!(
            line.trim_start().starts_with("ALTER TABLE crm.deal")
                || line.contains("REFERENCES")
                || line.trim_start().starts_with("--")
                || line.contains("FROM crm.deal")
                || line.contains("JOIN crm.deal")
                || line.contains("INSERT INTO crm.deal_")
                || line.contains("ON crm.deal"),
            "unexpected statement on crm.deal: {line}"
        );
    }
    assert!(!MIGRATION.contains("UPDATE crm.deal"));
    assert!(!MIGRATION.contains("value_cents"));
}

/// Inserts a pipeline with `n` open stages (probability 0 as a stage the previous binary adds).
async fn pipeline_with(test: &TestDb, slug: &str, open: usize) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO crm.pipeline (id, slug, name, value_mode, project_id) VALUES ($1, $2, $2, 'manual', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(slug)
    .execute(test.admin())
    .await
    .unwrap();
    let mut kinds: Vec<(String, &str)> = (0..open).map(|i| (format!("s{i}"), "open")).collect();
    kinds.push(("won".into(), "won"));
    kinds.push(("lost".into(), "lost"));
    for (position, (key, kind)) in kinds.iter().enumerate() {
        sqlx::query(
            "INSERT INTO crm.stage (id, pipeline_id, key, name, position, kind) VALUES ($1, $2, $3, $3, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(key)
        .bind(i64::try_from(position).unwrap())
        .bind(*kind)
        .execute(test.admin())
        .await
        .unwrap();
    }
    id
}

#[tokio::test]
async fn the_ladder_sql_gives_the_ladder_for_one_two_and_six_open_stages() {
    let test = TestDb::new().await.unwrap();
    let from = MIGRATION.find("UPDATE crm.stage s SET").unwrap();
    let to = MIGRATION[from..].find(";\n").unwrap() + from + 1;
    let ladder = &MIGRATION[from..to];
    let mut ids = Vec::new();
    for (slug, n) in [("one", 1), ("two", 2), ("six", 6)] {
        ids.push((pipeline_with(&test, slug, n).await, n));
    }
    sqlx::raw_sql(ladder).execute(test.admin()).await.unwrap();
    let want: [&[i32]; 3] = [&[50], &[10, 80], &[10, 25, 40, 50, 65, 80]];
    for ((id, _), want) in ids.iter().zip(want) {
        let got: Vec<i32> = stage_pcts(&test, &id.to_string())
            .await
            .into_iter()
            .filter(|(k, _)| k.starts_with('s'))
            .map(|(_, p)| p)
            .collect();
        assert_eq!(got, want);
    }
    let _ = SYSTEM;
}

#[tokio::test]
async fn the_new_tables_enforce_their_shape() {
    let test = TestDb::new().await.unwrap();
    let pipeline: Uuid = sqlx::query_scalar("SELECT id FROM crm.pipeline")
        .fetch_one(test.admin())
        .await
        .unwrap();
    for _ in 0..1 {
        sqlx::query("INSERT INTO crm.pipeline_offer (id, pipeline_id, product_id) VALUES ($1, $2, 'prod_a')")
            .bind(Uuid::now_v7())
            .bind(pipeline)
            .execute(test.admin())
            .await
            .unwrap();
    }
    // One whole-product row per product, and one row per price.
    assert!(
        sqlx::query(
            "INSERT INTO crm.pipeline_offer (id, pipeline_id, product_id) VALUES ($1, $2, 'prod_a')"
        )
        .bind(Uuid::now_v7())
        .bind(pipeline)
        .execute(test.admin())
        .await
        .is_err()
    );
    sqlx::query("INSERT INTO crm.pipeline_offer (id, pipeline_id, product_id, price_id) VALUES ($1, $2, 'prod_a', 'price_1')")
        .bind(Uuid::now_v7())
        .bind(pipeline)
        .execute(test.admin())
        .await
        .unwrap();
}
