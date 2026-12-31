//! [`workspace_plan`]: every migrator `migrators.toml` declares, loaded from disk.

use std::collections::BTreeSet;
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

/// [`workspace_plan`] without the schemas of the plugins whose manifest says `core: false`: what
/// a server that is built without our plugins migrates.
///
/// # Errors
/// As for [`workspace_plan`], or when a plugin manifest cannot be read.
pub async fn core_plan() -> Result<MigrationPlan, TestKitError> {
    let root = workspace_root();
    let left_out = plugin_schemas(&root)?;
    let order = MigrationOrder::declared().map_err(plan_error)?;
    let specs = specs_for(&order, &root, |schema| !left_out.contains(schema)).await?;
    MigrationPlan::declared(specs).map_err(plan_error)
}

/// The schemas of the plugins that are not core, by `plugins.lock` and the manifests it names.
fn plugin_schemas(root: &Path) -> Result<BTreeSet<String>, TestKitError> {
    let read = |path: PathBuf| -> Result<serde_norway::Value, TestKitError> {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| TestKitError::Plan(format!("{}: {e}", path.display())))?;
        // JSON is YAML.
        serde_norway::from_str(&text).map_err(plan_error)
    };
    let lock = read(root.join("plugins.lock"))?;
    let mut schemas = BTreeSet::new();
    for plugin in lock["plugins"].as_sequence().into_iter().flatten() {
        let path = plugin["path"].as_str().unwrap_or_default();
        let manifest = read(root.join(path).join("wrapt-plugin.json"))?;
        if manifest["plugin"]["core"].as_bool() == Some(false)
            && let Some(schema) = manifest["native"]["schema"].as_str()
        {
            schemas.insert(schema.to_owned());
        }
    }
    Ok(schemas)
}

pub(crate) async fn plan_for(
    order: &MigrationOrder,
    root: &Path,
) -> Result<MigrationPlan, TestKitError> {
    let specs = specs_for(order, root, |_| true).await?;
    MigrationPlan::new(order, specs).map_err(plan_error)
}

async fn specs_for(
    order: &MigrationOrder,
    root: &Path,
    wanted: impl Fn(&str) -> bool,
) -> Result<Vec<MigratorSpec>, TestKitError> {
    let mut specs = Vec::with_capacity(order.entries().len());
    for entry in order.entries().iter().filter(|e| wanted(e.schema.name())) {
        let dir = root.join(&entry.path).join(&entry.migrations);
        specs.push(
            MigratorSpec::from_dir(entry.schema.clone(), &entry.crate_name, &dir)
                .await
                .map_err(plan_error)?,
        );
    }
    Ok(specs)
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
    async fn the_core_plan_leaves_out_the_schemas_of_the_plugins() {
        let names = |plan: &MigrationPlan| -> Vec<String> {
            plan.specs()
                .iter()
                .map(|s| s.schema().name().to_owned())
                .collect()
        };
        let all = names(&workspace_plan().await.unwrap());
        let core = names(&core_plan().await.unwrap());
        for plugin in ["directory", "tasks", "experiments", "outreach", "analytics"] {
            assert!(all.iter().any(|s| s == plugin), "{plugin}");
            assert!(!core.iter().any(|s| s == plugin), "{plugin}");
        }
        for kept in ["identity", "plugins", "shell", "threads", "loops"] {
            assert!(core.iter().any(|s| s == kept), "{kept}");
        }
    }

    #[tokio::test]
    async fn the_workspace_plan_carries_the_retired_schemas() {
        let plan = workspace_plan().await.unwrap();
        let retired: Vec<&str> = plan.retired().iter().map(|r| r.schema.name()).collect();
        assert!(retired.contains(&"samples"), "{retired:?}");
    }
}
