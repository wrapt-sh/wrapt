//! The schema of ADR-0104 as created by the first migration.

use crate::support::Fx;

#[tokio::test]
async fn every_cm1_table_and_the_cm4_partner_tables_exist() {
    let fx = Fx::new().await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'campaigns' \
         AND table_name NOT LIKE '\\_%' ORDER BY table_name",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    for want in [
        "agent_action",
        "apply_ledger",
        "campaign",
        "campaign_member",
        "goal",
        "lead_link",
        "processed_event",
        "readout",
        "self_report_alias",
        "spend_entry",
        "task_index",
        "template",
        "tracked_link",
    ] {
        assert!(
            tables.iter().any(|t| t == want),
            "{want} missing in {tables:?}"
        );
    }
    for partner in ["partner", "partner_event", "partner_feedback"] {
        assert!(tables.iter().any(|t| t == partner), "{partner} is CM4's");
    }
}

#[tokio::test]
async fn the_standard_columns_are_on_the_campaign() {
    let fx = Fx::new().await;
    let cols: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = 'campaigns' AND table_name = 'campaign'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    for want in [
        "id",
        "number",
        "version",
        "visibility",
        "acl_principals",
        "data_class",
        "created_at",
        "updated_at",
        "created_by",
        "created_via",
        "updated_by",
        "updated_via",
        "archived_at",
        "deleted_at",
    ] {
        assert!(cols.iter().any(|c| c == want), "{want}");
    }
}

#[tokio::test]
async fn the_database_refuses_what_the_domain_forbids() {
    let fx = Fx::new().await;
    let c = fx.draft(&crate::support::member(1), "Schema checks").await;
    let admin = fx.test.admin();
    // A bad slug, a status outside the lifecycle and a budget without a currency.
    for sql in [
        "UPDATE campaigns.campaign SET slug = 'AB' WHERE number = $1",
        "UPDATE campaigns.campaign SET status = 'archived' WHERE number = $1",
        "UPDATE campaigns.campaign SET budget_planned_minor = 5 WHERE number = $1",
        "UPDATE campaigns.campaign SET start_date = '2026-12-01', end_date = '2026-11-01' WHERE number = $1",
    ] {
        let number: i64 = c.key.trim_start_matches("MC-").parse().unwrap();
        assert!(
            sqlx::query(sql).bind(number).execute(admin).await.is_err(),
            "{sql}"
        );
    }
}

#[tokio::test]
async fn a_window_can_be_taken_or_waived_only_once() {
    let fx = Fx::new().await;
    let c = fx
        .draft(&crate::support::member(1), "Readout windows")
        .await;
    let admin = fx.test.admin();
    let insert = |id: uuid::Uuid, kind: &'static str| {
        let (cid, author) = (c.id, crate::support::user(1));
        async move {
            sqlx::query(
                "INSERT INTO campaigns.readout (id, campaign_id, window_key, kind, taken_at, author_id, created_at, base_date) \
                 VALUES ($1, $2, 'launch_30', $3, now(), $4, now(), '2026-11-01')",
            )
            .bind(id)
            .bind(cid.as_uuid())
            .bind(kind)
            .bind(author.as_uuid())
            .execute(admin)
            .await
        }
    };
    insert(uuid::Uuid::now_v7(), "human").await.unwrap();
    assert!(insert(uuid::Uuid::now_v7(), "waiver").await.is_err());
    insert(uuid::Uuid::now_v7(), "agent_draft").await.unwrap();
}

// ---- CM6a: the ad-spend import tables ---------------------

/// The previous binary's spend insert and select, frozen (N-1): the new column is nullable with no
/// default, so they work unchanged. Do not edit them to fit a later schema.
const FROZEN_N1_SPEND_INSERT: &str = "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, \
     amount_minor, currency, channel, note, source, history, version, created_by, created_at, updated_at) \
     VALUES ($1, $2, '2026-11-01', 500, 'USD', 'ads', 'old', 'manual', '[]', 1, $3, now(), now())";
const FROZEN_N1_SPEND_SELECT: &str = "SELECT id, campaign_id, spent_on, amount_minor, currency, channel, \
     note, invoice_url, source, import_run, history, version, created_by, created_at, updated_at \
     FROM campaigns.spend_entry WHERE campaign_id = $1";

