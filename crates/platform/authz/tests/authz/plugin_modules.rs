//! A registered plugin module is readable by a scoped principal in the Rust decision and in the
//! SQL visibility predicate (ADR-0115): the predicate no longer enumerates only `MODULES`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_authz::{
    DataClass, ModuleTerm, Principal, PrincipalKind, Resource, Role, ScopeSet, SqlPart, SqlValue,
    Visibility, Visible, can_see, module_readable, module_writable, visibility_predicate,
};
use wrapt_core::id::UserId;
use wrapt_core::principal::{register_plugin_data_class, register_plugin_module};

fn agent(scopes: &[&str]) -> Principal {
    let set: ScopeSet = scopes.iter().map(|s| s.parse().unwrap()).collect();
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Agent).with_scopes(set)
}

fn module_binds(p: &Principal) -> Vec<String> {
    let f = visibility_predicate(p, "e", Visible::Existence, ModuleTerm::Column("module")).unwrap();
    f.parts()
        .iter()
        .filter_map(|part| match part {
            SqlPart::Bind(SqlValue::TextArray(v)) => Some(v.clone()),
            _ => None,
        })
        .next()
        .unwrap_or_default()
}

#[test]
fn registered_plugin_module_is_readable_in_rust_and_sql() {
    // Before registration the scope does not even parse, so the principal holds neither.
    assert!(
        "authz-demo:read"
            .parse::<wrapt_core::principal::Scope>()
            .is_err()
    );

    register_plugin_module("authz-demo").unwrap();
    let p2 = agent(&["authz-demo:read", "tasks:read"]);
    assert!(module_readable(&p2, "authz-demo"));
    assert!(!module_readable(&p2, "notes"));
    let r = Resource {
        id: Uuid::from_u128(1),
        module: "authz-demo",
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    };
    assert!(can_see(&p2, &r, Visible::Content));
    let binds = module_binds(&p2);
    assert!(binds.contains(&"authz-demo".to_owned()), "{binds:?}");
    assert!(binds.contains(&"tasks".to_owned()));
    assert!(!binds.contains(&"notes".to_owned()));
}

#[test]
fn registered_plugin_class_gates_content() {
    let class = register_plugin_data_class("authz-demo:secrets").unwrap();
    assert_ne!(class, DataClass::Secrets);
    let held = agent(&["tasks:read", "dc:authz-demo:secrets"])
        .with_data_classes([class].into_iter().collect());
    let f = visibility_predicate(&held, "e", Visible::Content, ModuleTerm::Fixed("tasks")).unwrap();
    let classes: Vec<_> = f
        .parts()
        .iter()
        .filter_map(|part| match part {
            SqlPart::Bind(SqlValue::TextArray(v)) => Some(v.clone()),
            _ => None,
        })
        .collect();
    assert!(
        classes
            .iter()
            .any(|v| v == &vec!["authz-demo:secrets".to_owned()]),
        "{classes:?}"
    );
}

#[test]
fn module_writable_needs_a_write_scope_or_no_scopes() {
    let read = agent(&["tasks:read"]);
    let write = agent(&["tasks:write"]);
    assert!(!module_writable(&read, "tasks"));
    assert!(module_writable(&write, "tasks"));
    assert!(!module_writable(&write, "notes"));
    let unscoped = Principal::new(UserId::new(), Role::Member, PrincipalKind::Pat);
    assert!(module_writable(&unscoped, "tasks"));
}
