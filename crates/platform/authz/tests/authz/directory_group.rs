//! The crm/directory group of DR5a (ADR-0126 section 9): while `P` and `C` are still owned by
//! the CRM, and again after a rollback from the release that moved them to the Directory, a
//! row of module `directory` is readable and writable through `crm:*` scopes as well as
//! `directory:*` ones, a `crm` row never through a `directory` scope, and a limit on a CRM
//! entity limits the Directory's view of it. The Rust decisions and the SQL fragments are one
//! rule.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_authz::{
    Action, Decision, ModuleOff, ModuleTerm, Principal, PrincipalKind, ProjectDecision,
    ProjectFacts, ProjectScope, ProjectSet, ProjectTerm, Reason, Resource, ResourceLimit, Role,
    ScopeSet, SqlPart, SqlValue, Visibility, Visible, can_see, decide, decide_in_project,
    module_readable, module_writable, sources_readable, visibility_predicate,
    visibility_predicate_in_project,
};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{AgentScope, LimitedEntity};
use wrapt_core::refs::Ref;

fn scoped(scopes: &[&str]) -> Principal {
    let set: ScopeSet = scopes.iter().map(|s| s.parse().unwrap()).collect();
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Pat).with_scopes(set)
}

fn limited(module: &str, id: Uuid, scopes: &[&str]) -> Principal {
    let mut p = scoped(scopes);
    p.kind = PrincipalKind::Agent;
    p.with_agent(
        AgentScope::new(
            GrantId::new(),
            "TH-1".parse::<Ref>().unwrap(),
            "2026-12-07T10:00:00Z".parse().unwrap(),
        )
        .with_resource_limit(ResourceLimit::new([LimitedEntity {
            module: module.to_owned(),
            id,
            reference: "P-1".parse().unwrap(),
        }])),
    )
}

fn row<'a>(module: &'a str, id: Uuid) -> Resource<'a> {
    Resource {
        id,
        module,
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    }
}

fn text_binds(f: &wrapt_authz::SqlFragment) -> Vec<Vec<String>> {
    f.parts()
        .iter()
        .filter_map(|p| match p {
            SqlPart::Bind(SqlValue::TextArray(v)) => Some(v.clone()),
            _ => None,
        })
        .collect()
}

