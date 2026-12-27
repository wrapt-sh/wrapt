//! `visibility_predicate_classes`, `snapshot_predicate` and `holds_classes`: the predicates for
//! rows that carry both `data_class` and `data_classes` (plan multi-class-entities D4, D6). The
//! SQL equivalence with `can_see` is tested in `wrapt-db` (`tests/fragment.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_authz::{
    AgentScope, AuthzError, DataClass, DataClassSet, LimitedEntity, ModuleTerm, Principal,
    PrincipalKind, ResourceLimit, Role, ScopeSet, SqlPart, SqlValue, Visible, holds_classes,
    snapshot_predicate, visibility_predicate, visibility_predicate_classes,
};
use wrapt_core::id::{GrantId, UserId};

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse().unwrap()).collect()
}

fn member() -> Principal {
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Session)
}

fn text(p: &Principal, level: Visible, m: ModuleTerm<'_>) -> String {
    visibility_predicate_classes(p, "e", level, m)
        .unwrap()
        .sql_with_placeholders()
}

fn single_text(p: &Principal, level: Visible, m: ModuleTerm<'_>) -> String {
    visibility_predicate(p, "e", level, m)
        .unwrap()
        .sql_with_placeholders()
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
    .with_resource_limit(ResourceLimit::new([LimitedEntity {
        module: "tasks".to_owned(),
        id: Uuid::from_u128(1),
        reference: "T-1".parse().unwrap(),
    }]));
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(&["tasks:write", "notes:write"]))
        .with_agent(scope)
}

#[test]
fn existence_is_the_single_class_existence_text() {
    for p in [
        member(),
        member().with_scopes(scopes(&["tasks:write", "notes:read", "dc:revenue"])),
        limited_agent(),
    ] {
        for m in [
            ModuleTerm::Column("module"),
            ModuleTerm::Fixed("tasks"),
            ModuleTerm::Fixed("notes"),
        ] {
            assert_eq!(
                text(&p, Visible::Existence, m),
                single_text(&p, Visible::Existence, m)
            );
            assert_eq!(
                binds(&visibility_predicate_classes(&p, "e", Visible::Existence, m).unwrap()),
                binds(&visibility_predicate(&p, "e", Visible::Existence, m).unwrap())
            );
        }
    }
}

#[test]
fn content_is_the_single_class_text_with_the_set_term_appended() {
    let p = member();
    assert_eq!(
        text(&p, Visible::Content, ModuleTerm::Column("module")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]) \
         and (e.data_class is null or e.data_class = any($3::text[])) \
         and e.data_classes <@ $4::text[])"
    );
    let scoped = member()
        .with_data_classes(
            [DataClass::Revenue, DataClass::CrmPii]
                .into_iter()
                .collect(),
        )
        .with_scopes(scopes(&["tasks:write", "notes:read", "dc:revenue"]));
    assert_eq!(
        text(&scoped, Visible::Content, ModuleTerm::Column("module")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]) \
         and e.module = any($3::text[]) \
         and (e.data_class is null or e.data_class = any($4::text[])) \
         and e.data_classes <@ $5::text[])"
    );
    // Both class terms bind the same effective classes.
    let b = binds(
        &visibility_predicate_classes(&scoped, "e", Visible::Content, ModuleTerm::Column("module"))
            .unwrap(),
    );
    assert_eq!(b[3], b[4]);
    assert_eq!(b[3], SqlValue::TextArray(vec!["revenue".into()]));
    // The text is the single-class Content text plus the appended term.
    let single = single_text(&scoped, Visible::Content, ModuleTerm::Column("module"));
    let want = format!(
        "{} and e.data_classes <@ $5::text[])",
        single.strip_suffix(')').unwrap()
    );
    assert_eq!(
        text(&scoped, Visible::Content, ModuleTerm::Column("module")),
        want
    );
}

#[test]
fn a_limited_agent_keeps_the_limit_and_gets_both_class_terms() {
    let p = limited_agent();
    assert_eq!(
        text(&p, Visible::Content, ModuleTerm::Column("module")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]) \
         and e.module = any($3::text[]) \
         and (e.module <> all($4::text[]) or e.id = any($5::uuid[])) \
         and (e.data_class is null or e.data_class = any($6::text[])) \
         and e.data_classes <@ $7::text[])"
    );
}

