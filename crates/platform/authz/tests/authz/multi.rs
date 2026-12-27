//! `visibility_predicate_multi`: the Content-level predicate for rows with several data classes
//! (ADR-0011 D4). The SQL equivalence with `visibility_predicate` is tested in `wrapt-db`
//! (`tests/fragment.rs`), where a database is available.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_authz::{
    AgentScope, AuthzError, DataClassSet, LimitedEntity, ModuleTerm, Principal, PrincipalKind,
    ResourceLimit, Role, ScopeSet, SqlPart, SqlValue, Visible, visibility_predicate,
    visibility_predicate_multi,
};
use wrapt_core::id::{GrantId, UserId};

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse().unwrap()).collect()
}

fn member() -> Principal {
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Session)
}

fn multi(p: &Principal, m: ModuleTerm<'_>) -> wrapt_authz::SqlFragment {
    visibility_predicate_multi(p, "d", "entity_id", m).unwrap()
}

fn text(p: &Principal, m: ModuleTerm<'_>) -> String {
    multi(p, m).sql_with_placeholders()
}

fn binds(f: &wrapt_authz::SqlFragment) -> Vec<SqlValue> {
    f.parts()
        .iter()
        .filter_map(|part| match part {
            SqlPart::Bind(v) => Some(v.clone()),
            SqlPart::Sql(_) => None,
        })
        .collect()
}

fn limited_agent() -> Principal {
    let scope = AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        "2026-10-24T10:00:00Z".parse().unwrap(),
    )
    .with_resource_limit(ResourceLimit::new([
        LimitedEntity {
            module: "tasks".to_owned(),
            id: Uuid::from_u128(2),
            reference: "T-2".parse().unwrap(),
        },
        LimitedEntity {
            module: "tasks".to_owned(),
            id: Uuid::from_u128(1),
            reference: "T-1".parse().unwrap(),
        },
    ]));
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(&["tasks:write", "notes:write"]))
        .with_agent(scope)
}

#[test]
fn the_text_is_the_content_text_with_the_array_term() {
    let p = member();
    assert_eq!(
        text(&p, ModuleTerm::Column("module")),
        "(((d.visibility = 'org' and not $1) or d.acl_principals && $2::uuid[]) \
         and d.data_classes <@ $3::text[])"
    );
    let scoped = member().with_scopes(scopes(&["tasks:write", "notes:read", "dc:revenue"]));
    assert_eq!(
        text(&scoped, ModuleTerm::Column("module")),
        "(((d.visibility = 'org' and not $1) or d.acl_principals && $2::uuid[]) \
         and d.module = any($3::text[]) \
         and d.data_classes <@ $4::text[])"
    );
    assert_eq!(
        text(&scoped, ModuleTerm::Fixed("tasks")),
        "(((d.visibility = 'org' and not $1) or d.acl_principals && $2::uuid[]) \
         and d.data_classes <@ $3::text[])"
    );
    // The same principal, the same binds as the single-class Content predicate.
    let single =
        visibility_predicate(&scoped, "d", Visible::Content, ModuleTerm::Column("module")).unwrap();
    assert_eq!(
        binds(&single),
        binds(&multi(&scoped, ModuleTerm::Column("module")))
    );
}

#[test]
fn the_limit_compares_the_id_column() {
    let p = limited_agent();
    assert_eq!(
        text(&p, ModuleTerm::Column("module")),
        "(((d.visibility = 'org' and not $1) or d.acl_principals && $2::uuid[]) \
         and d.module = any($3::text[]) \
         and (d.module <> all($4::text[]) or d.entity_id = any($5::uuid[])) \
         and d.data_classes <@ $6::text[])"
    );
    let b = binds(&multi(&p, ModuleTerm::Column("module")));
    assert_eq!(b[3], SqlValue::TextArray(vec!["tasks".into()]));
    assert_eq!(
        b[4],
        SqlValue::UuidArray(vec![Uuid::from_u128(1), Uuid::from_u128(2)])
    );
    assert_eq!(
        text(&p, ModuleTerm::Fixed("tasks")),
        "(((d.visibility = 'org' and not $1) or d.acl_principals && $2::uuid[]) \
         and d.entity_id = any($3::uuid[]) \
         and d.data_classes <@ $4::text[])"
    );
    // A module the limit does not name is governed by scopes alone.
    assert_eq!(
        text(&p, ModuleTerm::Fixed("notes")),
        "(((d.visibility = 'org' and not $1) or d.acl_principals && $2::uuid[]) \
         and d.data_classes <@ $3::text[])"
    );
}

