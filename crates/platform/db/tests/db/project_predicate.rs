//! The project and module-off terms of the visibility predicate (ADR-0112 "Authorization"),
//! pushed by `fragment::push` against rows of two projects. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use sqlx::{Postgres, QueryBuilder, query};
use uuid::Uuid;
use wrapt_authz::{
    Action, Decision, ModuleOff, ModuleTerm, Principal, PrincipalKind, ProjectScope, ProjectSet,
    ProjectTerm, Resource, Role, Visibility, Visible, can_see, decide,
    snapshot_predicate_in_project, visibility_predicate_classes_in_project,
    visibility_predicate_in_project, visibility_predicate_multi_in_project,
};
use wrapt_core::id::UserId;
use wrapt_db::fragment;
use wrapt_testkit::TestDb;

const A: Uuid = Uuid::from_u128(0xA);
const B: Uuid = Uuid::from_u128(0xB);
/// `tasks` is PerProject, `crm` is Optional, `people` is a workspace-level type on the mixed table.
const WORKSPACE_LEVEL: &[&str] = &["people"];

fn scope_of(module: &str) -> ProjectScope {
    if module == "crm" {
        ProjectScope::Optional
    } else {
        ProjectScope::PerProject
    }
}

async fn setup() -> TestDb {
    let db = TestDb::empty().await.unwrap();
    query("create table fx_proj (label text primary key, id uuid not null, module text not null, visibility text not null, acl_principals uuid[] not null, data_class text, data_classes text[] not null, project_id uuid)")
        .execute(db.admin())
        .await
        .unwrap();
    let mut n = 0u128;
    for module in ["tasks", "crm", "people"] {
        for (tag, project) in [("A", Some(A)), ("B", Some(B)), ("none", None)] {
            n += 1;
            query("insert into fx_proj values ($1, $2, $3, 'org', '{}', null, '{}', $4)")
                .bind(format!("{module}/{tag}"))
                .bind(Uuid::from_u128(0x1000 + n))
                .bind(module)
                .bind(project)
                .execute(db.admin())
                .await
                .unwrap();
        }
    }
    db
}

fn member(projects: ProjectSet) -> Principal {
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Session).with_projects(projects)
}

fn off(module: &str, project: Uuid) -> ModuleOff {
    ModuleOff {
        module: module.to_owned(),
        project,
    }
}

#[derive(Clone, Copy)]
enum Form {
    Predicate,
    Classes,
    Multi,
}