#[tokio::test]
async fn the_ad_spend_import_tables_exist() {
    let fx = Fx::new().await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'campaigns' \
         AND table_name NOT LIKE '\\_%' ORDER BY table_name",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    for want in [
        "ad_account",
        "platform_object",
        "ad_mapping",
        "ad_spend_day",
        "ad_stage_day",
        "ad_reach_window",
        "import_run",
    ] {
        assert!(
            tables.iter().any(|t| t == want),
            "{want} missing in {tables:?}"
        );
    }
}

#[tokio::test]
async fn the_frozen_n1_spend_statements_still_work() {
    let fx = Fx::new().await;
    let c = fx.draft(&crate::support::member(1), "N-1 spend").await;
    let admin = fx.test.admin();
    sqlx::query(FROZEN_N1_SPEND_INSERT)
        .bind(uuid::Uuid::now_v7())
        .bind(c.id.as_uuid())
        .bind(crate::support::user(1).as_uuid())
        .execute(admin)
        .await
        .unwrap();
    let rows = sqlx::query(FROZEN_N1_SPEND_SELECT)
        .bind(c.id.as_uuid())
        .fetch_all(admin)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let key: Option<String> = sqlx::query_scalar(
        "SELECT ad_spend_day_key FROM campaigns.spend_entry WHERE campaign_id = $1",
    )
    .bind(c.id.as_uuid())
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(key, None, "an old-style row has no day key");
}

/// Inserts an account, an object and returns `(account, object)` ids.
async fn account_and_object(admin: &sqlx::PgPool) -> (uuid::Uuid, uuid::Uuid) {
    let (account, object) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    sqlx::query(
        "INSERT INTO campaigns.ad_account (id, connection_ref, platform, platform_account_id, name, \
         currency, timezone, created_at, updated_at) \
         VALUES ($1, $2, 'meta', 'act_1', 'Example account', 'USD', 'America/New_York', now(), now())",
    )
    .bind(account)
    .bind(uuid::Uuid::now_v7())
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO campaigns.platform_object (id, ad_account_id, platform_object_id, kind, name, \
         first_seen_at, last_seen_at) VALUES ($1, $2, '9001', 'campaign', 'Spring', now(), now())",
    )
    .bind(object)
    .bind(account)
    .execute(admin)
    .await
    .unwrap();
    (account, object)
}

