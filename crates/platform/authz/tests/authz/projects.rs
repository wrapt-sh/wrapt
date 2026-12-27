//! `decide_in_project` and the text of the project terms (ADR-0112). The SQL behaviour against
//! rows of two projects is tested in `wrapt-db` (`tests/project_predicate.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_authz::{
    Action, Decision, ModuleOff, ModuleTerm, Principal, PrincipalKind, ProjectDecision,
    ProjectFacts, ProjectScope, ProjectSet, ProjectTerm, Reason, Resource, Role, Visibility,
    Visible, decide, decide_in_project, visibility_predicate, visibility_predicate_in_project,
};
use wrapt_core::id::UserId;

const A: Uuid = Uuid::from_u128(0xA);
const B: Uuid = Uuid::from_u128(0xB);

fn person(role: Role, projects: ProjectSet) -> Principal {
    Principal::new(UserId::new(), role, PrincipalKind::Session).with_projects(projects)
}

fn res(module: &str) -> Resource<'_> {
    Resource {
        id: Uuid::from_u128(1),
        module,
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    }
}

fn text(p: &Principal, m: ModuleTerm<'_>, t: ProjectTerm<'_>) -> String {
    visibility_predicate_in_project(p, "e", Visible::Existence, m, t)
        .unwrap()
        .sql_with_placeholders()
}

#[test]
fn not_a_member_is_not_found_and_a_member_is_decided_as_before() {
    let facts = ProjectFacts::in_project(A);
    let r = res("tasks");
    let member = person(Role::Member, ProjectSet::list([A]));
    let outsider = person(Role::Member, ProjectSet::list([B]));
    assert_eq!(
        decide_in_project(&member, Action::Write, &r, &facts),
        ProjectDecision::Allow
    );
    for action in Action::ALL {
        assert_eq!(
            decide_in_project(&outsider, *action, &r, &facts),
            ProjectDecision::NotFound,
            "{action}"
        );
    }
    // A member of no project at all.
    let none = person(Role::Member, ProjectSet::List(vec![]));
    assert_eq!(
        decide_in_project(&none, Action::Read, &r, &facts),
        ProjectDecision::NotFound
    );
}

#[test]
fn a_module_off_in_the_project_is_not_found_only_there() {
    let p = person(Role::Member, ProjectSet::list([A, B])).with_modules_off([ModuleOff {
        module: "tasks".to_owned(),
        project: A,
    }]);
    let r = res("tasks");
    assert_eq!(
        decide_in_project(&p, Action::Read, &r, &ProjectFacts::in_project(A)),
        ProjectDecision::NotFound
    );
    assert_eq!(
        decide_in_project(&p, Action::Read, &r, &ProjectFacts::in_project(B)),
        ProjectDecision::Allow
    );
    // Another module in A is unaffected.
    assert_eq!(
        decide_in_project(
            &p,
            Action::Read,
            &res("notes"),
            &ProjectFacts::in_project(A)
        ),
        ProjectDecision::Allow
    );
}

#[test]
fn an_archived_project_refuses_writes_with_a_conflict_but_reads_and_admin_pass() {
    let facts = ProjectFacts {
        archived: true,
        ..ProjectFacts::in_project(A)
    };
    let admin = person(Role::Admin, ProjectSet::All);
    let r = res("tasks");
    for action in [
        Action::Write,
        Action::Comment,
        Action::Delete,
        Action::Share,
    ] {
        assert_eq!(
            decide_in_project(&admin, action, &r, &facts),
            ProjectDecision::Conflict,
            "{action}"
        );
    }
    assert_eq!(
        decide_in_project(&admin, Action::Read, &r, &facts),
        ProjectDecision::Allow
    );
    assert_eq!(
        decide_in_project(&admin, Action::Admin, &r, &facts),
        ProjectDecision::Allow
    );
    // Not allowed is reported before the conflict: a guest gets Forbidden, not Conflict.
    let guest = person(Role::Guest, ProjectSet::list([A]));
    let mut acl = res("tasks");
    let ids = [guest.user_id.as_uuid()];
    acl.visibility = Visibility::Restricted;
    acl.acl_principals = &ids;
    assert_eq!(
        decide_in_project(&guest, Action::Delete, &acl, &facts),
        ProjectDecision::Forbidden(Reason::Role)
    );
}