fn uuid_binds(f: &wrapt_authz::SqlFragment) -> Vec<Vec<Uuid>> {
    f.parts()
        .iter()
        .filter_map(|p| match p {
            SqlPart::Bind(SqlValue::UuidArray(v)) => Some(v.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_directory_row_is_readable_and_writable_through_crm_or_directory_scopes() {
    let dir = Uuid::from_u128(1);
    for (scopes, read, write) in [
        (&["crm:read"][..], true, false),
        (&["crm:write"][..], true, true),
        (&["directory:read"][..], true, false),
        (&["directory:write"][..], true, true),
        (&["web:read", "tasks:write"][..], false, false),
        (&["campaigns:admin"][..], false, false),
    ] {
        let p = scoped(scopes);
        assert_eq!(module_readable(&p, "directory"), read, "{scopes:?}");
        assert_eq!(module_writable(&p, "directory"), write, "{scopes:?}");
        assert_eq!(can_see(&p, &row("directory", dir), Visible::Content), read);
        let decision = decide(&p, Action::Write, &row("directory", dir));
        let expected = match (read, write) {
            (false, _) => Decision::NotFound,
            (true, false) => Decision::Forbidden(Reason::Scope),
            (true, true) => Decision::Allow,
        };
        assert_eq!(decision, expected, "{scopes:?}");
    }
    // unscoped principals pass, as for every module
    let session = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session);
    assert!(module_readable(&session, "directory") && module_writable(&session, "directory"));
}

#[test]
fn a_crm_row_never_opens_through_a_directory_scope() {
    let p = scoped(&["directory:admin"]);
    assert!(!module_readable(&p, "crm"));
    assert!(!module_writable(&p, "crm"));
    assert_eq!(
        decide(&p, Action::Read, &row("crm", Uuid::from_u128(2))),
        Decision::NotFound
    );
    // admin on the group's other door is not an implicit crm scope either
    assert_eq!(
        decide(&p, Action::Admin, &row("crm", Uuid::from_u128(2))),
        Decision::NotFound
    );
}

#[test]
fn comment_and_admin_actions_follow_the_same_group() {
    let id = Uuid::from_u128(3);
    let p = scoped(&["crm:read", "comments:write"]);
    assert_eq!(
        decide(&p, Action::Comment, &row("directory", id)),
        Decision::Allow
    );
    let admin = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Pat)
        .with_scopes(["crm:admin"].iter().map(|s| s.parse().unwrap()).collect());
    assert_eq!(
        decide(&admin, Action::Admin, &row("directory", id)),
        Decision::Allow
    );
    let admin_write_only = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Pat)
        .with_scopes(["crm:write"].iter().map(|s| s.parse().unwrap()).collect());
    assert_eq!(
        decide(&admin_write_only, Action::Admin, &row("directory", id)),
        Decision::Forbidden(Reason::Scope)
    );
}

#[test]
fn the_column_term_lists_directory_for_crm_and_directory_readers_only() {
    let binds = |scopes: &[&str]| {
        let f = visibility_predicate(
            &scoped(scopes),
            "e",
            Visible::Existence,
            ModuleTerm::Column("module"),
        )
        .unwrap();
        text_binds(&f).into_iter().next().unwrap_or_default()
    };
    let crm = binds(&["crm:read"]);
    assert!(
        crm.contains(&"crm".to_owned()) && crm.contains(&"directory".to_owned()),
        "{crm:?}"
    );
    let dir = binds(&["directory:read"]);
    assert!(dir.contains(&"directory".to_owned()), "{dir:?}");
    assert!(
        !dir.contains(&"crm".to_owned()),
        "a directory scope never opens crm rows: {dir:?}"
    );
    let web = binds(&["web:read"]);
    assert_eq!(web, ["web"], "web:read sees no directory row");
}

#[test]
fn the_fixed_term_is_off_without_a_door_to_directory() {
    let fixed = |scopes: &[&str]| {
        visibility_predicate(
            &scoped(scopes),
            "d",
            Visible::Existence,
            ModuleTerm::Fixed("directory"),
        )
        .unwrap()
        .sql_with_placeholders()
    };
    assert_eq!(fixed(&["web:read"]), "(false)");
    assert_ne!(fixed(&["crm:read"]), "(false)");
    assert_ne!(fixed(&["directory:read"]), "(false)");
    // and `crm` is not opened by a directory scope
    let crm_fixed = visibility_predicate(
        &scoped(&["directory:read"]),
        "d",
        Visible::Existence,
        ModuleTerm::Fixed("crm"),
    )
    .unwrap();
    assert_eq!(crm_fixed.sql_with_placeholders(), "(false)");
}

#[test]
fn a_limit_on_a_crm_entity_limits_directory_in_rust_and_sql() {
    let (mine, other) = (Uuid::from_u128(10), Uuid::from_u128(11));
    for stored in ["crm", "directory"] {
        let p = limited(stored, mine, &["crm:read", "directory:read"]);
        for module in ["crm", "directory"] {
            assert!(
                can_see(&p, &row(module, mine), Visible::Content),
                "{stored} {module}"
            );
            assert!(
                !can_see(&p, &row(module, other), Visible::Content),
                "{stored} {module}"
            );
            let f =
                visibility_predicate(&p, "x", Visible::Content, ModuleTerm::Fixed(module)).unwrap();
            assert!(
                f.sql_with_placeholders().contains("x.id = any("),
                "{stored} {module}"
            );
            assert!(uuid_binds(&f).contains(&vec![mine]), "{stored} {module}");
        }
        assert!(
            !can_see(&p, &row("tasks", other), Visible::Content),
            "no tasks scope"
        );
        let col =
            visibility_predicate(&p, "e", Visible::Content, ModuleTerm::Column("module")).unwrap();
        let limited_modules = text_binds(&col).into_iter().nth(1).unwrap();
        assert_eq!(limited_modules, ["crm", "directory"], "{stored}");
    }
    // another module is not touched by the group
    let p = limited("crm", mine, &["crm:read", "tasks:read"]);
    assert!(can_see(&p, &row("tasks", other), Visible::Content));
}

#[test]
fn the_module_off_term_of_a_directory_row_follows_crm_or_directory() {
    let project = Uuid::from_u128(0xaa);
    let facts = ProjectFacts::in_project(project);
    let off = |module: &str| ModuleOff {
        module: module.to_owned(),
        project,
    };
    let base = || {
        Principal::new(UserId::new(), Role::Member, PrincipalKind::Session)
            .with_projects(ProjectSet::List(vec![project]))
    };
    let id = Uuid::from_u128(5);
    for (off_module, directory_row, crm_row) in [
        ("crm", ProjectDecision::NotFound, ProjectDecision::NotFound),
        (
            "directory",
            ProjectDecision::NotFound,
            ProjectDecision::Allow,
        ),
        ("tasks", ProjectDecision::Allow, ProjectDecision::Allow),
    ] {
        let p = base().with_modules_off([off(off_module)]);
        let r = row("directory", id);
        assert_eq!(
            decide_in_project(&p, Action::Read, &r, &facts),
            directory_row,
            "{off_module}"
        );
        let c = row("crm", id);
        assert_eq!(
            decide_in_project(&p, Action::Read, &c, &facts),
            crm_row,
            "{off_module}"
        );
    }
    // the SQL terms: own table of the Directory, and a mixed table
    let p = base().with_modules_off([off("crm")]);
    let own = visibility_predicate_in_project(
        &p,
        "d",
        Visible::Existence,
        ModuleTerm::Fixed("directory"),
        ProjectTerm::own("project_id", ProjectScope::PerProject),
    )
    .unwrap();
    assert!(
        own.sql_with_placeholders().contains("d.project_id <> all("),
        "{}",
        own.sql_with_placeholders()
    );
    assert!(
        uuid_binds(&own)
            .iter()
            .filter(|v| v == &&vec![project])
            .count()
            >= 2
    );
    let mixed = visibility_predicate_in_project(
        &p,
        "e",
        Visible::Existence,
        ModuleTerm::Column("module"),
        ProjectTerm::mixed("project_id", &[]),
    )
    .unwrap();
    assert!(
        mixed.sql_with_placeholders().contains("'directory'"),
        "{}",
        mixed.sql_with_placeholders()
    );
}

#[test]
fn the_sources_term_and_its_rust_counterpart_agree() {
    let sources = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    let system = Principal::system();
    let session = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session);
    assert!(sources_readable(&system, &sources(&[])));
    assert!(
        sources_readable(&session, &sources(&["web"])),
        "unscoped passes"
    );
    assert!(sources_readable(&session, &sources(&[])));
    for (scopes, row_sources, expected) in [
        (&["crm:read"][..], &["crm"][..], true),
        (&["crm:read"][..], &["crm", "web"][..], true),
        (&["crm:read"][..], &["web"][..], false),
        (&["crm:read"][..], &[][..], false),
        (&["web:read"][..], &["web", "campaigns"][..], true),
        (&["campaigns:read"][..], &["web"][..], false),
        (&["directory:read"][..], &["web"][..], true),
        (&["directory:read"][..], &[][..], true),
        (&["directory:write"][..], &["campaigns"][..], true),
        (&["tasks:read"][..], &["crm"][..], false),
    ] {
        let p = scoped(scopes);
        let owned = sources(row_sources);
        assert_eq!(
            sources_readable(&p, &owned),
            expected,
            "{scopes:?} {row_sources:?}"
        );
    }
}