#[test]
fn system_is_true_and_an_unreadable_fixed_module_is_false() {
    for level in [Visible::Existence, Visible::Content] {
        assert_eq!(
            text(&Principal::system(), level, ModuleTerm::Column("module")),
            "(true)"
        );
        let pat = Principal::new(UserId::new(), Role::Member, PrincipalKind::Pat)
            .with_scopes(scopes(&["notes:read"]));
        assert_eq!(text(&pat, level, ModuleTerm::Fixed("tasks")), "(false)");
    }
}

#[test]
fn bad_identifiers_are_rejected() {
    assert_eq!(
        visibility_predicate_classes(
            &member(),
            "a b",
            Visible::Content,
            ModuleTerm::Column("module")
        ),
        Err(AuthzError::InvalidIdentifier)
    );
    assert_eq!(
        snapshot_predicate(&member(), "a;b"),
        Err(AuthzError::InvalidIdentifier)
    );
}

#[test]
fn the_snapshot_predicate_has_the_principal_and_both_class_terms_only() {
    let p = member();
    assert_eq!(
        snapshot_predicate(&p, "a").unwrap().sql_with_placeholders(),
        "(((a.visibility = 'org' and not $1) or a.acl_principals && $2::uuid[]) \
         and (a.data_class is null or a.data_class = any($3::text[])) \
         and a.data_classes <@ $4::text[])"
    );
    // No module term and no resource limit, even for a scoped, limited agent.
    let agent = limited_agent();
    let f = snapshot_predicate(&agent, "a").unwrap();
    assert_eq!(
        f.sql_with_placeholders(),
        "(((a.visibility = 'org' and not $1) or a.acl_principals && $2::uuid[]) \
         and (a.data_class is null or a.data_class = any($3::text[])) \
         and a.data_classes <@ $4::text[])"
    );
    assert_eq!(
        snapshot_predicate(&Principal::system(), "a")
            .unwrap()
            .sql_with_placeholders(),
        "(true)"
    );
}

fn set(list: &[DataClass]) -> DataClassSet {
    list.iter().copied().collect()
}

#[test]
fn holds_classes_table() {
    #[allow(non_upper_case_globals)]
    const CrmPii: DataClass = DataClass::CrmPii;
    #[allow(non_upper_case_globals)]
    const Revenue: DataClass = DataClass::Revenue;
    #[allow(non_upper_case_globals)]
    const Secrets: DataClass = DataClass::Secrets;
    // System holds everything.
    assert!(holds_classes(&Principal::system(), DataClassSet::ALL));
    // Held.
    let ann = member().with_data_classes(set(&[Revenue, CrmPii]));
    assert!(holds_classes(&ann, set(&[Revenue])));
    assert!(holds_classes(&ann, set(&[Revenue, CrmPii])));
    assert!(!holds_classes(&ann, set(&[Revenue, Secrets])));
    // Empty set passes, even without any class.
    assert!(holds_classes(&member(), DataClassSet::new()));
    assert!(!holds_classes(&member(), set(&[Revenue])));
    // A PAT narrowed by `dc:` scopes.
    let pat = Principal::new(UserId::new(), Role::Member, PrincipalKind::Pat)
        .with_data_classes(set(&[Revenue, CrmPii]))
        .with_scopes(scopes(&["threads:read", "dc:revenue"]));
    assert!(holds_classes(&pat, set(&[Revenue])));
    assert!(!holds_classes(&pat, set(&[Revenue, CrmPii])));
    assert!(!holds_classes(&pat, set(&[CrmPii])));
    // An agent never holds secrets.
    let agent = Principal::new(UserId::new(), Role::Member, PrincipalKind::Agent)
        .with_data_classes(DataClassSet::ALL);
    assert!(holds_classes(&agent, set(&[Revenue, CrmPii])));
    assert!(!holds_classes(&agent, set(&[Secrets])));
}