#[test]
fn project_admin_may_administer_like_a_workspace_admin_but_a_member_may_not() {
    let r = res("tasks");
    let member = person(Role::Member, ProjectSet::list([A]));
    let mut facts = ProjectFacts::in_project(A);
    assert_eq!(
        decide_in_project(&member, Action::Admin, &r, &facts),
        ProjectDecision::Forbidden(Reason::Role)
    );
    facts.project_admin = true;
    assert_eq!(
        decide_in_project(&member, Action::Admin, &r, &facts),
        ProjectDecision::Allow
    );
    // Not for a guest, and never for another project's admin flag on a non-member.
    let guest = person(Role::Guest, ProjectSet::list([A]));
    let ids = [guest.user_id.as_uuid()];
    let mut acl = res("tasks");
    acl.visibility = Visibility::Restricted;
    acl.acl_principals = &ids;
    assert_eq!(
        decide_in_project(&guest, Action::Admin, &acl, &facts),
        ProjectDecision::Forbidden(Reason::Role)
    );
    let outsider = person(Role::Member, ProjectSet::list([B]));
    assert_eq!(
        decide_in_project(&outsider, Action::Admin, &r, &facts),
        ProjectDecision::NotFound
    );
    // A workspace admin needs no project role.
    let admin = person(Role::Admin, ProjectSet::All);
    assert_eq!(
        decide_in_project(&admin, Action::Admin, &r, &ProjectFacts::in_project(A)),
        ProjectDecision::Allow
    );
}

#[test]
fn a_row_with_no_project_follows_the_module_scope() {
    let none_per = ProjectFacts {
        project: None,
        ..ProjectFacts::in_project(A)
    };
    let none_opt = ProjectFacts {
        scope: ProjectScope::Optional,
        ..none_per
    };
    let r = res("crm");
    for p in [
        person(Role::Member, ProjectSet::list([A])),
        person(Role::Admin, ProjectSet::All),
    ] {
        assert_eq!(
            decide_in_project(&p, Action::Read, &r, &none_per),
            ProjectDecision::NotFound
        );
        assert_eq!(
            decide_in_project(&p, Action::Read, &r, &none_opt),
            ProjectDecision::Allow
        );
    }
    // The reserved variant behaves as PerProject.
    let shareable = ProjectFacts {
        scope: ProjectScope::PerProjectShareable,
        ..none_per
    };
    assert_eq!(
        decide_in_project(
            &person(Role::Member, ProjectSet::list([A])),
            Action::Read,
            &r,
            &shareable
        ),
        ProjectDecision::NotFound
    );
    // The system principal reaches it.
    assert_eq!(
        decide_in_project(&Principal::system(), Action::Delete, &r, &none_per),
        ProjectDecision::Allow
    );
}

#[test]
fn unscoped_decides_exactly_like_decide_whatever_the_facts() {
    let p = person(Role::Member, ProjectSet::Unscoped).with_modules_off([ModuleOff {
        module: "tasks".to_owned(),
        project: A,
    }]);
    let facts = ProjectFacts {
        archived: true,
        project_admin: false,
        ..ProjectFacts::in_project(B)
    };
    let r = res("tasks");
    for action in Action::ALL {
        let want = match decide(&p, *action, &r) {
            Decision::Allow => ProjectDecision::Allow,
            Decision::NotFound => ProjectDecision::NotFound,
            Decision::Forbidden(x) => ProjectDecision::Forbidden(x),
        };
        assert_eq!(decide_in_project(&p, *action, &r, &facts), want, "{action}");
    }
}

