//! The registration order of the composed app, frozen before PL1b-2 replaces the hand-written
//! `register_all` call lists with generated wiring (ADR-0115, plan section 3.1). The lists below
//! were captured then and must stay equal: the generated sequence is equivalent to the
//! hand-ordered one, including the first-party exceptions to `requires` order. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::build::of_this_build;
use support::{build_on, config};
use wrapt_app::ProcessRole;
use wrapt_testkit::TestDb;

/// `AppBuilder` module ids, in registration order.
const MODULES: &[&str] = &[
    "directory",
    "tasks",
    "ab",
    "notes",
    "boards",
    "threads",
    "loops",
    "meetings",
    "crm",
    "campaigns",
    "outreach",
    "shell",
    "analytics",
    "web",
    "product",
    "revenue",
];

/// Module schemas then service schemas (`App::module_schemas`), in registration order.
const REGISTERED_SCHEMAS: &[&str] = &[
    "directory",
    "tasks",
    "experiments",
    "notes",
    "boards",
    "threads",
    "loops",
    "meetings",
    "crm",
    "campaigns",
    "outreach",
    "shell",
    "analytics",
    "web",
    "product",
    "revenue",
    "files",
    "ai",
    "console",
    "integrations",
    "privacy",
    "projects",
    "plugins",
    "relocation",
];

/// ClickHouse schema registrations (owner, databases), in registration order.
const CLICKHOUSE: &[(&str, &[&str])] = &[
    ("analytics", &["analytics", "dim"]),
    ("ab", &["experiments"]),
    ("revenue", &["revenue_raw", "revenue_dict", "revenue_api"]),
];

/// The migration plan's schema order.
const MIGRATIONS: &[&str] = &[
    "identity",
    "projects",
    "graph",
    "events",
    "audit",
    "jobs",
    "settings",
    "api",
    "wrapt_foundation_v1",
    "wrapt_api_v1",
    "files",
    "mail",
    "search",
    "ai",
    "console",
    "integrations",
    "privacy",
    "plugins",
    "relocation",
    "directory",
    "shell",
    "notes",
    "threads",
    "tasks",
    "loops",
    "meetings",
    "crm",
    "analytics",
    "experiments",
    "web",
    "product",
    "revenue",
    "boards",
    "campaigns",
    "outreach",
];

#[tokio::test]
async fn the_registration_order_is_the_frozen_one() {
    for role in [ProcessRole::Server, ProcessRole::Worker] {
        let test = TestDb::new().await.unwrap();
        let cfg = config(&test, &[]);
        let t = build_on(test, cfg, role, vec![]).await;

        assert_eq!(
            t.app.module_ids(),
            of_this_build(MODULES),
            "{role:?} module order"
        );

        let registered: Vec<String> = t
            .app
            .module_schemas()
            .iter()
            .map(|s| s.name().to_owned())
            .collect();
        assert_eq!(
            registered,
            of_this_build(REGISTERED_SCHEMAS),
            "{role:?} schema registration order"
        );

        let clickhouse: Vec<(&str, &[&str])> = t
            .app
            .clickhouse_schemas
            .iter()
            .map(|s| (s.owner, s.databases))
            .collect();
        assert_eq!(
            clickhouse,
            CLICKHOUSE
                .iter()
                .filter(|(owner, _)| !of_this_build(&[owner]).is_empty())
                .copied()
                .collect::<Vec<_>>(),
            "{role:?} ClickHouse order"
        );

        let migrations: Vec<String> = t
            .app
            .plan
            .specs()
            .iter()
            .map(|s| s.schema().name().to_owned())
            .collect();
        assert_eq!(
            migrations,
            of_this_build(MIGRATIONS),
            "{role:?} migration order"
        );
    }
}

/// Every `migrators.toml` block, fixtures included, as frozen then.
const DECLARED: &[&str] = &[
    "identity",
    "projects",
    "graph",
    "events",
    "audit",
    "jobs",
    "settings",
    "api",
    "wrapt_foundation_v1",
    "wrapt_api_v1",
    "files",
    "mail",
    "search",
    "ai",
    "console",
    "integrations",
    "privacy",
    "plugins",
    "relocation",
    "directory",
    "shell",
    "notes",
    "threads",
    "tasks",
    "loops",
    "meetings",
    "crm",
    "analytics",
    "experiments",
    "web",
    "product",
    "revenue",
    "boards",
    "campaigns",
    "outreach",
    "fx_widgets",
    "fx_gadgets",
];

/// The migration plan equals the frozen list and the lock's `migration_order` (no database): the
/// generated plan of PL1b-2 must reproduce exactly this order.
#[test]
fn the_declared_migration_plan_is_the_frozen_one_and_the_locks() {
    let declared: Vec<String> = wrapt_db::migrate::MigrationOrder::declared()
        .unwrap()
        .entries()
        .iter()
        .map(|e| e.schema.name().to_owned())
        .collect();
    assert_eq!(declared, DECLARED);
    let root = wrapt_testkit::workspace_root();
    let lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("plugins.lock")).unwrap()).unwrap();
    let listed: Vec<&str> = lock["migration_order"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(listed, DECLARED);
}
