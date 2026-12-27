//! Error codes, admin and step-up checks, batch limits and the exact predicate text.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_authz::{
    Action, AgentScope, AuthzError, DataClass, Decision, LimitedEntity, ModuleTerm, PolicyKey,
    PolicyMode, Principal, PrincipalKind, Reason, Resource, ResourceLimit, Role, SYSTEM_USER_ID,
    ScopeSet, SqlPart, SqlValue, Visibility, Visible, WriteDecision, WritePolicies,
    agent_write_policy, can_see, check_batch, decide, require, require_admin, require_step_up,
    visibility_predicate,
};
use wrapt_core::error::{ErrorCode, HasErrorCode};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::time::Timestamp;

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse().unwrap()).collect()
}

fn agent_scope() -> AgentScope {
    AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        ts("2026-10-24T10:00:00Z"),
    )
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

#[test]
fn action_names_round_trip() {
    for a in Action::ALL {
        assert_eq!(a.as_str().parse::<Action>().unwrap(), *a);
    }
    assert_eq!(Action::ALL.len(), 6);
    assert!("destroy".parse::<Action>().is_err());
    assert_eq!(Visibility::parse("org"), Some(Visibility::Org));
    assert_eq!(
        Visibility::parse("restricted"),
        Some(Visibility::Restricted)
    );
    assert_eq!(Visibility::parse("x"), None);
    assert_eq!(Visibility::Restricted.as_str(), "restricted");
}

#[test]
fn require_maps_decisions_to_codes() {
    let u = UserId::new();
    let r = Resource {
        id: Uuid::from_u128(1),
        module: "tasks",
        visibility: Visibility::Restricted,
        acl_principals: &[],
        data_class: None,
    };
    let member = Principal::new(u, Role::Member, PrincipalKind::Session);
    let e = require(&member, Action::Read, &r).unwrap_err();
    assert_eq!(e, AuthzError::NotFound);
    assert_eq!(e.error_code(), ErrorCode::NotFound);
    let org = Resource {
        visibility: Visibility::Org,
        ..r
    };
    let e = require(&member, Action::Admin, &org).unwrap_err();
    assert_eq!(e, AuthzError::Forbidden(Reason::Role));
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    assert!(require(&member, Action::Write, &org).is_ok());
    assert_eq!(
        AuthzError::StepUpRequired.error_code(),
        ErrorCode::StepUpRequired
    );
    assert_eq!(
        AuthzError::InvalidIdentifier.error_code(),
        ErrorCode::Internal
    );
    for e in [
        AuthzError::NotFound,
        AuthzError::Forbidden(Reason::Scope),
        AuthzError::StepUpRequired,
        AuthzError::InvalidIdentifier,
    ] {
        assert!(!e.to_string().chars().any(|c| c.is_ascii_digit()));
    }
}

#[test]
fn require_admin_rules() {
    let u = UserId::new();
    assert!(require_admin(&Principal::system()).is_ok());
    assert!(require_admin(&Principal::new(u, Role::Admin, PrincipalKind::Session)).is_ok());
    assert_eq!(
        require_admin(&Principal::new(u, Role::Member, PrincipalKind::Session)),
        Err(AuthzError::Forbidden(Reason::Role))
    );
    let agent = Principal::new(u, Role::Admin, PrincipalKind::Agent);
    assert_eq!(
        require_admin(&agent),
        Err(AuthzError::Forbidden(Reason::AgentCeiling))
    );
    let pat_agent = Principal::new(u, Role::Admin, PrincipalKind::Pat).with_agent(agent_scope());
    assert_eq!(
        require_admin(&pat_agent),
        Err(AuthzError::Forbidden(Reason::AgentCeiling))
    );
    let scoped =
        Principal::new(u, Role::Admin, PrincipalKind::Pat).with_scopes(scopes(&["tasks:admin"]));
    assert_eq!(
        require_admin(&scoped),
        Err(AuthzError::Forbidden(Reason::Scope))
    );
    let ok =
        Principal::new(u, Role::Admin, PrincipalKind::Pat).with_scopes(scopes(&["harness:admin"]));
    assert!(require_admin(&ok).is_ok());
    let low =
        Principal::new(u, Role::Admin, PrincipalKind::Pat).with_scopes(scopes(&["harness:write"]));
    assert!(require_admin(&low).is_err());
    // A System-kind principal of another user is not the system.
    let fake = Principal::new(u, Role::Member, PrincipalKind::System);
    assert!(require_admin(&fake).is_err());
}

