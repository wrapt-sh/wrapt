//! `check_database` (plan D4, T6). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{GD, GraphDb, WG, fixture_registry, graph_db, user_ctx};
use wrapt_core::refs::Prefix;
use wrapt_db::Schema;
use wrapt_graph::{
    Graph, GraphRegistry, ModuleGraph, StartupProblem,
    grants::{GrantKind, required_grants},
};

async fn admin(g: &GraphDb, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(g.test.admin())
        .await
        .unwrap();
}

async fn problems(g: &GraphDb) -> Vec<StartupProblem> {
    match g
        .graph
        .check_database(g.test.db(), &user_ctx("alice"))
        .await
    {
        Ok(()) => Vec::new(),
        Err(e) => e.problems,
    }
}

#[tokio::test]
async fn passes_on_a_fully_set_up_database() {
    let g = graph_db().await;
    assert_eq!(problems(&g).await, vec![]);
}

#[tokio::test]
async fn reports_a_missing_sequence() {
    let g = graph_db().await;
    admin(&g, "DROP SEQUENCE graph.key_seq_wg").await;
    assert_eq!(
        problems(&g).await,
        vec![StartupProblem::MissingSequence(WG)]
    );
}

#[tokio::test]
async fn reports_a_revoked_schema_usage_alone() {
    let g = graph_db().await;
    admin(&g, "REVOKE USAGE ON SCHEMA graph FROM harness_fx_widgets").await;
    assert_eq!(
        problems(&g).await,
        vec![StartupProblem::MissingSchemaUsage {
            role: "harness_fx_widgets".into()
        }]
    );
}

#[tokio::test]
async fn reports_a_revoked_table_privilege() {
    let g = graph_db().await;
    admin(&g, "REVOKE INSERT ON graph.link FROM harness_fx_widgets").await;
    assert_eq!(
        problems(&g).await,
        vec![StartupProblem::MissingTablePrivilege {
            role: "harness_fx_widgets".into(),
            table: "graph.link".into(),
            privilege: "INSERT".into()
        }]
    );
}

#[tokio::test]
async fn reports_a_missing_sequence_grant_for_gadgets() {
    let g = graph_db().await;
    admin(
        &g,
        "REVOKE USAGE ON SEQUENCE graph.key_seq_gd FROM harness_fx_gadgets",
    )
    .await;
    assert_eq!(
        problems(&g).await,
        vec![StartupProblem::MissingSequencePrivilege {
            role: "harness_fx_gadgets".into(),
            sequence: "graph.key_seq_gd".into(),
            prefix: GD
        }]
    );
}

const GHOST: wrapt_graph::PrefixSpec = wrapt_graph::PrefixSpec {
    prefix: Prefix::new("GH"),
    module: "ghosts",
    entity_type: "ghost",
    children: &[],
    autodetect: false,
    route: "/ghosts/{key}",
    previous_owner: None,
};

#[tokio::test]
async fn reports_a_registered_module_whose_role_does_not_exist() {
    let g = graph_db().await;
    let registry = GraphRegistry::builder()
        .module(ModuleGraph {
            schema: Schema::new("fx_ghosts"),
            module: "ghosts",
            prefixes: &[GHOST],
            namespaces: &[],
            link_kinds: &[],
        })
        .build()
        .unwrap();
    let graph = Graph::new(registry);
    let e = graph
        .check_database(g.test.db(), &user_ctx("alice"))
        .await
        .unwrap_err();
    // the role is checked first; its prefix has no sequence either
    assert!(
        e.problems
            .contains(&StartupProblem::RoleMissing("harness_fx_ghosts".into())),
        "{e}"
    );
    assert!(
        e.problems
            .contains(&StartupProblem::MissingSequence(Prefix::new("GH"))),
        "{e}"
    );
    // no privilege problem is reported for a role that does not exist
    assert!(
        !e.problems
            .iter()
            .any(|p| matches!(p, StartupProblem::MissingSchemaUsage { .. })),
        "{e}"
    );
}

#[tokio::test]
async fn reports_several_problems_together() {
    let g = graph_db().await;
    admin(
        &g,
        "DROP SEQUENCE graph.key_seq_wg; \
         REVOKE SELECT ON graph.entity FROM harness_fx_gadgets; \
         REVOKE USAGE ON SEQUENCE graph.key_seq_gd FROM harness_fx_gadgets",
    )
    .await;
    let p = problems(&g).await;
    assert_eq!(p.len(), 3, "{p:?}");
    assert!(p.contains(&StartupProblem::MissingSequence(WG)));
    assert!(p.iter().any(|x| matches!(x, StartupProblem::MissingTablePrivilege { table, .. } if table == "graph.entity")));
    assert!(
        p.iter()
            .any(|x| matches!(x, StartupProblem::MissingSequencePrivilege { .. }))
    );
}