/// The labels the predicate selects. `Fixed(m)` adds the `module = m` filter the module's own
/// table implies; `None` is the mixed table.
async fn select(db: &TestDb, p: &Principal, form: Form, fixed: Option<&str>) -> BTreeSet<String> {
    let module = fixed.map_or(ModuleTerm::Column("module"), ModuleTerm::Fixed);
    let project = fixed.map_or(ProjectTerm::mixed("project_id", WORKSPACE_LEVEL), |m| {
        ProjectTerm::own("project_id", scope_of(m))
    });
    let f = match form {
        Form::Predicate => {
            visibility_predicate_in_project(p, "e", Visible::Content, module, project)
        }
        Form::Classes => {
            visibility_predicate_classes_in_project(p, "e", Visible::Content, module, project)
        }
        Form::Multi => visibility_predicate_multi_in_project(p, "e", "id", module, project),
    }
    .unwrap();
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new("select e.label from fx_proj e where ");
    if let Some(m) = fixed {
        qb.push("e.module = ");
        qb.push_bind(m.to_owned());
        qb.push(" and ");
    }
    fragment::push(&mut qb, &f);
    qb.build_query_scalar::<String>()
        .fetch_all(db.admin())
        .await
        .unwrap()
        .into_iter()
        .collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// Every form that must agree for a Fixed table and for the mixed one.
async fn all_forms(db: &TestDb, p: &Principal, fixed: Option<&str>) -> BTreeSet<String> {
    let first = select(db, p, Form::Predicate, fixed).await;
    assert_eq!(select(db, p, Form::Classes, fixed).await, first, "classes");
    assert_eq!(select(db, p, Form::Multi, fixed).await, first, "multi");
    first
}

#[tokio::test]
async fn a_member_sees_their_project_only_and_a_non_member_nothing() {
    let db = setup().await;
    let in_a = member(ProjectSet::list([A]));
    assert_eq!(
        all_forms(&db, &in_a, Some("tasks")).await,
        set(&["tasks/A"])
    );
    // Optional own table: the null-project row is visible too.
    assert_eq!(
        all_forms(&db, &in_a, Some("crm")).await,
        set(&["crm/A", "crm/none"])
    );
    // Mixed: A rows of every module, and the null row only of the workspace-level type.
    assert_eq!(
        all_forms(&db, &in_a, None).await,
        set(&["tasks/A", "crm/A", "people/A", "people/none"])
    );

    let in_b = member(ProjectSet::list([B]));
    assert_eq!(
        all_forms(&db, &in_b, Some("tasks")).await,
        set(&["tasks/B"])
    );

    let both = member(ProjectSet::list([A, B]));
    assert_eq!(
        all_forms(&db, &both, Some("tasks")).await,
        set(&["tasks/A", "tasks/B"])
    );

    let none = member(ProjectSet::List(vec![]));
    assert_eq!(all_forms(&db, &none, Some("tasks")).await, set(&[]));
    assert_eq!(all_forms(&db, &none, Some("crm")).await, set(&["crm/none"]));
    assert_eq!(all_forms(&db, &none, None).await, set(&["people/none"]));
}

#[tokio::test]
async fn a_workspace_admin_with_all_sees_both_projects_but_never_a_null_per_project_row() {
    let db = setup().await;
    let admin = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Session)
        .with_projects(ProjectSet::All);
    assert_eq!(
        all_forms(&db, &admin, Some("tasks")).await,
        set(&["tasks/A", "tasks/B"])
    );
    assert_eq!(
        all_forms(&db, &admin, Some("crm")).await,
        set(&["crm/A", "crm/B", "crm/none"])
    );
    assert_eq!(
        all_forms(&db, &admin, None).await,
        set(&[
            "tasks/A",
            "tasks/B",
            "crm/A",
            "crm/B",
            "people/A",
            "people/B",
            "people/none"
        ])
    );
}

#[tokio::test]
async fn the_system_principal_sees_every_row_including_null_per_project_ones() {
    let db = setup().await;
    let all = all_forms(&db, &Principal::system(), Some("tasks")).await;
    assert_eq!(all, set(&["tasks/A", "tasks/B", "tasks/none"]));
    assert_eq!(all_forms(&db, &Principal::system(), None).await.len(), 9);
}

#[tokio::test]
async fn a_token_narrowed_to_one_project_sees_only_that_project() {
    let db = setup().await;
    let both = ProjectSet::list([A, B]);
    let token = member(both.restrict_to(&[A]));
    assert_eq!(
        all_forms(&db, &token, Some("tasks")).await,
        set(&["tasks/A"])
    );
    // A token of an admin narrowed from All.
    let admin_token = member(ProjectSet::All.restrict_to(&[B]));
    assert_eq!(
        all_forms(&db, &admin_token, Some("tasks")).await,
        set(&["tasks/B"])
    );
    // A token for a project the person is not in sees nothing.
    let outside = member(ProjectSet::list([A]).restrict_to(&[B]));
    assert_eq!(all_forms(&db, &outside, Some("tasks")).await, set(&[]));
}

#[tokio::test]
async fn unscoped_sees_every_row_as_before_projects_existed() {
    let db = setup().await;
    let p = member(ProjectSet::Unscoped).with_modules_off([off("tasks", A)]);
    // Isolation off: neither the project term nor the off pairs apply.
    assert_eq!(
        all_forms(&db, &p, Some("tasks")).await,
        set(&["tasks/A", "tasks/B", "tasks/none"])
    );
    assert_eq!(all_forms(&db, &p, None).await.len(), 9);
}

#[tokio::test]
async fn a_module_off_in_one_project_hides_that_projects_rows_only() {
    let db = setup().await;
    let p = member(ProjectSet::list([A, B])).with_modules_off([off("tasks", A)]);
    // Fixed form.
    assert_eq!(all_forms(&db, &p, Some("tasks")).await, set(&["tasks/B"]));
    assert_eq!(
        all_forms(&db, &p, Some("crm")).await,
        set(&["crm/A", "crm/B", "crm/none"])
    );
    // Mixed (unnest) form: tasks in A is gone, crm and people in A stay, null passes.
    assert_eq!(
        all_forms(&db, &p, None).await,
        set(&[
            "tasks/B",
            "crm/A",
            "crm/B",
            "people/A",
            "people/B",
            "people/none"
        ])
    );
    // Off in B leaves A untouched.
    let off_b = member(ProjectSet::list([A, B])).with_modules_off([off("tasks", B)]);
    assert_eq!(
        all_forms(&db, &off_b, Some("tasks")).await,
        set(&["tasks/A"])
    );
}