async fn insert_day(
    admin: &sqlx::PgPool,
    object: uuid::Uuid,
    version: i64,
    superseded: bool,
) -> Result<sqlx::postgres::PgQueryResult, sqlx::Error> {
    sqlx::query(
        "INSERT INTO campaigns.ad_spend_day (id, platform_object_id, date, version, amount_minor, \
         currency, superseded_at, created_at) \
         VALUES ($1, $2, '2026-11-20', $3, 100, 'USD', CASE WHEN $4 THEN now() END, now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(object)
    .bind(version)
    .bind(superseded)
    .execute(admin)
    .await
}

#[tokio::test]
async fn an_account_starts_off_and_is_unique_per_project_and_platform_account() {
    let fx = Fx::new().await;
    let admin = fx.test.admin();
    let (account, _) = account_and_object(admin).await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM campaigns.ad_account WHERE id = $1")
            .bind(account)
            .fetch_one(admin)
            .await
            .unwrap();
    assert_eq!(status, "off");
    // The same platform account again, with no project on both: refused.
    let dup = sqlx::query(
        "INSERT INTO campaigns.ad_account (id, connection_ref, platform, platform_account_id, \
         currency, timezone, created_at, updated_at) \
         VALUES ($1, $2, 'meta', 'act_1', 'USD', 'UTC', now(), now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(uuid::Uuid::now_v7())
    .execute(admin)
    .await;
    assert!(dup.is_err(), "one row per (project, platform, account)");
    // A status outside the list is refused.
    assert!(
        sqlx::query("UPDATE campaigns.ad_account SET status = 'broken' WHERE id = $1")
            .bind(account)
            .execute(admin)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn only_one_current_row_exists_per_object_and_day() {
    let fx = Fx::new().await;
    let admin = fx.test.admin();
    let (_, object) = account_and_object(admin).await;
    insert_day(admin, object, 1, false).await.unwrap();
    assert!(
        insert_day(admin, object, 2, false).await.is_err(),
        "a second current row for the same day is refused"
    );
    sqlx::query("UPDATE campaigns.ad_spend_day SET superseded_at = now() WHERE version = 1")
        .execute(admin)
        .await
        .unwrap();
    insert_day(admin, object, 2, false).await.unwrap();
    assert!(
        insert_day(admin, object, 2, true).await.is_err(),
        "(object, date, version) is unique"
    );
    insert_day(admin, object, 3, true).await.unwrap();
}

#[tokio::test]
async fn an_imported_entry_links_to_one_day_and_the_key_is_unique() {
    let fx = Fx::new().await;
    let admin = fx.test.admin();
    let c = fx.draft(&crate::support::member(1), "Day key").await;
    let (_, object) = account_and_object(admin).await;
    let key = format!("{object}:2026-11-20");
    let insert = |key: String| {
        let (cid, author) = (c.id, crate::support::user(1));
        async move {
            sqlx::query(
                "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, amount_minor, currency, \
                 source, ad_spend_day_key, created_by, created_at, updated_at) \
                 VALUES ($1, $2, '2026-11-20', 100, 'USD', 'import', $3, $4, now(), now())",
            )
            .bind(uuid::Uuid::now_v7())
            .bind(cid.as_uuid())
            .bind(key)
            .bind(author.as_uuid())
            .execute(admin)
            .await
        }
    };
    insert(key.clone()).await.unwrap();
    assert!(insert(key).await.is_err(), "one entry per day key");
    assert!(
        insert("not-a-key".to_owned()).await.is_err(),
        "the key must be `<uuid>:<date>`"
    );
}

#[tokio::test]
async fn one_open_run_per_account_and_kind_and_one_mapping_per_object() {
    let fx = Fx::new().await;
    let admin = fx.test.admin();
    let c = fx.draft(&crate::support::member(1), "Mapping").await;
    let (account, object) = account_and_object(admin).await;
    let run = |status: &'static str| async move {
        sqlx::query(
            "INSERT INTO campaigns.import_run (id, ad_account_id, kind, status, window_from, window_to, requested_at) \
             VALUES ($1, $2, 'daily', $3, '2026-11-01', '2026-11-28', now())",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(account)
        .bind(status)
        .execute(admin)
        .await
    };
    run("requested").await.unwrap();
    assert!(
        run("running").await.is_err(),
        "a non-finished run of the kind exists"
    );
    run("completed").await.unwrap();
    run("failed").await.unwrap();

    let map = |how: &'static str| {
        let (cid, author) = (c.id, crate::support::user(1));
        async move {
            sqlx::query(
                "INSERT INTO campaigns.ad_mapping (id, platform_object_id, campaign_id, how, created_by, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, $5, now(), now())",
            )
            .bind(uuid::Uuid::now_v7())
            .bind(object)
            .bind(cid.as_uuid())
            .bind(how)
            .bind(author.as_uuid())
            .execute(admin)
            .await
        }
    };
    map("manual").await.unwrap();
    assert!(map("utm").await.is_err(), "an object has one mapping");
}

#[tokio::test]
async fn deleting_an_account_removes_its_objects_runs_and_days() {
    let fx = Fx::new().await;
    let admin = fx.test.admin();
    let (account, object) = account_and_object(admin).await;
    insert_day(admin, object, 1, false).await.unwrap();
    sqlx::query("DELETE FROM campaigns.ad_account WHERE id = $1")
        .bind(account)
        .execute(admin)
        .await
        .unwrap();
    for (table, sql) in [
        (
            "platform_object",
            "SELECT count(*) FROM campaigns.platform_object",
        ),
        (
            "ad_spend_day",
            "SELECT count(*) FROM campaigns.ad_spend_day",
        ),
    ] {
        let n: i64 = sqlx::query_scalar(sql).fetch_one(admin).await.unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `campaigns` table.
#[tokio::test]
async fn campaigns_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: &[(&str, &[&str])] = &[
        (
            "campaigns.agent_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
        (
            "campaigns.agent_action",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
        (
            "campaigns.ad_stage_day",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=5000",
                "fillfactor=70",
            ],
        ),
        (
            "campaigns.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
        ),
        (
            "campaigns.ad_account",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "campaigns.platform_object",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "campaigns.import_run",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "campaigns.ad_spend_day",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "campaigns.ad_reach_window",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "campaigns.task_index",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        assert_eq!(options, *expected, "{table}");
    }
}