#[test]
fn step_up_window() {
    let u = UserId::new();
    let now = ts("2026-10-22T12:15:00Z");
    let session = |t: Option<&str>| {
        let p = Principal::new(u, Role::Member, PrincipalKind::Session);
        match t {
            Some(t) => p.with_auth_time(ts(t)),
            None => p,
        }
    };
    assert!(require_step_up(&session(Some("2026-10-22T12:00:01Z")), now).is_ok()); // 14:59
    assert!(require_step_up(&session(Some("2026-10-22T12:15:00Z")), now).is_ok()); // now
    assert_eq!(
        require_step_up(&session(Some("2026-10-22T12:00:00Z")), now),
        Err(AuthzError::StepUpRequired)
    ); // exactly 15:00
    assert!(require_step_up(&session(Some("2026-10-22T11:00:00Z")), now).is_err());
    assert!(require_step_up(&session(Some("2026-10-22T12:15:01Z")), now).is_err()); // future
    assert!(require_step_up(&session(None), now).is_err());
    let pat = Principal::new(u, Role::Admin, PrincipalKind::Pat).with_auth_time(now);
    assert_eq!(require_step_up(&pat, now), Err(AuthzError::StepUpRequired));
    assert!(require_step_up(&Principal::system(), now).is_err());
}

#[test]
fn batch_limit_is_for_agents() {
    let u = UserId::new();
    let agent = Principal::new(u, Role::Member, PrincipalKind::Agent);
    assert!(check_batch(&agent, 20).is_ok());
    assert_eq!(
        check_batch(&agent, 21),
        Err(AuthzError::Forbidden(Reason::AgentCeiling))
    );
    let with_agent = Principal::new(u, Role::Member, PrincipalKind::Pat).with_agent(agent_scope());
    assert!(check_batch(&with_agent, 21).is_err());
    let member = Principal::new(u, Role::Member, PrincipalKind::Session);
    assert!(check_batch(&member, 10_000).is_ok());
}

fn user() -> Principal {
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Session)
}

fn text(p: &Principal, level: Visible, m: ModuleTerm<'_>) -> String {
    visibility_predicate(p, "e", level, m)
        .unwrap()
        .sql_with_placeholders()
}

#[test]
fn predicate_text_is_stable() {
    let p = user();
    assert_eq!(
        text(&p, Visible::Existence, ModuleTerm::Fixed("tasks")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]))"
    );
    assert_eq!(
        text(&p, Visible::Content, ModuleTerm::Column("module")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]) \
         and (e.data_class is null or e.data_class = any($3::text[])))"
    );
    let scoped = user().with_scopes(scopes(&["tasks:write", "notes:read", "dc:revenue"]));
    assert_eq!(
        text(&scoped, Visible::Content, ModuleTerm::Column("module")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]) \
         and e.module = any($3::text[]) \
         and (e.data_class is null or e.data_class = any($4::text[])))"
    );
    assert_eq!(
        text(&scoped, Visible::Existence, ModuleTerm::Column("module")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]) \
         and e.module = any($3::text[]))"
    );
    assert_eq!(
        text(&scoped, Visible::Existence, ModuleTerm::Fixed("tasks")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]))"
    );
}

#[test]
fn predicate_binds() {
    let u = UserId::new();
    let g = Uuid::from_u128(9);
    let p = Principal::new(u, Role::Guest, PrincipalKind::Agent)
        .with_groups([g])
        .with_data_classes(wrapt_authz::DataClassSet::ALL)
        .with_scopes(scopes(&[
            "tasks:read",
            "crm:admin",
            "dc:revenue",
            "dc:secrets",
        ]));
    let f = visibility_predicate(&p, "e", Visible::Content, ModuleTerm::Column("module")).unwrap();
    let binds: Vec<_> = f
        .parts()
        .iter()
        .filter_map(|p| match p {
            SqlPart::Bind(v) => Some(v.clone()),
            SqlPart::Sql(_) => None,
        })
        .collect();
    assert_eq!(
        binds,
        vec![
            SqlValue::Bool(true),
            SqlValue::UuidArray(vec![u.as_uuid(), g]),
            SqlValue::TextArray(vec!["tasks".into(), "crm".into(), "directory".into()]),
            // secrets is dropped for an agent
            SqlValue::TextArray(vec!["revenue".into()]),
        ]
    );
    assert!(!DataClass::ALL.is_empty());
}

#[test]
fn predicate_for_system_and_unreadable_modules() {
    assert_eq!(
        text(
            &Principal::system(),
            Visible::Content,
            ModuleTerm::Fixed("tasks")
        ),
        "(true)"
    );
    let scoped = user().with_scopes(scopes(&["notes:read"]));
    assert_eq!(
        text(&scoped, Visible::Content, ModuleTerm::Fixed("tasks")),
        "(false)"
    );
    // A module outside MODULES is never readable for a scoped principal.
    assert_eq!(
        text(&scoped, Visible::Existence, ModuleTerm::Fixed("widgets")),
        "(false)"
    );
    let fake = Principal::new(UserId::new(), Role::Member, PrincipalKind::System);
    assert_ne!(
        text(&fake, Visible::Existence, ModuleTerm::Fixed("tasks")),
        "(true)"
    );
    assert_eq!(SYSTEM_USER_ID, Principal::system().user_id);
}

