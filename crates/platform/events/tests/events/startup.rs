//! `check_database` (plan D4). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{GADGETS, WIDGETS, ok};
use wrapt_db::Schema;
use wrapt_events::{StartupProblem, check_database};
use wrapt_testkit::TestDb;

async fn problems(test: &TestDb, schemas: &[Schema]) -> Vec<StartupProblem> {
    match check_database(test.db(), schemas).await {
        Ok(()) => Vec::new(),
        Err(e) => e.problems,
    }
}

#[tokio::test]
async fn passes_on_a_fully_set_up_database() {
    let test = TestDb::new().await.unwrap();
    assert_eq!(problems(&test, &[WIDGETS, GADGETS]).await, vec![]);
}

#[tokio::test]
async fn skips_the_audit_schema_itself() {
    let test = TestDb::new().await.unwrap();
    let schemas = [wrapt_events::AUDIT_SCHEMA];
    assert_eq!(problems(&test, &schemas).await, vec![]);
}

#[tokio::test]
async fn reports_a_revoked_outbox_insert() {
    let test = TestDb::new().await.unwrap();
    ok(
        test.admin(),
        "REVOKE INSERT ON events.outbox FROM harness_fx_widgets",
    )
    .await;
    assert_eq!(
        problems(&test, &[WIDGETS, GADGETS]).await,
        vec![StartupProblem::MissingTablePrivilege {
            role: "harness_fx_widgets".into(),
            table: "events.outbox".into(),
            privilege: "INSERT".into()
        }]
    );
}

#[tokio::test]
async fn reports_a_revoked_audit_usage() {
    let test = TestDb::new().await.unwrap();
    ok(
        test.admin(),
        "REVOKE USAGE ON SCHEMA audit FROM harness_fx_gadgets",
    )
    .await;
    assert_eq!(
        problems(&test, &[WIDGETS, GADGETS]).await,
        vec![StartupProblem::MissingSchemaPrivilege {
            role: "harness_fx_gadgets".into(),
            schema: "audit".into(),
            privilege: "USAGE".into()
        }]
    );
}

#[tokio::test]
async fn reports_an_unknown_schema_role() {
    let test = TestDb::new().await.unwrap();
    assert_eq!(
        problems(&test, &[WIDGETS, Schema::new("fx_nope")]).await,
        vec![StartupProblem::RoleMissing("harness_fx_nope".into())]
    );
}

#[tokio::test]
async fn reports_several_problems_at_once() {
    let test = TestDb::new().await.unwrap();
    ok(
        test.admin(),
        "REVOKE INSERT ON events.outbox FROM harness_fx_widgets; \
         REVOKE USAGE ON SCHEMA events FROM harness_fx_widgets; \
         REVOKE INSERT ON audit.entry FROM harness_fx_gadgets",
    )
    .await;
    let found = problems(&test, &[WIDGETS, GADGETS, Schema::new("fx_nope")]).await;
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(found.contains(&StartupProblem::RoleMissing("harness_fx_nope".into())));
    assert!(found.contains(&StartupProblem::MissingSchemaPrivilege {
        role: "harness_fx_widgets".into(),
        schema: "events".into(),
        privilege: "USAGE".into()
    }));
    assert!(found.contains(&StartupProblem::MissingTablePrivilege {
        role: "harness_fx_widgets".into(),
        table: "events.outbox".into(),
        privilege: "INSERT".into()
    }));
    assert!(found.contains(&StartupProblem::MissingTablePrivilege {
        role: "harness_fx_gadgets".into(),
        table: "audit.entry".into(),
        privilege: "INSERT".into()
    }));
}

#[tokio::test]
async fn an_extra_privilege_is_only_logged() {
    let test = TestDb::new().await.unwrap();
    ok(
        test.admin(),
        "GRANT SELECT ON events.outbox TO harness_fx_widgets",
    )
    .await;
    assert_eq!(problems(&test, &[WIDGETS]).await, vec![]);
}

/// PF-27: the statements `check_database` issues do not depend on the number of modules.
#[tokio::test]
async fn statements_do_not_grow_with_the_number_of_modules() {
    let test = TestDb::new().await.unwrap();
    let few = [WIDGETS, GADGETS];
    let many: Vec<Schema> = (0..22)
        .map(|i| if i % 2 == 0 { WIDGETS } else { GADGETS })
        .collect();
    // Warm the pool so connection setup is outside both windows.
    assert_eq!(problems(&test, &few).await, vec![]);

    let window = wrapt_testkit::statements::capture();
    assert_eq!(problems(&test, &few).await, vec![]);
    let with_few = window.finish().len();

    let window = wrapt_testkit::statements::capture();
    assert_eq!(problems(&test, &many).await, vec![]);
    let with_many = window.finish().len();

    assert_eq!(with_few, with_many, "2 modules {with_few}, 22 {with_many}");
}