#[test]
fn the_sources_predicate_text() {
    let text = |p: &Principal| {
        visibility_predicate(p, "d", Visible::Existence, ModuleTerm::Sources("sources")).unwrap()
    };
    let scoped_f = text(&scoped(&["crm:read", "web:read"]));
    let sql = scoped_f.sql_with_placeholders();
    assert!(sql.contains("d.sources && "), "{sql}");
    let mut binds = text_binds(&scoped_f);
    binds[0].sort();
    assert_eq!(
        binds,
        [["crm", "web"].map(str::to_owned).to_vec()],
        "raw scope modules"
    );
    // a directory:read holder, an unscoped session and the system have no sources term
    for p in [
        scoped(&["directory:read"]),
        Principal::new(UserId::new(), Role::Member, PrincipalKind::Session),
    ] {
        let sql = text(&p).sql_with_placeholders();
        assert!(!sql.contains("sources"), "{sql}");
    }
    assert_eq!(text(&Principal::system()).sql_with_placeholders(), "(true)");
    // no scope at all: nothing overlaps
    let none = scoped(&[]);
    assert_eq!(text_binds(&text(&none)), [Vec::<String>::new()]);
    // a bad column name is refused
    assert!(
        visibility_predicate(&none, "d", Visible::Existence, ModuleTerm::Sources("a b")).is_err()
    );
}

#[test]
fn the_sources_term_follows_the_project_and_limit_rules_of_directory() {
    let project = Uuid::from_u128(0xbb);
    let p = Principal::new(UserId::new(), Role::Member, PrincipalKind::Pat)
        .with_scopes(["crm:read"].iter().map(|s| s.parse().unwrap()).collect())
        .with_projects(ProjectSet::List(vec![project]))
        .with_modules_off([ModuleOff {
            module: "crm".to_owned(),
            project,
        }]);
    let f = visibility_predicate_in_project(
        &p,
        "d",
        Visible::Existence,
        ModuleTerm::Sources("sources"),
        ProjectTerm::own("project_id", ProjectScope::PerProject),
    )
    .unwrap();
    let sql = f.sql_with_placeholders();
    assert!(sql.contains("d.project_id = any("), "{sql}");
    assert!(sql.contains("d.project_id <> all("), "{sql}");
    let limited = limited("crm", Uuid::from_u128(77), &["crm:read"]);
    let f = visibility_predicate(
        &limited,
        "d",
        Visible::Existence,
        ModuleTerm::Sources("sources"),
    )
    .unwrap();
    assert!(f.sql_with_placeholders().contains("d.id = any("));
}