#[test]
fn bad_identifiers_are_rejected() {
    let p = user();
    for bad in ["", "E", "1a", "a.b", "a b", "a;b", "a-b", "é", "a\"b"] {
        assert_eq!(
            visibility_predicate(&p, bad, Visible::Content, ModuleTerm::Fixed("tasks")),
            Err(AuthzError::InvalidIdentifier),
            "alias {bad:?}"
        );
        assert_eq!(
            visibility_predicate(&p, "e", Visible::Content, ModuleTerm::Column(bad)),
            Err(AuthzError::InvalidIdentifier),
            "column {bad:?}"
        );
    }
    assert!(visibility_predicate(&p, "_e_1", Visible::Content, ModuleTerm::Column("_m9")).is_ok());
}

/// `Principal::is_system` (core) and `wrapt_authz::is_system` agree: only the System kind for
/// the system user is the platform.
#[test]
fn core_and_authz_agree_on_the_system_principal() {
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{Principal, PrincipalKind, Role, SYSTEM_USER_ID};

    let cases = [
        (Principal::system(), true),
        (
            Principal::new(UserId::new(), Role::Admin, PrincipalKind::System),
            false,
        ),
        (
            Principal::new(SYSTEM_USER_ID, Role::Admin, PrincipalKind::Session),
            false,
        ),
        (
            Principal::new(UserId::new(), Role::Member, PrincipalKind::Session),
            false,
        ),
    ];
    for (p, expected) in cases {
        assert_eq!(wrapt_authz::is_system(&p), expected, "{p:?}");
        assert_eq!(p.is_system(), expected, "{p:?}");
    }
}

fn entity(module: &str, n: u128, reference: &str) -> LimitedEntity {
    LimitedEntity {
        module: module.to_owned(),
        id: Uuid::from_u128(n),
        reference: reference.parse().unwrap(),
    }
}

fn limited_agent(entities: impl IntoIterator<Item = LimitedEntity>) -> Principal {
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(&["tasks:write", "notes:write", "threads:write"]))
        .with_agent(agent_scope().with_resource_limit(ResourceLimit::new(entities)))
}

fn org<'a>(module: &'a str, id: u128) -> Resource<'a> {
    Resource {
        id: Uuid::from_u128(id),
        module,
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    }
}

#[test]
fn a_limited_agent_reaches_only_listed_entities_of_a_limited_module() {
    let p = limited_agent([entity("tasks", 1, "T-1")]);
    for level in [Visible::Existence, Visible::Content] {
        assert!(can_see(&p, &org("tasks", 1), level));
        assert!(!can_see(&p, &org("tasks", 2), level));
        // A module the limit does not name is governed by scopes alone.
        assert!(can_see(&p, &org("notes", 2), level));
        // Scopes still apply on top.
        assert!(!can_see(&p, &org("crm", 1), level));
    }
    assert_eq!(decide(&p, Action::Write, &org("tasks", 1)), Decision::Allow);
    // An unlisted entity is not found for every action, a create in a limited module included.
    for a in [Action::Read, Action::Comment, Action::Write] {
        assert_eq!(decide(&p, a, &org("tasks", 2)), Decision::NotFound);
    }
    assert_eq!(decide(&p, Action::Write, &org("notes", 2)), Decision::Allow);
}

#[test]
fn the_limit_never_applies_to_other_principals_or_an_absent_limit() {
    let none = Principal::new(UserId::new(), Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(&["tasks:write"]))
        .with_agent(agent_scope());
    assert!(can_see(&none, &org("tasks", 2), Visible::Content));
    let empty = limited_agent([]);
    assert!(can_see(&empty, &org("tasks", 2), Visible::Content));
    let pat = Principal::new(UserId::new(), Role::Member, PrincipalKind::Pat)
        .with_scopes(scopes(&["tasks:write"]));
    assert!(can_see(&pat, &org("tasks", 2), Visible::Content));
}

#[test]
fn the_limit_does_not_widen_what_acls_and_classes_hide() {
    let p = limited_agent([entity("tasks", 1, "T-1")]);
    let mut r = org("tasks", 1);
    r.visibility = Visibility::Restricted;
    assert!(!can_see(&p, &r, Visible::Existence));
}

