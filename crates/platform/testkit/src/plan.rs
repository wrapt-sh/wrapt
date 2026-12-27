//! [`workspace_plan`]: every migrator `migrators.toml` declares, loaded from disk.

use std::path::{Path, PathBuf};

use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec};

use crate::TestKitError;

/// The repository root, derived from this crate's manifest directory at compile time
/// (`<root>/crates/platform/testkit`).
#[must_use]
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// A plan with every entry of `crates/platform/db/migrators.toml`, each loaded from
/// `<workspace>/<path>/<migrations>` (the entry's `migrations` key) with sqlx's runtime resolver (the one `sqlx::migrate!()` uses at
/// compile time, so versions and checksums agree with the embedded migrators).
///
/// This is `async` because loading reads the directories through sqlx.
///
/// # Errors
/// [`TestKitError::Plan`] when the order file is invalid or a migrations directory cannot be read.
pub async fn workspace_plan() -> Result<MigrationPlan, TestKitError> {
    plan_for(
        &MigrationOrder::declared().map_err(plan_error)?,
        &workspace_root(),
    )
    .await
}

pub(crate) async fn plan_for(
    order: &MigrationOrder,
    root: &Path,
) -> Result<MigrationPlan, TestKitError> {
    let mut specs = Vec::with_capacity(order.entries().len());
    for entry in order.entries() {
        let dir = root.join(&entry.path).join(&entry.migrations);
        specs.push(
            MigratorSpec::from_dir(entry.schema.clone(), &entry.crate_name, &dir)
                .await
                .map_err(plan_error)?,
        );
    }
    MigrationPlan::new(order, specs).map_err(plan_error)
}

fn plan_error(e: impl std::error::Error) -> TestKitError {
    TestKitError::Plan(e.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn plan_for_loads_each_entry_from_its_own_directory() {
        let root =
            std::env::temp_dir().join(format!("wrapt-testkit-plan-{}", uuid::Uuid::now_v7()));
        let krate = root.join("crates/x/events");
        for (dir, file, sql) in [
            ("migrations", "20260101000000_events.sql", "select 1"),
            (
                "migrations-fx_audit",
                "20260101000001_audit.sql",
                "select 2",
            ),
        ] {
            std::fs::create_dir_all(krate.join(dir)).unwrap();
            std::fs::write(krate.join(dir).join(file), sql).unwrap();
        }
        let order = MigrationOrder::from_toml(
            "[[migrator]]\nschema = \"fx_events\"\ncrate = \"c\"\npath = \"crates/x/events\"\n\n\
             [[migrator]]\nschema = \"fx_audit\"\ncrate = \"c\"\npath = \"crates/x/events\"\n\
             migrations = \"migrations-fx_audit\"\nprivileges = \"append-only\"\n",
        )
        .unwrap();
        let plan = plan_for(&order, &root).await;
        std::fs::remove_dir_all(&root).unwrap();
        let plan = plan.unwrap();
        let got: Vec<(String, Vec<i64>)> = plan
            .specs()
            .iter()
            .map(|s| {
                (
                    s.schema().name().to_owned(),
                    s.migrator().iter().map(|m| m.version).collect(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("fx_events".to_owned(), vec![20_260_101_000_000]),
                ("fx_audit".to_owned(), vec![20_260_101_000_001]),
            ]
        );
    }

    #[tokio::test]
    async fn plan_for_names_the_missing_directory() {
        let root =
            std::env::temp_dir().join(format!("wrapt-testkit-plan-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(root.join("p")).unwrap();
        let order = MigrationOrder::from_toml(
            "[[migrator]]\nschema = \"fx_a\"\ncrate = \"c\"\npath = \"p\"\nmigrations = \"db\"\n",
        )
        .unwrap();
        let err = plan_for(&order, &root).await.unwrap_err().to_string();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(err.contains("db"), "{err}");
    }

    #[tokio::test]
    async fn the_workspace_plan_carries_the_retired_schemas() {
        let plan = workspace_plan().await.unwrap();
        let retired: Vec<&str> = plan.retired().iter().map(|r| r.schema.name()).collect();
        assert!(retired.contains(&"samples"), "{retired:?}");
    }
}