#[test]
fn the_text_of_each_project_form() {
    let base = "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[])";
    let list = person(Role::Member, ProjectSet::list([A]));
    let all = person(Role::Admin, ProjectSet::All);
    let per = ProjectTerm::own("project_id", ProjectScope::PerProject);
    let opt = ProjectTerm::own("project_id", ProjectScope::Optional);
    let mixed = ProjectTerm::mixed("project_id", &["people"]);
    let fixed = ModuleTerm::Fixed("tasks");
    let col = ModuleTerm::Column("module");

    assert_eq!(
        text(&list, fixed, per),
        format!("{base} and e.project_id = any($3::uuid[]))")
    );
    assert_eq!(
        text(&list, fixed, opt),
        format!("{base} and (e.project_id = any($3::uuid[]) or e.project_id is null))")
    );
    assert_eq!(
        text(&list, col, mixed),
        format!(
            "{base} and (e.project_id = any($3::uuid[]) or (e.project_id is null and e.module = any($4::text[]))))"
        )
    );
    assert_eq!(
        text(&all, fixed, per),
        format!("{base} and e.project_id is not null)")
    );
    assert_eq!(text(&all, fixed, opt), format!("{base})"));
    assert_eq!(
        text(&all, col, mixed),
        format!("{base} and (e.project_id is not null or e.module = any($3::text[])))")
    );
    // Without a project term, or Unscoped, the legacy text.
    let legacy = visibility_predicate(&list, "e", Visible::Existence, fixed)
        .unwrap()
        .sql_with_placeholders();
    assert_eq!(text(&list, fixed, ProjectTerm::None), legacy);
    let unscoped = person(Role::Member, ProjectSet::Unscoped);
    assert_eq!(
        text(&unscoped, fixed, per),
        visibility_predicate(&unscoped, "e", Visible::Existence, fixed)
            .unwrap()
            .sql_with_placeholders()
    );
    // A mixed table with no workspace-level module is a per-project one.
    assert_eq!(
        text(&list, col, ProjectTerm::mixed("project_id", &[])),
        text(
            &list,
            col,
            ProjectTerm::own("project_id", ProjectScope::PerProject)
        )
    );
}

#[test]
fn the_text_of_the_shared_arm_and_that_other_terms_are_unchanged() {
    let base = "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[])";
    let list = person(Role::Member, ProjectSet::list([A, B]));
    let all = person(Role::Admin, ProjectSet::All);
    let share = ProjectTerm::shareable("project_id", "shared_project_ids");
    let fixed = ModuleTerm::Fixed("meetings");
    assert_eq!(
        text(&list, fixed, share),
        format!(
            "{base} and ((e.project_id = any($3::uuid[])) or e.shared_project_ids && $4::uuid[]))"
        )
    );
    assert_eq!(
        text(&all, fixed, share),
        format!(
            "{base} and ((e.project_id is not null) or cardinality(e.shared_project_ids) > 0))"
        )
    );
    // Meetings off in B: `$on_ids` leaves B out and the home term gains its off arm
    let off_b = list.clone().with_modules_off([ModuleOff {
        module: "meetings".to_owned(),
        project: B,
    }]);
    let t = text(&off_b, fixed, share);
    assert!(
        t.ends_with(
            " and ((e.project_id = any($3::uuid[]) and e.project_id <> all($4::uuid[])) or e.shared_project_ids && $5::uuid[]))"
        ),
        "{t}"
    );
    // mixed table: only shareable modules
    let mixed =
        ProjectTerm::mixed("project_id", &["people"]).shared("shared_project_ids", &["meetings"]);
    let t = text(&list, ModuleTerm::Column("module"), mixed);
    assert!(
        t.ends_with(
            " and (((e.project_id = any($3::uuid[]) or (e.project_id is null and e.module = any($4::text[])))) or (e.module = any($5::text[]) and e.shared_project_ids && $6::uuid[])))"
        ),
        "{t}"
    );
    // the same terms with no shared column, and every Unscoped principal, keep the legacy text
    let per = ProjectTerm::own("project_id", ProjectScope::PerProject);
    let legacy_shareable = ProjectTerm::own("project_id", ProjectScope::PerProjectShareable);
    assert_eq!(
        text(&list, fixed, legacy_shareable),
        text(&list, fixed, per)
    );
    let unscoped = person(Role::Member, ProjectSet::Unscoped);
    assert_eq!(
        text(&unscoped, fixed, share),
        text(&unscoped, fixed, ProjectTerm::None)
    );
    assert_eq!(
        text(&unscoped, ModuleTerm::Column("module"), mixed),
        text(&unscoped, ModuleTerm::Column("module"), ProjectTerm::None)
    );
}

