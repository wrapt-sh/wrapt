//! Every combination of principal and resource is decided and compared with an oracle written
//! here from the rules of ADR-0009 / plan D3, without calling the library's helpers.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_arguments,
    clippy::needless_range_loop
)]

use uuid::Uuid;
use wrapt_authz::{
    Action, DataClass, DataClassSet, Decision, LimitedEntity, Principal, PrincipalKind, Reason,
    Resource, ResourceLimit, Role, SYSTEM_USER_ID, ScopeSet, Visibility, Visible, can_see, decide,
};
use wrapt_core::id::UserId;

const CLASSES: [DataClass; 5] = [
    DataClass::Revenue,
    DataClass::CrmPii,
    DataClass::RecordingsPrivate,
    DataClass::AnalyticsPii,
    DataClass::Secrets,
];
const CLASS_NAMES: [&str; 5] = [
    "revenue",
    "crm.pii",
    "recordings.private",
    "analytics.pii",
    "secrets",
];
const SCOPES: [&[&str]; 7] = [
    &[],
    &["tasks:read"],
    &["tasks:write"],
    &["tasks:admin"],
    &["notes:read"],
    &["tasks:write", "dc:revenue"],
    &["tasks:read", "comments:write"],
];

fn level(l: &str) -> u8 {
    match l {
        "read" => 1,
        "write" => 2,
        "admin" => 3,
        _ => 0,
    }
}

/// The highest level the scope strings grant on `module`.
fn granted(scopes: &[&str], module: &str) -> u8 {
    scopes
        .iter()
        .filter_map(|s| s.split_once(':'))
        .filter(|(m, _)| *m == module)
        .map(|(_, l)| level(l))
        .max()
        .unwrap_or(0)
}

const RESOURCE_ID: u128 = 0x4242;

/// The resource limit of an agent (ADR-0009 `resource_limit`, plan D3).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Limit {
    /// No limit at all.
    None,
    /// The resource's entity is listed in its (limited) module.
    Listed,
    /// Another entity of the resource's module is listed: the resource is out.
    Unlisted,
    /// Only another module is limited: the resource's module is governed by scopes alone.
    OtherModule,
}

impl Limit {
    fn resource_limit(self) -> Option<ResourceLimit> {
        let entity = |module: &str, id: u128, r: &str| LimitedEntity {
            module: module.to_owned(),
            id: Uuid::from_u128(id),
            reference: r.parse().unwrap(),
        };
        match self {
            Self::None => None,
            Self::Listed => Some(ResourceLimit::new([
                entity("tasks", RESOURCE_ID, "T-1"),
                entity("tasks", 0x1, "T-2"),
            ])),
            Self::Unlisted => Some(ResourceLimit::new([entity("tasks", 0x1, "T-2")])),
            Self::OtherModule => Some(ResourceLimit::new([entity("notes", 0x1, "N-1")])),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Acl {
    User,
    Group,
    None,
}

fn oracle(
    is_system: bool,
    limited_out: bool,
    role: Role,
    agent: bool,
    scoped: Option<&[&str]>,
    held: u8,
    acl: Acl,
    vis: Visibility,
    class: Option<usize>,
    action: Action,
) -> (bool, Decision) {
    if is_system {
        return (true, Decision::Allow);
    }
    let module_ok = scoped.is_none_or(|s| granted(s, "tasks") >= 1);
    let listed = acl != Acl::None;
    let exists =
        module_ok && !limited_out && ((vis == Visibility::Org && role != Role::Guest) || listed);
    let mut eff = held;
    if let Some(s) = scoped {
        let mut dc = 0u8;
        for (i, n) in CLASS_NAMES.iter().enumerate() {
            if s.contains(&format!("dc:{n}").as_str()) {
                dc |= 1 << i;
            }
        }
        eff &= dc;
    }
    if agent {
        eff &= !(1 << 4);
    }
    let content = exists && class.is_none_or(|c| eff & (1 << c) != 0);
    if !content {
        return (exists, Decision::NotFound);
    }
    if let Some(s) = scoped {
        let ok = match action {
            Action::Read => true,
            Action::Comment => granted(s, "comments") >= 2,
            Action::Write | Action::Delete | Action::Share => granted(s, "tasks") >= 2,
            Action::Admin => granted(s, "tasks") >= 3,
        };
        if !ok {
            return (exists, Decision::Forbidden(Reason::Scope));
        }
    }
    let high = matches!(action, Action::Delete | Action::Share | Action::Admin);
    if agent && high {
        return (exists, Decision::Forbidden(Reason::AgentCeiling));
    }
    if (role == Role::Guest && high) || (role == Role::Member && action == Action::Admin) {
        return (exists, Decision::Forbidden(Reason::Role));
    }
    (exists, Decision::Allow)
}

fn scope_set(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse().unwrap()).collect()
}

fn class_set(mask: u8) -> DataClassSet {
    CLASSES
        .iter()
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, c)| *c)
        .collect()
}

