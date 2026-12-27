//! A service-tier plugin token (PL8 amendment A1) is under the agent ceiling: its writes are held
//! for review and never applied, it cannot delete, share or administer, it never holds `secrets`
//! and it passes no admin check.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_authz::{
    Action, DataClass, DataClassSet, Decision, PolicyMode, Principal, PrincipalKind, Reason,
    Resource, Role, SYSTEM_USER_ID, ScopeSet, Visibility, WriteDecision, agent_write_policy,
    decide, effective_classes, require_admin,
};

fn plugin(scopes: &[&str], classes: &[DataClass]) -> Principal {
    let scopes: ScopeSet = scopes.iter().map(|s| s.parse().unwrap()).collect();
    Principal::new(SYSTEM_USER_ID, Role::Member, PrincipalKind::ServiceAccount)
        .with_scopes(scopes)
        .with_data_classes(classes.iter().copied().collect::<DataClassSet>())
        .with_plugin("acme-scoring")
}

fn task() -> Resource<'static> {
    Resource {
        id: Uuid::nil(),
        module: "tasks",
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    }
}

#[test]
fn writes_are_gated_for_review_never_applied() {
    let p = plugin(&["tasks:write"], &[]);
    assert_eq!(
        agent_write_policy(&p, "tasks:write".parse().unwrap()),
        WriteDecision::Gate(PolicyMode::Review)
    );
    // The same account without the marker (the egress tier's) is not an agent.
    let bare = Principal::new(SYSTEM_USER_ID, Role::Member, PrincipalKind::ServiceAccount);
    assert_eq!(
        agent_write_policy(&bare, "tasks:write".parse().unwrap()),
        WriteDecision::Apply
    );
}

#[test]
fn delete_share_and_admin_hit_the_agent_ceiling() {
    let p = plugin(&["tasks:write"], &[]);
    assert_eq!(decide(&p, Action::Read, &task()), Decision::Allow);
    assert_eq!(decide(&p, Action::Write, &task()), Decision::Allow);
    // Admin is refused for want of an admin scope first (a plugin may not hold one).
    assert_eq!(
        decide(&p, Action::Admin, &task()),
        Decision::Forbidden(Reason::Scope)
    );
    for action in [Action::Delete, Action::Share] {
        assert_eq!(
            decide(&p, action, &task()),
            Decision::Forbidden(Reason::AgentCeiling),
            "{action:?}"
        );
    }
    assert!(require_admin(&p).is_err());
}

#[test]
fn secrets_is_never_effective() {
    let p = plugin(
        &["tasks:read", "dc:secrets", "dc:revenue"],
        &[DataClass::Secrets, DataClass::Revenue],
    );
    let classes = effective_classes(&p);
    assert!(classes.contains(DataClass::Revenue));
    assert!(!classes.contains(DataClass::Secrets));
}

#[test]
fn a_scope_the_plugin_lacks_is_not_readable() {
    let p = plugin(&["tasks:read"], &[]);
    let notes = Resource {
        module: "notes",
        ..task()
    };
    assert_eq!(decide(&p, Action::Read, &notes), Decision::NotFound);
}