#[tokio::test]
async fn an_extra_privilege_is_not_an_error() {
    let g = graph_db().await;
    admin(&g, "GRANT DELETE ON graph.entity TO harness_fx_widgets").await;
    assert_eq!(problems(&g).await, vec![]);
}

#[tokio::test]
async fn reports_a_prefix_stored_under_another_module() {
    let g = graph_db().await;
    admin(
        &g,
        "UPDATE graph.prefix SET module = 'elsewhere' WHERE prefix = 'GD'",
    )
    .await;
    assert_eq!(
        problems(&g).await,
        vec![StartupProblem::PrefixOwnedByOther {
            prefix: GD,
            registered: "gadgets".into(),
            stored: "elsewhere".into()
        }]
    );
}

#[tokio::test]
async fn fixture_roles_hold_exactly_the_grants_toml_privileges_on_graph_tables() {
    let g = graph_db().await;
    let all = [
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "TRUNCATE",
        "REFERENCES",
        "TRIGGER",
    ];
    for role in ["harness_fx_widgets", "harness_fx_gadgets"] {
        let usage: bool =
            sqlx::query_scalar("SELECT has_schema_privilege($1::text::name, 'graph', 'USAGE')")
                .bind(role)
                .fetch_one(g.test.admin())
                .await
                .unwrap();
        assert!(usage, "{role}");
        for grant in required_grants()
            .iter()
            .filter(|x| x.kind == GrantKind::Table)
        {
            for privilege in all {
                let has: bool = sqlx::query_scalar(
                    "SELECT has_table_privilege($1::text::name, $2::text, $3::text)",
                )
                .bind(role)
                .bind(&grant.name)
                .bind(privilege)
                .fetch_one(g.test.admin())
                .await
                .unwrap();
                assert_eq!(
                    has,
                    grant.privileges.iter().any(|p| p == privilege),
                    "{role} {privilege} on {}",
                    grant.name
                );
            }
        }
    }
    // harness_app has no privilege of its own on graph tables (it acts only through a Tx)
    let app: bool =
        sqlx::query_scalar("SELECT has_table_privilege('harness_app', 'graph.entity', 'SELECT')")
            .fetch_one(g.test.admin())
            .await
            .unwrap();
    assert!(!app);
    let _ = fixture_registry();
}

/// A registry of the two fixture modules plus `extra` modules (schema `fx_xNN`, prefix `X?`)
/// whose roles and sequences do not exist.
fn registry_with_extra_modules(extra: usize) -> GraphRegistry {
    let mut builder = GraphRegistry::builder();
    for module in fixture_registry().modules() {
        // The registry adds the graph module itself.
        if module.schema != wrapt_graph::SCHEMA {
            builder = builder.module(module.clone());
        }
    }
    for i in 0..extra {
        let prefix = Prefix::new(&format!("X{}", char::from(b'A' + u8::try_from(i).unwrap())));
        let name: &'static str = Box::leak(format!("fx_x{i}").into_boxed_str());
        let schema = Schema::new(name);
        let spec: &'static [wrapt_graph::PrefixSpec] =
            Box::leak(Box::new([wrapt_graph::PrefixSpec {
                prefix,
                module: name,
                entity_type: "extra",
                children: &[],
                autodetect: false,
                route: "/extra/{key}",
                previous_owner: None,
            }]));
        builder = builder.module(ModuleGraph {
            schema,
            module: name,
            prefixes: spec,
            namespaces: &[],
            link_kinds: &[],
        });
    }
    builder.build().unwrap()
}

/// PF-27: the statements `check_database` issues do not depend on the number of modules.
#[tokio::test]
async fn statements_do_not_grow_with_the_number_of_modules() {
    let g = graph_db().await;
    let cx = user_ctx("alice");
    let few = Graph::new(registry_with_extra_modules(0));
    let many = Graph::new(registry_with_extra_modules(20));
    assert_eq!(
        many.registry().modules().len(),
        few.registry().modules().len() + 20
    );
    // Warm the pool so connection setup is outside both windows.
    few.check_database(g.test.db(), &cx).await.unwrap();

    let window = wrapt_testkit::statements::capture();
    few.check_database(g.test.db(), &cx).await.unwrap();
    let with_few = window.finish().len();

    let window = wrapt_testkit::statements::capture();
    // The extra modules have no role and no sequence: the check reports them, still in one pass.
    assert!(many.check_database(g.test.db(), &cx).await.is_err());
    let with_many = window.finish().len();

    assert_eq!(with_few, with_many, "2 modules {with_few}, 22 {with_many}");
}