#[test]
fn the_off_terms() {
    let off = |m: &str, p: Uuid| ModuleOff {
        module: m.to_owned(),
        project: p,
    };
    let p = person(Role::Member, ProjectSet::list([A, B]))
        .with_modules_off([off("tasks", A), off("crm", B)]);
    let per = ProjectTerm::own("project_id", ProjectScope::PerProject);
    let opt = ProjectTerm::own("project_id", ProjectScope::Optional);
    let t = text(&p, ModuleTerm::Fixed("tasks"), per);
    assert!(t.ends_with(" and e.project_id <> all($4::uuid[]))"), "{t}");
    let t = text(&p, ModuleTerm::Fixed("crm"), opt);
    assert!(
        t.ends_with(" and (e.project_id is null or e.project_id <> all($4::uuid[])))"),
        "{t}"
    );
    let t = text(
        &p,
        ModuleTerm::Column("module"),
        ProjectTerm::mixed("project_id", &["people"]),
    );
    assert!(
        t.ends_with(
            " and not exists (select 1 from unnest($5::text[], $6::uuid[]) o(m, p) where o.p = e.project_id and (o.m = e.module or (e.module = 'directory' and o.m = 'crm'))))"
        ),
        "{t}"
    );
    // A module with no off pair adds nothing in the fixed form.
    let t = text(&p, ModuleTerm::Fixed("notes"), per);
    assert!(!t.contains("<> all"), "{t}");
}

#[test]
fn an_invalid_project_column_is_refused() {
    let p = person(Role::Member, ProjectSet::list([A]));
    let bad = ProjectTerm::own("project id", ProjectScope::PerProject);
    assert!(
        visibility_predicate_in_project(&p, "e", Visible::Content, ModuleTerm::Fixed("tasks"), bad)
            .is_err()
    );
}

#[test]
fn a_started_run_is_not_refused_by_an_archived_project() {
    let r = res("threads");
    let member = person(Role::Member, ProjectSet::list([A]));
    let archived = ProjectFacts {
        archived: true,
        ..ProjectFacts::in_project(A)
    };
    let started = ProjectFacts {
        started_run: true,
        ..archived
    };
    for action in [
        Action::Write,
        Action::Comment,
        Action::Delete,
        Action::Share,
    ] {
        assert_eq!(
            decide_in_project(&member, action, &r, &archived),
            ProjectDecision::Conflict,
            "normal row {action}"
        );
        assert_eq!(
            decide_in_project(&member, action, &r, &started),
            ProjectDecision::Allow,
            "started run {action}"
        );
        // Not archived: unchanged either way.
        let open = ProjectFacts {
            started_run: true,
            ..ProjectFacts::in_project(A)
        };
        assert_eq!(
            decide_in_project(&member, action, &r, &open),
            decide_in_project(&member, action, &r, &ProjectFacts::in_project(A)),
            "{action}"
        );
    }
    // A started run does not widen access: an outsider still gets NotFound.
    let outsider = person(Role::Member, ProjectSet::list([B]));
    assert_eq!(
        decide_in_project(&outsider, Action::Write, &r, &started),
        ProjectDecision::NotFound
    );
    // Unscoped is unchanged.
    let unscoped = person(Role::Member, ProjectSet::Unscoped);
    assert_eq!(
        decide_in_project(&unscoped, Action::Write, &r, &started),
        decide_in_project(&unscoped, Action::Write, &r, &archived)
    );
}
