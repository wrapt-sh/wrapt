//! Golden test for ADR-0112 "off means identical": the fragments of the four predicate functions
//! for a `ProjectSet::Unscoped` principal (isolation off, the default) are byte-identical to the
//! text and binds they produced before projects existed. The golden file was captured from the
//! code as it stood before the project term was added. Regenerate only on purpose with
//! `UPDATE_GOLDEN=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;

use uuid::Uuid;
use wrapt_authz::{
    AgentScope, DataClass, LimitedEntity, ModuleTerm, Principal, PrincipalKind, ResourceLimit,
    Role, ScopeSet, SqlFragment, SqlPart, SqlValue, Visible, snapshot_predicate,
    visibility_predicate, visibility_predicate_classes, visibility_predicate_multi,
};
use wrapt_core::id::{GrantId, UserId};

const GOLDEN: &str = include_str!("../golden/legacy_predicates.txt");

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse().unwrap()).collect()
}

fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(n))
}

fn principals() -> Vec<(&'static str, Principal)> {
    let classes = [DataClass::Revenue, DataClass::CrmPii]
        .into_iter()
        .collect();
    let limited = AgentScope::new(
        GrantId::from_uuid(Uuid::from_u128(0x50)),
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
    vec![
        (
            "member",
            Principal::new(user(0x11), Role::Member, PrincipalKind::Session),
        ),
        (
            "member-with-classes-and-group",
            Principal::new(user(0x12), Role::Member, PrincipalKind::Session)
                .with_data_classes(classes)
                .with_groups([Uuid::from_u128(0x77)]),
        ),
        (
            "guest",
            Principal::new(user(0x13), Role::Guest, PrincipalKind::Session),
        ),
        (
            "admin",
            Principal::new(user(0x14), Role::Admin, PrincipalKind::Session),
        ),
        (
            "token",
            Principal::new(user(0x15), Role::Member, PrincipalKind::Pat)
                .with_data_classes(classes)
                .with_scopes(scopes(&["tasks:read", "notes:write", "dc:revenue"])),
        ),
        (
            "limited-agent",
            Principal::new(user(0x16), Role::Member, PrincipalKind::Agent)
                .with_scopes(scopes(&["tasks:write", "notes:write"]))
                .with_agent(limited),
        ),
        ("system", Principal::system()),
    ]
}

fn render(out: &mut String, label: &str, f: &SqlFragment) {
    writeln!(out, "## {label}").unwrap();
    writeln!(out, "{}", f.sql_with_placeholders()).unwrap();
    for part in f.parts() {
        if let SqlPart::Bind(v) = part {
            match v {
                SqlValue::Bool(b) => writeln!(out, "  bool {b}").unwrap(),
                SqlValue::UuidArray(a) => writeln!(out, "  uuid[] {a:?}").unwrap(),
                SqlValue::TextArray(a) => writeln!(out, "  text[] {a:?}").unwrap(),
            }
        }
    }
}

fn all_fragments() -> String {
    let mut out = String::new();
    let modules = [
        ("fixed-tasks", ModuleTerm::Fixed("tasks")),
        ("fixed-crm", ModuleTerm::Fixed("crm")),
        ("column", ModuleTerm::Column("module")),
    ];
    for (who, p) in principals() {
        for (mname, m) in modules {
            for (lname, level) in [
                ("existence", Visible::Existence),
                ("content", Visible::Content),
            ] {
                let f = visibility_predicate(p_ref(&p), "e", level, m).unwrap();
                render(&mut out, &format!("{who} predicate {mname} {lname}"), &f);
                let f = visibility_predicate_classes(&p, "e", level, m).unwrap();
                render(&mut out, &format!("{who} classes {mname} {lname}"), &f);
            }
            let f = visibility_predicate_multi(&p, "d", "entity_id", m).unwrap();
            render(&mut out, &format!("{who} multi {mname}"), &f);
        }
        let f = snapshot_predicate(&p, "s").unwrap();
        render(&mut out, &format!("{who} snapshot"), &f);
    }
    out
}

const fn p_ref(p: &Principal) -> &Principal {
    p
}

#[test]
fn the_unscoped_fragments_are_byte_identical_to_the_pre_project_golden() {
    let got = all_fragments();
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/golden/legacy_predicates.txt"
            ),
            &got,
        )
        .unwrap();
        return;
    }
    assert_eq!(got, GOLDEN);
}