#[test]
fn a_guest_binds_the_guest_flag_so_no_org_row_matches() {
    let guest = Principal::new(UserId::new(), Role::Guest, PrincipalKind::Session);
    let b = binds(&multi(&guest, ModuleTerm::Column("module")));
    assert_eq!(b[0], SqlValue::Bool(true));
    let m = binds(&multi(&member(), ModuleTerm::Column("module")));
    assert_eq!(m[0], SqlValue::Bool(false));
}

#[test]
fn the_classes_are_the_effective_ones() {
    // Without data classes: an empty list, so only documents with no class pass.
    let b = binds(&multi(&member(), ModuleTerm::Column("module")));
    assert_eq!(b[2], SqlValue::TextArray(Vec::new()));
    // Held classes are bound by wire name; secrets is dropped for an agent.
    let human = member().with_data_classes(DataClassSet::ALL);
    let SqlValue::TextArray(all) = binds(&multi(&human, ModuleTerm::Column("module")))[2].clone()
    else {
        panic!("classes are a text array");
    };
    assert!(all.contains(&"crm.pii".to_owned()), "{all:?}");
    assert!(all.contains(&"secrets".to_owned()), "{all:?}");
    let agent = Principal::new(UserId::new(), Role::Member, PrincipalKind::Agent)
        .with_data_classes(DataClassSet::ALL);
    let SqlValue::TextArray(for_agent) =
        binds(&multi(&agent, ModuleTerm::Column("module")))[2].clone()
    else {
        panic!("classes are a text array");
    };
    assert!(for_agent.contains(&"crm.pii".to_owned()), "{for_agent:?}");
    assert!(!for_agent.contains(&"secrets".to_owned()), "{for_agent:?}");
}

#[test]
fn a_pat_without_module_read_matches_no_row_of_that_module() {
    let pat = Principal::new(UserId::new(), Role::Member, PrincipalKind::Pat)
        .with_scopes(scopes(&["notes:read"]));
    let f = multi(&pat, ModuleTerm::Column("module"));
    assert!(
        f.sql_with_placeholders()
            .contains("d.module = any($3::text[])")
    );
    assert_eq!(binds(&f)[2], SqlValue::TextArray(vec!["notes".into()]));
    assert_eq!(text(&pat, ModuleTerm::Fixed("tasks")), "(false)");
}

#[test]
fn system_sees_everything_and_an_unreadable_fixed_module_nothing() {
    assert_eq!(
        text(&Principal::system(), ModuleTerm::Column("module")),
        "(true)"
    );
    assert!(binds(&multi(&Principal::system(), ModuleTerm::Fixed("tasks"))).is_empty());
}

#[test]
fn bad_identifiers_are_rejected() {
    let p = member();
    for bad in ["", "E", "1a", "a.b", "a b", "a;b", "a-b", "é", "a\"b"] {
        assert_eq!(
            visibility_predicate_multi(&p, bad, "entity_id", ModuleTerm::Fixed("tasks")),
            Err(AuthzError::InvalidIdentifier),
            "alias {bad:?}"
        );
        assert_eq!(
            visibility_predicate_multi(&p, "d", bad, ModuleTerm::Fixed("tasks")),
            Err(AuthzError::InvalidIdentifier),
            "id column {bad:?}"
        );
        assert_eq!(
            visibility_predicate_multi(&p, "d", "entity_id", ModuleTerm::Column(bad)),
            Err(AuthzError::InvalidIdentifier),
            "module column {bad:?}"
        );
    }
    // Even the system principal gets the identifier check first.
    assert_eq!(
        visibility_predicate_multi(&Principal::system(), "d", "x y", ModuleTerm::Fixed("tasks")),
        Err(AuthzError::InvalidIdentifier)
    );
    assert!(visibility_predicate_multi(&p, "_d_1", "_e9", ModuleTerm::Column("_m9")).is_ok());
}
