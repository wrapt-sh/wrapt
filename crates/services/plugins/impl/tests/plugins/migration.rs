//! The install-state migration (PL1b, ADR-0115 section 8) on an empty database and on one
//! upgraded from main's schema, plus the frozen N-1 checks (ADR-0003). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use sqlx::{Executor, PgConnection, Row};
use wrapt_db::Schema;
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec, run_all};
use wrapt_testkit::{TestDb, workspace_plan, workspace_root};

/// The plugin ids and versions of `plugins.lock`.
fn lock() -> Vec<(String, String, String)> {
    let text = std::fs::read_to_string(workspace_root().join("plugins.lock")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["id"].as_str().unwrap().to_owned(),
                p["version"].as_str().unwrap().to_owned(),
                p["manifest_sha256"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// The full plan without the `plugins` schema: what the N-1 binary knows.
async fn without_plugins() -> MigrationPlan {
    let full = workspace_plan().await.unwrap();
    let text = std::fs::read_to_string(workspace_root().join("crates/platform/db/migrators.toml"))
        .unwrap();
    let text = text
        .split("\n\n")
        .filter(|block| !block.contains("schema = \"plugins\""))
        .collect::<Vec<_>>()
        .join("\n\n");
    let order = MigrationOrder::from_toml(&text).unwrap();
    let specs: Vec<MigratorSpec> = full
        .specs()
        .iter()
        .filter(|s| s.schema().name() != "plugins")
        .map(|s| {
            let keep: Vec<(i64, String)> = s
                .migrator()
                .iter()
                .map(|m| (m.version, m.sql.as_str().to_owned()))
                .collect();
            let refs: Vec<(i64, &str)> = keep.iter().map(|(v, q)| (*v, q.as_str())).collect();
            MigratorSpec::from_migrations(
                Schema::parse(s.schema().name()).unwrap(),
                s.crate_name(),
                &refs,
            )
        })
        .collect();
    MigrationPlan::new(&order, specs).unwrap()
}

/// The opt-in plugin of the lock: no row until an admin installs it (CM6a D11).
const OPT_IN: [&str; 3] = [
    "meta-ads-connector",
    "google-ads-connector",
    "linkedin-ads-connector",
];

async fn as_role(conn: &mut PgConnection, role: &str, sql: &str) -> Result<(), sqlx::Error> {
    conn.execute(sqlx::AssertSqlSafe(format!("SET ROLE {role}")))
        .await?;
    let r = conn.execute(sqlx::AssertSqlSafe(sql.to_owned())).await;
    conn.execute("RESET ROLE").await?;
    r.map(|_| ())
}

fn code(e: &sqlx::Error) -> String {
    e.as_database_error()
        .and_then(|d| d.code().map(|c| c.to_string()))
        .unwrap_or_default()
}

#[tokio::test]
async fn every_lock_plugin_is_installed_and_enabled() {
    let t = TestDb::new().await.unwrap();
    let rows = sqlx::query(
        "SELECT id, installed_version, state, marketplace_id, tier, kind FROM plugins.plugin ORDER BY id",
    )
    .fetch_all(t.admin())
    .await
    .unwrap();
    let got: BTreeSet<(String, String)> = rows
        .iter()
        .map(|r| (r.get("id"), r.get("installed_version")))
        .collect();
    // The opt-in connector (CM6a D11) is in the lock but is not seeded: an admin installs it.
    let want: BTreeSet<(String, String)> = lock()
        .into_iter()
        .filter(|(id, _, _)| !OPT_IN.contains(&id.as_str()))
        .map(|(i, v, _)| (i, v))
        .collect();
    assert_eq!(
        got, want,
        "the migration's list equals plugins.lock without the opt-in plugin"
    );
    assert_eq!(want.len(), 16);
    for r in &rows {
        assert_eq!(r.get::<String, _>("state"), "enabled");
        assert_eq!(r.get::<String, _>("marketplace_id"), "first-party");
        assert_eq!(r.get::<String, _>("tier"), "native");
        assert_eq!(r.get::<String, _>("kind"), "module");
    }
    // One version row per plugin, at the lock's version, with a manifest hash. The hash itself is
    // the manifest as it was when the migration was written and moves with every later manifest
    // edit (plugins.lock is regenerated, the unreleased migration is not), so only its shape and
    // the plugin and version sets are compared here; the lock check in xtask owns the hashes.
    let versions: Vec<(String, String, String)> =
        sqlx::query("SELECT plugin_id, version, sha256 FROM plugins.plugin_version")
            .fetch_all(t.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get("plugin_id"), r.get("version"), r.get("sha256")))
            .collect();
    assert!(
        versions
            .iter()
            .all(|(_, _, h)| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())),
        "{versions:?}"
    );
    let got_versions: BTreeSet<(String, String)> =
        versions.into_iter().map(|(i, v, _)| (i, v)).collect();
    assert_eq!(got_versions, want, "one version row per lock plugin");
    let marketplaces: Vec<String> = sqlx::query_scalar("SELECT id FROM plugins.marketplace")
        .fetch_all(t.admin())
        .await
        .unwrap();
    assert_eq!(marketplaces, vec!["first-party".to_owned()]);
}

#[tokio::test]
async fn the_marketplace_migration_adds_columns_and_the_pending_build_table_and_keeps_first_party()
{
    let t = TestDb::new().await.unwrap();
    let columns: BTreeSet<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns \
         WHERE table_schema = 'plugins' AND table_name = 'marketplace'",
    )
    .fetch_all(t.admin())
    .await
    .unwrap()
    .into_iter()
    .collect();
    for c in [
        "id",
        "url",
        "keys",
        "trust",
        "added_by",
        "added_at",
        "subdir",
        "ref_name",
        "name",
        "description",
        "owner",
        "signed",
        "index",
        "index_commit",
        "refreshed_at",
        "removed_at",
    ] {
        assert!(
            columns.contains(c),
            "plugins.marketplace has {c}: {columns:?}"
        );
    }
    let pending: BTreeSet<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns \
         WHERE table_schema = 'plugins' AND table_name = 'pending_build'",
    )
    .fetch_all(t.admin())
    .await
    .unwrap()
    .into_iter()
    .collect();
    let want: BTreeSet<String> = [
        "plugin_id",
        "version",
        "marketplace_id",
        "commit",
        "sha256",
        "manifest",
        "requested_by",
        "requested_at",
        // PL3b-3: the steps recorded at request time (nullable).
        "instructions",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    assert_eq!(pending, want);
    // The first-party row is as the first migration left it.
    let row = sqlx::query(
        "SELECT url, trust, keys, subdir, signed, removed_at IS NULL AS visible, index \
         FROM plugins.marketplace WHERE id = 'first-party'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("url"), "repository:plugins.lock");
    assert_eq!(row.get::<String, _>("trust"), "first-party");
    assert_eq!(
        row.get::<serde_json::Value, _>("keys"),
        serde_json::json!([])
    );
    assert_eq!(row.get::<String, _>("subdir"), "");
    assert!(!row.get::<bool, _>("signed"));
    assert!(row.get::<bool, _>("visible"));
    assert_eq!(
        row.get::<serde_json::Value, _>("index"),
        serde_json::json!({})
    );
    // The plugin role may use the new table.
    let mut conn = t.admin().acquire().await.unwrap();
    as_role(
        &mut conn,
        "harness_plugins",
        "SELECT 1 FROM plugins.pending_build",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn the_schema_is_declared_after_privacy_and_owned_by_its_role() {
    let text = std::fs::read_to_string(workspace_root().join("crates/platform/db/migrators.toml"))
        .unwrap();
    let order = MigrationOrder::from_toml(&text).unwrap();
    let names: Vec<&str> = order.entries().iter().map(|e| e.schema.name()).collect();
    let pos = |s: &str| names.iter().position(|x| *x == s).unwrap();
    assert_eq!(pos("plugins"), pos("privacy") + 1);

    let t = TestDb::new().await.unwrap();
    let mut conn = t.connect_admin().await.unwrap();
    as_role(&mut conn, "harness_plugins", "SELECT 1 FROM plugins.plugin")
        .await
        .unwrap();
    let e = as_role(&mut conn, "harness_files", "SELECT 1 FROM plugins.plugin")
        .await
        .unwrap_err();
    assert_eq!(code(&e), "42501");
}

#[tokio::test]
async fn the_state_column_only_takes_the_four_states() {
    let t = TestDb::new().await.unwrap();
    let mut conn = t.connect_admin().await.unwrap();
    let e = as_role(
        &mut conn,
        "harness_plugins",
        "UPDATE plugins.plugin SET state = 'removed' WHERE id = 'notes'",
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), "23514");
    for s in ["enabled", "disabled", "maintenance", "purged"] {
        as_role(
            &mut conn,
            "harness_plugins",
            &format!("UPDATE plugins.plugin SET state = '{s}' WHERE id = 'notes'"),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn an_n_minus_1_database_gains_the_schema_and_the_n_minus_1_binary_still_runs() {
    let t = TestDb::empty().await.unwrap();
    let mut conn = t.connect_admin().await.unwrap();
    // The N-1 world: every other schema, no `plugins`.
    run_all(&mut conn, &without_plugins().await).await.unwrap();
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('plugins.plugin') IS NOT NULL")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert!(!exists);
    // A row written by N-1's code.
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.\"user\"")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) VALUES (gen_random_uuid(), 'old@wrapt.example', '@old', 'Old User', 'member', 'active', now(), now())")
        .execute(&mut conn)
        .await
        .unwrap();

    // The upgrade: the full sequence on top of N-1's schemas applies the plugins migrations only.
    let report = run_all(&mut conn, &workspace_plan().await.unwrap())
        .await
        .unwrap();
    for m in &report.migrators {
        if m.schema != "plugins" {
            assert!(m.applied.is_empty(), "{} must not change", m.schema);
        }
    }
    assert!(
        report
            .migrators
            .iter()
            .any(|m| m.schema == "plugins" && !m.applied.is_empty())
    );
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.\"user\"")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(users, before + 1, "existing rows survive untouched");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM plugins.plugin WHERE state = 'enabled'")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(n, 16);

    // The N-1 binary starts against the newer database: its plan knows no `plugins` migrator, the
    // history check tolerates the extra schema and applies nothing.
    let again = run_all(&mut conn, &without_plugins().await).await.unwrap();
    assert!(again.migrators.iter().all(|m| m.applied.is_empty()));
    // And N-1's statements on existing tables still work under their own roles.
    as_role(
        &mut conn,
        "harness_identity",
        "UPDATE identity.\"user\" SET display_name = 'Old User 2'",
    )
    .await
    .unwrap();
    // A second full run applies nothing.
    let twice = run_all(&mut conn, &workspace_plan().await.unwrap())
        .await
        .unwrap();
    assert!(twice.migrators.iter().all(|m| m.applied.is_empty()));
}

async fn columns(t: &TestDb, table: &str) -> BTreeSet<String> {
    sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns \
         WHERE table_schema = 'plugins' AND table_name = $1",
    )
    .bind(table)
    .fetch_all(t.admin())
    .await
    .unwrap()
    .into_iter()
    .collect()
}

#[tokio::test]
async fn the_service_tier_migration_adds_its_tables_and_the_plugin_role_may_use_them() {
    let t = TestDb::new().await.unwrap();
    for (table, want) in [
        (
            "service_credential",
            &[
                "service_account_id",
                "plugin_id",
                "token_prefix",
                "signing_secret_ref",
                "generation",
                "created_by",
                "created_at",
                "revoked_at",
                "project_ids",
            ][..],
        ),
        (
            "webhook_delivery",
            &[
                "id",
                "plugin_id",
                "event_id",
                "event_type",
                "event_feed_seq",
                "status",
                "attempts",
                "next_attempt_at",
                "last_status",
                "last_error",
                "generation",
                "created_at",
                "updated_at",
                "settled_at",
            ][..],
        ),
        (
            "plugin_data",
            &[
                "plugin_id",
                "project_id",
                "collection",
                "key",
                "doc",
                "version",
                "subject_user_id",
                "created_at",
                "updated_at",
            ][..],
        ),
        (
            "service_health",
            &[
                "plugin_id",
                "status",
                "checked_at",
                "last_error",
                "consecutive_failures",
                "tools_refreshed_at",
                "warnings",
            ][..],
        ),
    ] {
        let got = columns(&t, table).await;
        let want: BTreeSet<String> = want.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(got, want, "plugins.{table}");
    }
    let plugin_columns = columns(&t, "plugin").await;
    for added in [
        "service_generation",
        "webhooks_failing_since",
        "webhooks_disabled_at",
    ] {
        assert!(plugin_columns.contains(added), "plugins.plugin.{added}");
    }
    let mut conn = t.connect_admin().await.unwrap();
    for table in [
        "service_credential",
        "webhook_delivery",
        "plugin_data",
        "service_health",
    ] {
        as_role(
            &mut conn,
            "harness_plugins",
            &format!("SELECT 1 FROM plugins.{table}"),
        )
        .await
        .unwrap();
        let e = as_role(
            &mut conn,
            "harness_files",
            &format!("SELECT 1 FROM plugins.{table}"),
        )
        .await
        .unwrap_err();
        assert_eq!(code(&e), "42501", "{table}");
    }
}

/// Expand only: the statements of the previous release (PL3b), which know nothing of the new
/// column or tables, still work, and the new column takes its default.
#[tokio::test]
async fn pl3b_statements_still_work_after_the_service_tier_migration() {
    let t = TestDb::new().await.unwrap();
    let mut conn = t.connect_admin().await.unwrap();
    for sql in [
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
         VALUES ('acme-theme', 'first-party', 'content', 'skin', '1.0.0')",
        "INSERT INTO plugins.plugin_version (plugin_id, version, sha256) \
         VALUES ('acme-theme', '1.0.0', 'abc')",
        "UPDATE plugins.plugin SET state = 'disabled', updated_at = now() WHERE id = 'acme-theme'",
        "INSERT INTO plugins.pending_build (plugin_id, version, marketplace_id, \"commit\", sha256) \
         VALUES ('acme-native', '1.0.0', 'first-party', 'c0ffee', 'abc')",
        "UPDATE plugins.marketplace SET refreshed_at = now() WHERE id = 'first-party'",
    ] {
        as_role(&mut conn, "harness_plugins", sql).await.unwrap();
    }
    let generation: i64 =
        sqlx::query_scalar("SELECT service_generation FROM plugins.plugin WHERE id = 'acme-theme'")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(generation, 0);
}

#[tokio::test]
async fn delivery_status_and_data_names_are_constrained() {
    let t = TestDb::new().await.unwrap();
    let mut conn = t.connect_admin().await.unwrap();
    as_role(
        &mut conn,
        "harness_plugins",
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
         VALUES ('acme-sync', 'first-party', 'service', 'connector', '1.0.0')",
    )
    .await
    .unwrap();
    for status in [
        "pending",
        "delivered",
        "retrying",
        "dead",
        "cancelled",
        "cancelled_unauthorized",
    ] {
        as_role(
            &mut conn,
            "harness_plugins",
            &format!(
                "INSERT INTO plugins.webhook_delivery (id, plugin_id, event_id, event_type, status, generation) \
                 VALUES (gen_random_uuid(), 'acme-sync', gen_random_uuid(), 'notes.page.updated', '{status}', 0)"
            ),
        )
        .await
        .unwrap();
    }
    let e = as_role(
        &mut conn,
        "harness_plugins",
        "INSERT INTO plugins.webhook_delivery (id, plugin_id, event_id, event_type, status, generation) \
         VALUES (gen_random_uuid(), 'acme-sync', gen_random_uuid(), 'x.y', 'sent', 0)",
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), "23514");
    let e = as_role(
        &mut conn,
        "harness_plugins",
        "INSERT INTO plugins.plugin_data (plugin_id, project_id, collection, key, doc) \
         VALUES ('acme-sync', gen_random_uuid(), 'state', 'Bad Key', '{}')",
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), "23514");
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `plugins` table.
#[tokio::test]
async fn plugins_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 2] = [
        (
            "plugins.service_health",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "plugins.webhook_delivery",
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
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
    }
}