#[test]
fn decide_and_can_see_match_the_oracle_for_every_combination() {
    let user = UserId::new();
    let group = Uuid::from_u128(0x77);
    let other = Uuid::from_u128(0x99);
    let mut count = 0u64;

    // (kind, agent flag, is system by oracle)
    let shapes = [
        (PrincipalKind::Session, false, false),
        (PrincipalKind::Pat, false, false),
        (PrincipalKind::Pat, true, false),
        (PrincipalKind::Agent, true, false),
        (PrincipalKind::Agent, false, false),
        (PrincipalKind::System, false, false), // a System kind for another user is not the system
        (PrincipalKind::System, false, true),
    ];
    for role in [Role::Admin, Role::Member, Role::Guest] {
        for (kind, agent, sys) in shapes {
            if sys && role != Role::Admin {
                continue;
            }
            let uid = if sys { SYSTEM_USER_ID } else { user };
            for scope_idx in 0..SCOPES.len() {
                // `[]` is the "no scopes at all" case
                let scoped = (scope_idx != 0).then(|| SCOPES[scope_idx]);
                for held in 0u8..32 {
                    let mut p = Principal::new(uid, role, kind)
                        .with_groups([group])
                        .with_data_classes(class_set(held));
                    if let Some(s) = scoped {
                        p = p.with_scopes(scope_set(s));
                    }
                    let limits: &[Limit] = if agent {
                        &[
                            Limit::None,
                            Limit::Listed,
                            Limit::Unlisted,
                            Limit::OtherModule,
                        ]
                    } else {
                        &[Limit::None]
                    };
                    for &limit in limits {
                        let mut p = p.clone();
                        if agent {
                            let mut scope = wrapt_authz::AgentScope::new(
                                wrapt_core::id::GrantId::new(),
                                "TH-1".parse().unwrap(),
                                "2026-10-24T10:00:00Z".parse().unwrap(),
                            );
                            scope.resource_limit = limit.resource_limit();
                            p = p.with_agent(scope);
                        }
                        let limited_out = limit == Limit::Unlisted;
                        let is_agent = agent || kind == PrincipalKind::Agent;
                        for acl_kind in [Acl::User, Acl::Group, Acl::None] {
                            let acl: Vec<Uuid> = match acl_kind {
                                Acl::User => vec![other, uid.as_uuid()],
                                Acl::Group => vec![group],
                                Acl::None => vec![other],
                            };
                            for vis in [Visibility::Org, Visibility::Restricted] {
                                for class in std::iter::once(None).chain((0..5).map(Some)) {
                                    let r = Resource {
                                        id: Uuid::from_u128(RESOURCE_ID),
                                        module: "tasks",
                                        visibility: vis,
                                        acl_principals: &acl,
                                        data_class: class.map(|c| CLASSES[c]),
                                    };
                                    let mut seen_exist = None;
                                    for action in Action::ALL {
                                        let (exists, want) = oracle(
                                            sys,
                                            limited_out,
                                            role,
                                            is_agent,
                                            scoped,
                                            held,
                                            acl_kind,
                                            vis,
                                            class,
                                            *action,
                                        );
                                        let got = decide(&p, *action, &r);
                                        assert_eq!(
                                            got,
                                            want,
                                            "{role:?} {kind:?} agent={agent} {limit:?} scopes={scoped:?} held={held:05b} acl={} {vis:?} {class:?} {action:?}",
                                            acl_kind == Acl::User
                                        );
                                        seen_exist = Some(exists);
                                        count += 1;
                                    }
                                    assert_eq!(
                                        can_see(&p, &r, Visible::Existence),
                                        seen_exist.unwrap(),
                                        "existence {role:?} {kind:?} scopes={scoped:?}"
                                    );
                                    assert_eq!(
                                        can_see(&p, &r, Visible::Content),
                                        decide(&p, Action::Read, &r) == Decision::Allow
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(count > 500_000, "{count}");
}

#[test]
fn a_scope_never_reaches_a_module_outside_the_module_list() {
    let u = UserId::new();
    let p =
        Principal::new(u, Role::Admin, PrincipalKind::Pat).with_scopes(scope_set(&["tasks:admin"]));
    let r = Resource {
        id: Uuid::from_u128(1),
        module: "widgets",
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    };
    assert_eq!(decide(&p, Action::Read, &r), Decision::NotFound);
    let session = Principal::new(u, Role::Member, PrincipalKind::Session);
    assert_eq!(decide(&session, Action::Read, &r), Decision::Allow);
}
