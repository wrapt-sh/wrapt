//! The shared arm of the project term (ADR-0112, PJ4S): rows of a shareable module have a home
//! project and a list of projects they are shared with. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use sqlx::{Postgres, QueryBuilder, query};
use uuid::Uuid;
use wrapt_authz::{
    ModuleOff, ModuleTerm, Principal, PrincipalKind, ProjectSet, ProjectTerm, Role, Visible,
    visibility_predicate_classes_in_project, visibility_predicate_in_project,
};
use wrapt_core::id::UserId;
use wrapt_db::fragment;
use wrapt_testkit::TestDb;

const A: Uuid = Uuid::from_u128(0xA);
const B: Uuid = Uuid::from_u128(0xB);
const C: Uuid = Uuid::from_u128(0xC);
const WORKSPACE_LEVEL: &[&str] = &["people"];
const SHAREABLE: &[&str] = &["meetings"];

async fn setup() -> TestDb {
    let db = TestDb::empty().await.unwrap();
    query("create table fx_shared (label text primary key, id uuid not null, module text not null, visibility text not null, acl_principals uuid[] not null, data_class text, data_classes text[] not null, project_id uuid, shared_project_ids uuid[] not null default '{}')")
        .execute(db.admin())
        .await
        .unwrap();
    let rows: [(&str, &str, Option<Uuid>, Vec<Uuid>); 6] = [
        ("m_ab", "meetings", Some(A), vec![B]),
        ("m_a", "meetings", Some(A), vec![]),
        ("m_ba", "meetings", Some(B), vec![A]),
        ("t_ab", "tasks", Some(A), vec![B]),
        ("t_b", "tasks", Some(B), vec![]),
        ("p_none", "people", None, vec![]),
    ];
    for (n, (label, module, home, shared)) in rows.into_iter().enumerate() {
        query("insert into fx_shared values ($1, $2, $3, 'org', '{}', null, '{}', $4, $5)")
            .bind(label)
            .bind(Uuid::from_u128(0x2000 + n as u128))
            .bind(module)
            .bind(home)
            .bind(shared)
            .execute(db.admin())
            .await
            .unwrap();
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

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[derive(Clone, Copy)]
enum Table {
    /// Meetings' own table: `module = 'meetings'` and the shareable own-table term.
    MeetingsOwn,
    /// Tasks' own table: a per-project term with no shared column.
    TasksOwn,
    /// `graph.entity`-shaped: every module, the mixed term with the shared arm.
    Mixed,
}

async fn select(db: &TestDb, p: &Principal, table: Table) -> BTreeSet<String> {
    let (module, project, fixed) = match table {
        Table::MeetingsOwn => (
            ModuleTerm::Fixed("meetings"),
            ProjectTerm::shareable("project_id", "shared_project_ids"),
            Some("meetings"),
        ),
        Table::TasksOwn => (
            ModuleTerm::Fixed("tasks"),
            ProjectTerm::own("project_id", wrapt_authz::ProjectScope::PerProject),
            Some("tasks"),
        ),
        Table::Mixed => (
            ModuleTerm::Column("module"),
            ProjectTerm::mixed("project_id", WORKSPACE_LEVEL)
                .shared("shared_project_ids", SHAREABLE),
            None,
        ),
    };
    let forms = [
        visibility_predicate_in_project(p, "e", Visible::Content, module, project).unwrap(),
        visibility_predicate_classes_in_project(p, "e", Visible::Content, module, project).unwrap(),
    ];
    let mut out: Vec<BTreeSet<String>> = Vec::new();
    for f in forms {
        let mut qb: QueryBuilder<Postgres> =
            QueryBuilder::new("select e.label from fx_shared e where ");
        if let Some(m) = fixed {
            qb.push("e.module = ");
            qb.push_bind(m.to_owned());
            qb.push(" and ");
        }
        fragment::push(&mut qb, &f);
        out.push(
            qb.build_query_scalar::<String>()
                .fetch_all(db.admin())
                .await
                .unwrap()
                .into_iter()
                .collect(),
        );
    }
    assert_eq!(out[0], out[1], "the two forms agree");
    out.remove(0)
}

#[tokio::test]
async fn a_member_of_the_target_sees_a_shared_meeting_and_a_non_member_does_not() {
    let db = setup().await;
    // B: the meeting home in B, and the one shared into B; not the unshared one of A
    assert_eq!(
        select(&db, &member(ProjectSet::list([B])), Table::MeetingsOwn).await,
        set(&["m_ab", "m_ba"])
    );
    // A: home rows and the one shared into A
    assert_eq!(
        select(&db, &member(ProjectSet::list([A])), Table::MeetingsOwn).await,
        set(&["m_ab", "m_a", "m_ba"])
    );
    // a non-member sees nothing
    assert_eq!(
        select(&db, &member(ProjectSet::list([C])), Table::MeetingsOwn).await,
        set(&[])
    );
    // unshared: the share is gone at once
    query("update fx_shared set shared_project_ids = '{}' where label = 'm_ab'")
        .execute(db.admin())
        .await
        .unwrap();
    assert_eq!(
        select(&db, &member(ProjectSet::list([B])), Table::MeetingsOwn).await,
        set(&["m_ba"])
    );
}

#[tokio::test]
async fn a_home_only_member_still_sees_the_meeting() {
    let db = setup().await;
    let p = member(ProjectSet::list([A]));
    assert!(select(&db, &p, Table::MeetingsOwn).await.contains("m_a"));
}

#[tokio::test]
async fn meetings_switched_off_in_the_target_hides_the_shared_meeting_there() {
    let db = setup().await;
    // B only, Meetings off in B: nothing (home rows of B are hidden by the home rule too)
    let p = member(ProjectSet::list([B])).with_modules_off([off("meetings", B)]);
    assert_eq!(select(&db, &p, Table::MeetingsOwn).await, set(&[]));
    // A and B with Meetings off in B: the A rows stay, and m_ba is still reachable through A
    let p = member(ProjectSet::list([A, B])).with_modules_off([off("meetings", B)]);
    assert_eq!(
        select(&db, &p, Table::MeetingsOwn).await,
        set(&["m_ab", "m_a", "m_ba"])
    );
    // A and B with Meetings off in A: the A rows are gone, m_ab stays through B
    let p = member(ProjectSet::list([A, B])).with_modules_off([off("meetings", A)]);
    assert_eq!(
        select(&db, &p, Table::MeetingsOwn).await,
        set(&["m_ab", "m_ba"])
    );
    // another module's switch changes nothing
    let p = member(ProjectSet::list([B])).with_modules_off([off("tasks", B)]);
    assert_eq!(
        select(&db, &p, Table::MeetingsOwn).await,
        set(&["m_ab", "m_ba"])
    );
}

#[tokio::test]
async fn a_workspace_admin_reads_through_an_enabled_target_when_the_home_module_is_off() {
    let db = setup().await;
    let admin = |off_pairs: Vec<ModuleOff>| {
        Principal::new(UserId::new(), Role::Admin, PrincipalKind::Session)
            .with_projects(ProjectSet::All)
            .with_modules_off(off_pairs)
    };
    assert_eq!(
        select(&db, &admin(vec![]), Table::MeetingsOwn).await,
        set(&["m_ab", "m_a", "m_ba"])
    );
    // Meetings off in A: m_a (home A, not shared) is hidden, m_ab stays through enabled B
    assert_eq!(
        select(&db, &admin(vec![off("meetings", A)]), Table::MeetingsOwn).await,
        set(&["m_ab", "m_ba"])
    );
    // off in both A and B: m_ab and m_a are hidden, m_ba (home B off, shared A off) too
    assert_eq!(
        select(
            &db,
            &admin(vec![off("meetings", A), off("meetings", B)]),
            Table::MeetingsOwn
        )
        .await,
        set(&[])
    );
}

#[tokio::test]
async fn the_mixed_table_shares_only_rows_of_shareable_modules() {
    let db = setup().await;
    // B: its own rows, the meetings shared into B, not the task shared "into" B
    assert_eq!(
        select(&db, &member(ProjectSet::list([B])), Table::Mixed).await,
        set(&["m_ab", "m_ba", "t_b", "p_none"])
    );
    assert_eq!(
        select(&db, &member(ProjectSet::list([A])), Table::Mixed).await,
        set(&["m_ab", "m_a", "m_ba", "t_ab", "p_none"])
    );
    assert_eq!(
        select(&db, &member(ProjectSet::list([C])), Table::Mixed).await,
        set(&["p_none"])
    );
    // Meetings off in B: the shared arm is closed in B, tasks are untouched
    let p = member(ProjectSet::list([B])).with_modules_off([off("meetings", B)]);
    assert_eq!(select(&db, &p, Table::Mixed).await, set(&["t_b", "p_none"]));
    // an admin with Meetings off in A still reads m_ab through B
    let admin = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Session)
        .with_projects(ProjectSet::All)
        .with_modules_off([off("meetings", A)]);
    assert_eq!(
        select(&db, &admin, Table::Mixed).await,
        set(&["m_ab", "m_ba", "t_ab", "t_b", "p_none"])
    );
}

#[tokio::test]
async fn other_modules_and_unscoped_principals_are_unchanged() {
    let db = setup().await;
    // a table with no shared column: the home term only, even for a row that has a shared list
    assert_eq!(
        select(&db, &member(ProjectSet::list([B])), Table::TasksOwn).await,
        set(&["t_b"])
    );
    // isolation off: every row, shared or not
    assert_eq!(
        select(&db, &member(ProjectSet::Unscoped), Table::Mixed).await,
        set(&["m_ab", "m_a", "m_ba", "t_ab", "t_b", "p_none"])
    );
}