fn binds(p: &Principal, m: ModuleTerm<'_>) -> Vec<SqlValue> {
    visibility_predicate(p, "e", Visible::Existence, m)
        .unwrap()
        .parts()
        .iter()
        .filter_map(|part| match part {
            SqlPart::Bind(v) => Some(v.clone()),
            SqlPart::Sql(_) => None,
        })
        .collect()
}

#[test]
fn predicate_text_for_a_limited_agent() {
    let p = limited_agent([
        entity("tasks", 2, "T-2"),
        entity("tasks", 1, "T-1"),
        entity("threads", 5, "TH-5"),
    ]);
    // Fixed(m) with m limited: the ids of m, inside the parentheses.
    assert_eq!(
        text(&p, Visible::Existence, ModuleTerm::Fixed("tasks")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]) \
         and e.id = any($3::uuid[]))"
    );
    let b = binds(&p, ModuleTerm::Fixed("tasks"));
    assert_eq!(
        b[2],
        SqlValue::UuidArray(vec![Uuid::from_u128(1), Uuid::from_u128(2)])
    );
    // Fixed(m) with m not limited: unchanged.
    assert_eq!(
        text(&p, Visible::Existence, ModuleTerm::Fixed("notes")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]))"
    );
    // Column(c): the limited modules and every listed id.
    assert_eq!(
        text(&p, Visible::Content, ModuleTerm::Column("module")),
        "(((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]) \
         and e.module = any($3::text[]) \
         and (e.module <> all($4::text[]) or e.id = any($5::uuid[])) \
         and (e.data_class is null or e.data_class = any($6::text[])))"
    );
    let b = binds(&p, ModuleTerm::Column("module"));
    assert_eq!(
        b[3],
        SqlValue::TextArray(vec!["tasks".into(), "threads".into()])
    );
    assert_eq!(
        b[4],
        SqlValue::UuidArray(vec![
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            Uuid::from_u128(5)
        ])
    );
}

#[test]
fn predicate_short_circuits_are_unchanged_by_a_limit() {
    let p = limited_agent([entity("tasks", 1, "T-1")]);
    assert_eq!(
        text(&p, Visible::Content, ModuleTerm::Fixed("crm")),
        "(false)"
    );
    let sys = Principal::system();
    assert_eq!(
        text(&sys, Visible::Content, ModuleTerm::Column("module")),
        "(true)"
    );
}

fn agent_with(policies: WritePolicies) -> Principal {
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(&["tasks:write"]))
        .with_agent(agent_scope().with_policies(policies))
}

#[test]
fn agent_write_policy_cases() {
    let tasks: wrapt_authz::Scope = "tasks:write".parse().unwrap();
    let crm: wrapt_authz::Scope = "crm:write".parse().unwrap();
    // Not an agent: applied.
    let session = user();
    assert_eq!(agent_write_policy(&session, tasks), WriteDecision::Apply);
    let pat = Principal::new(UserId::new(), Role::Member, PrincipalKind::Pat);
    assert_eq!(agent_write_policy(&pat, tasks), WriteDecision::Apply);
    // An agent without a policy: review.
    assert_eq!(
        agent_write_policy(&agent_with(WritePolicies::new()), tasks),
        WriteDecision::Gate(PolicyMode::Review)
    );
    let policies = WritePolicies::new()
        .with(PolicyKey::Scope(tasks), PolicyMode::Direct)
        .with(PolicyKey::Scope(crm), PolicyMode::RecordOnly)
        .with(PolicyKey::Any, PolicyMode::Deny);
    let p = agent_with(policies);
    assert_eq!(agent_write_policy(&p, tasks), WriteDecision::Apply);
    assert_eq!(
        agent_write_policy(&p, crm),
        WriteDecision::Gate(PolicyMode::RecordOnly)
    );
    let other: wrapt_authz::Scope = "notes:write".parse().unwrap();
    assert_eq!(agent_write_policy(&p, other), WriteDecision::Deny);
    let above = PolicyMode::DirectAbove {
        min_confidence: wrapt_authz::Confidence::from_thousandths(800).unwrap(),
    };
    let p = agent_with(WritePolicies::new().with(PolicyKey::Scope(crm), above));
    assert_eq!(agent_write_policy(&p, crm), WriteDecision::Gate(above));
    let p = agent_with(WritePolicies::new().with(PolicyKey::Scope(crm), PolicyMode::Review));
    assert_eq!(
        agent_write_policy(&p, crm),
        WriteDecision::Gate(PolicyMode::Review)
    );
    // An agent-kind principal without its scope has no policies: review.
    let bare = Principal::new(UserId::new(), Role::Member, PrincipalKind::Agent);
    assert_eq!(
        agent_write_policy(&bare, tasks),
        WriteDecision::Gate(PolicyMode::Review)
    );
}