#[tokio::test]
async fn the_optional_form_keeps_its_null_row_when_the_module_is_off_in_a_project() {
    let db = setup().await;
    let p = member(ProjectSet::list([A, B])).with_modules_off([off("crm", A)]);
    assert_eq!(
        all_forms(&db, &p, Some("crm")).await,
        set(&["crm/B", "crm/none"])
    );
    let admin = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Session)
        .with_projects(ProjectSet::All)
        .with_modules_off([off("crm", A), off("tasks", B)]);
    assert_eq!(
        all_forms(&db, &admin, Some("crm")).await,
        set(&["crm/B", "crm/none"])
    );
    assert_eq!(
        all_forms(&db, &admin, Some("tasks")).await,
        set(&["tasks/A"])
    );
}

#[tokio::test]
async fn the_snapshot_predicate_applies_the_membership_term() {
    let db = setup().await;
    async fn snap(db: &TestDb, p: &Principal, term: ProjectTerm<'_>) -> BTreeSet<String> {
        let f = snapshot_predicate_in_project(p, "e", term).unwrap();
        let mut qb: QueryBuilder<Postgres> =
            QueryBuilder::new("select e.label from fx_proj e where e.module = 'tasks' and ");
        fragment::push(&mut qb, &f);
        qb.build_query_scalar::<String>()
            .fetch_all(db.admin())
            .await
            .unwrap()
            .into_iter()
            .collect()
    }
    let per = ProjectTerm::own("project_id", ProjectScope::PerProject);
    assert_eq!(
        snap(&db, &member(ProjectSet::list([A])), per).await,
        set(&["tasks/A"])
    );
    assert_eq!(
        snap(&db, &member(ProjectSet::List(vec![])), per).await,
        set(&[])
    );
    let admin = member(ProjectSet::All);
    assert_eq!(snap(&db, &admin, per).await, set(&["tasks/A", "tasks/B"]));
    assert_eq!(
        snap(&db, &Principal::system(), per).await,
        set(&["tasks/A", "tasks/B", "tasks/none"])
    );
    let opt = ProjectTerm::own("project_id", ProjectScope::Optional);
    assert_eq!(
        snap(&db, &member(ProjectSet::list([B])), opt).await,
        set(&["tasks/B", "tasks/none"])
    );
    // Isolation off: no term.
    assert_eq!(snap(&db, &member(ProjectSet::Unscoped), per).await.len(), 3);
}

/// The SQL terms and `can_see` + project rules of `decide_in_project` agree for the visible set.
#[tokio::test]
async fn the_pushed_terms_equal_the_rust_project_rule() {
    let db = setup().await;
    let principals = [
        member(ProjectSet::list([A])),
        member(ProjectSet::list([A, B])).with_modules_off([off("tasks", A), off("crm", B)]),
        member(ProjectSet::List(vec![])),
        member(ProjectSet::All).with_modules_off([off("crm", A)]),
        Principal::system(),
    ];
    for p in &principals {
        for module in ["tasks", "crm"] {
            let sql = all_forms(&db, p, Some(module)).await;
            let mut rust = BTreeSet::new();
            for (tag, project) in [("A", Some(A)), ("B", Some(B)), ("none", None)] {
                let r = Resource {
                    id: Uuid::nil(),
                    module,
                    visibility: Visibility::Org,
                    acl_principals: &[],
                    data_class: None,
                };
                let facts = wrapt_authz::ProjectFacts {
                    project,
                    scope: scope_of(module),
                    archived: false,
                    project_admin: false,
                    started_run: false,
                };
                assert_eq!(
                    can_see(p, &r, Visible::Content),
                    decide(p, Action::Read, &r) == Decision::Allow
                );
                if wrapt_authz::decide_in_project(p, Action::Read, &r, &facts)
                    == wrapt_authz::ProjectDecision::Allow
                {
                    rust.insert(format!("{module}/{tag}"));
                }
            }
            assert_eq!(sql, rust, "{module}");
        }
    }
}
