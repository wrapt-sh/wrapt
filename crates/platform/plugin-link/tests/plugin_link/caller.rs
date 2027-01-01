//! Every kind of caller travels to the plugin and back, and every decision stays the same.

use std::sync::Arc;

use uuid::Uuid;
use wrapt_authz::{Action, Resource, Visibility, decide};
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::agent::register_plugin_toolset;
use wrapt_core::id::{CorrelationId, GrantId, RequestId, UserId};
use wrapt_core::principal::{
    AgentScope, Confidence, DataClass, DataClassSet, LimitedEntity, ModuleOff, PolicyKey,
    PolicyMode, Principal, PrincipalKind, ProjectSet, ResourceLimit, Role, ScopeSet, WritePolicies,
    register_plugin_data_class, register_plugin_module,
};
use wrapt_core::time::Timestamp;
use wrapt_plugin_link::caller::{Credential, Rights, read};
use wrapt_plugin_link::{Caller, CallerError, Sealer};

const PLUGIN: &str = "counters";

fn now() -> Timestamp {
    "2027-01-04T09:00:00Z".parse().unwrap()
}

fn uuid(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn scopes(texts: &[&str]) -> ScopeSet {
    texts.iter().map(|t| t.parse().unwrap()).collect()
}

fn agent() -> AgentScope {
    AgentScope::new(GrantId::new(), "TH-7".parse().unwrap(), now())
        .with_toolsets(["core.read", "counters-extra.write"])
}

/// One caller of every kind, and one for every field with a value that is not the default.
fn callers() -> Vec<Principal> {
    register_plugin_module("inventory").unwrap();
    register_plugin_toolset("counters-extra.write").unwrap();
    let extra = register_plugin_data_class("inventory:prices").unwrap();
    let person = |kind| Principal::new(UserId::new(), Role::Member, kind);

    let mut all: Vec<Principal> = [
        PrincipalKind::Session,
        PrincipalKind::Pat,
        PrincipalKind::ServiceAccount,
        PrincipalKind::Agent,
        PrincipalKind::Ticket,
    ]
    .into_iter()
    .map(person)
    .collect();
    all.push(Principal::system());
    for role in [Role::Admin, Role::Guest] {
        all.push(Principal::new(UserId::new(), role, PrincipalKind::Session));
    }

    let mut grouped = person(PrincipalKind::Session);
    grouped.principal_ids.extend([uuid(1), uuid(2)]);
    grouped.data_classes = [DataClass::CrmPii, extra].into_iter().collect();
    grouped.auth_time = Some(now());
    grouped.onboarding_pending = true;
    grouped.sources_off = Some(vec!["crm".to_owned()]);
    all.push(grouped);

    let mut everything = person(PrincipalKind::Session);
    everything.data_classes = DataClassSet::ALL;
    everything.projects = ProjectSet::All;
    everything.sources_off = Some(Vec::new());
    all.push(everything);

    let mut projects = person(PrincipalKind::Session);
    projects.projects = ProjectSet::list([uuid(10), uuid(11)]);
    projects.modules_off = vec![ModuleOff {
        module: "tasks".to_owned(),
        project: uuid(10),
    }];
    all.push(projects);
    let mut nowhere = person(PrincipalKind::Session);
    nowhere.projects = ProjectSet::list([]);
    all.push(nowhere);

    let mut token = person(PrincipalKind::Pat);
    token.scopes = Some(scopes(&[
        "tasks:write",
        "inventory:read",
        "dc:inventory:prices",
        "prj:growth",
    ]));
    all.push(token);
    let mut without_rights = person(PrincipalKind::Pat);
    without_rights.scopes = Some(ScopeSet::default());
    all.push(without_rights);
    let mut service = person(PrincipalKind::ServiceAccount);
    service.plugin_id = Some("acme-sync".to_owned());
    service.scopes = Some(scopes(&["tasks:read"]));
    all.push(service);

    for mode in [
        PolicyMode::Direct,
        PolicyMode::DirectAbove {
            min_confidence: Confidence::from_thousandths(815).unwrap(),
        },
        PolicyMode::Review,
        PolicyMode::Deny,
        PolicyMode::RecordOnly,
    ] {
        let mut scope = agent();
        scope.policies = WritePolicies::new()
            .with(PolicyKey::Any, mode)
            .with(PolicyKey::Scope("tasks:write".parse().unwrap()), mode)
            .with(PolicyKey::Scope("inventory:write".parse().unwrap()), mode);
        let mut p = person(PrincipalKind::Agent);
        p.scopes = Some(scopes(&["tasks:write", "inventory:write"]));
        p.agent = Some(scope);
        all.push(p);
    }
    let mut limited = person(PrincipalKind::Agent);
    limited.scopes = Some(scopes(&["tasks:write"]));
    limited.agent = Some({
        let mut scope = agent();
        scope.tools = Some(vec!["tool:tasks.get".to_owned()]);
        scope.sandbox = Some("sandbox-1".to_owned());
        scope.project = Some(uuid(10));
        scope.resource_limit = Some(ResourceLimit::new([LimitedEntity {
            module: "tasks".to_owned(),
            id: uuid(100),
            reference: "T-12".parse().unwrap(),
        }]));
        scope
    });
    all.push(limited);
    let mut limited_to_nothing = person(PrincipalKind::Agent);
    limited_to_nothing.agent = Some({
        let mut scope = agent();
        scope.tools = Some(Vec::new());
        scope.resource_limit = Some(ResourceLimit::new([]));
        scope
    });
    all.push(limited_to_nothing);
    all
}

/// The actors a principal may act as.
fn actors(p: &Principal) -> Vec<Actor> {
    let user_id = p.user_id;
    let mut all = vec![
        Actor::User { user_id },
        Actor::Integration {
            user_id,
            integration: "github".to_owned(),
        },
        Actor::System {
            user_id,
            component: "counters.nightly".to_owned(),
        },
    ];
    for (kind, reference) in [
        (AgentKind::Thread, "TH-7"),
        (AgentKind::LoopRun, "L-3/run-42"),
        (AgentKind::Ask, "ask:0192f000-0000-7000-8000-00000000a001"),
    ] {
        all.push(Actor::Agent {
            user_id,
            agent: AgentInfo {
                kind,
                reference: reference.parse().unwrap(),
                grant_id: GrantId::new(),
                provider: "claude_code".to_owned(),
            },
        });
    }
    all
}

/// Every answer the access rules give for this principal.
fn decisions(p: &Principal) -> Vec<String> {
    let mut all = Vec::new();
    for module in ["tasks", "inventory", "crm"] {
        for id in [uuid(100), uuid(101)] {
            for visibility in [Visibility::Org, Visibility::Restricted] {
                for acl in [&[][..], &[uuid(1)][..], &[p.user_id.as_uuid()][..]] {
                    for data_class in [
                        None,
                        Some(DataClass::CrmPii),
                        Some("inventory:prices".parse().unwrap()),
                    ] {
                        for action in Action::ALL {
                            let resource = Resource {
                                id,
                                module,
                                visibility,
                                acl_principals: acl,
                                data_class,
                            };
                            all.push(format!("{:?}", decide(p, *action, &resource)));
                        }
                    }
                }
            }
        }
    }
    all
}

#[test]
fn every_kind_of_caller_arrives_complete_and_decides_the_same() {
    let sealer = Sealer::new(PLUGIN);
    let mut kinds = std::collections::BTreeSet::new();
    for principal in callers() {
        kinds.insert(format!("{:?}", principal.kind));
        for actor in actors(&principal) {
            let caller = Caller {
                principal: Arc::new(principal.clone()),
                actor,
                request_id: RequestId::new(),
                correlation_id: CorrelationId::new(),
                deadline: Some(now()),
                credential: Some(Credential {
                    id: uuid(7),
                    fingerprint: "f1".to_owned(),
                }),
                asked_at: Some(now()),
            };
            let text = sealer.seal(&caller, now());
            let there = read(&text, PLUGIN, now()).unwrap();
            assert_eq!(there, caller);
            assert_eq!(decisions(&there.principal), decisions(&principal));
            assert_eq!(sealer.open(&text, now()).unwrap(), caller);
        }
        let mut rights = serde_json::to_value(Rights::of(&principal)).unwrap();
        let there = Rights::read(rights.clone()).unwrap();
        assert_eq!(decisions(&there), decisions(&principal));
        rights["later"] = true.into();
        assert!(Rights::read(rights).is_err());
    }
    assert_eq!(kinds.len(), 6, "a kind of caller is missing: {kinds:?}");
}

fn sealed() -> (Sealer, String) {
    let sealer = Sealer::new(PLUGIN);
    let principal = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session);
    let caller = Caller {
        actor: Actor::User {
            user_id: principal.user_id,
        },
        principal: Arc::new(principal),
        request_id: RequestId::new(),
        correlation_id: CorrelationId::new(),
        deadline: None,
        credential: None,
        asked_at: None,
    };
    let text = sealer.seal(&caller, now());
    (sealer, text)
}

/// The document in `text`, changed by `change`, with the old tag.
fn changed(text: &str, change: impl FnOnce(&mut serde_json::Value)) -> String {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let (body, tag) = text.split_once('.').unwrap();
    let mut value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap();
    change(&mut value);
    let body = serde_json::to_vec(&value).unwrap();
    format!("{}.{tag}", URL_SAFE_NO_PAD.encode(body))
}

#[test]
fn a_plugin_cannot_make_a_caller_for_wrapt() {
    let (sealer, text) = sealed();
    let admin = changed(&text, |v| v["principal"]["role"] = "admin".into());
    assert_eq!(sealer.open(&admin, now()), Err(CallerError::Seal));
    // The sealer of another plugin, or of another start, does not accept it either.
    assert_eq!(
        Sealer::new(PLUGIN).open(&text, now()),
        Err(CallerError::Seal)
    );
    assert_eq!(read(&text, "other", now()), Err(CallerError::Plugin));
}

#[test]
fn a_caller_is_valid_for_thirty_seconds() {
    let (sealer, text) = sealed();
    let later = |s| Timestamp::from_jiff(now().as_jiff() + jiff::SignedDuration::from_secs(s));
    assert!(sealer.open(&text, later(30)).is_ok());
    assert_eq!(sealer.open(&text, later(31)), Err(CallerError::Expired));
    assert_eq!(read(&text, PLUGIN, later(31)), Err(CallerError::Expired));
}

/// Wrapt may be newer than the plugin: a right the plugin has never heard of is no right here.
#[test]
fn an_unknown_grant_is_left_out() {
    let (_, text) = sealed();
    let newer = changed(&text, |v| {
        v["principal"]["data_classes"] = serde_json::json!(["revenue", "Not A Name"]);
        v["principal"]["scopes"] = serde_json::json!(["tasks:read", "Not:a:scope", "tasks:fly"]);
    });
    let there = read(&newer, PLUGIN, now()).unwrap().principal;
    let classes: Vec<String> = there.data_classes.iter().map(|c| c.to_string()).collect();
    assert_eq!(classes, ["revenue"]);
    let scopes: Vec<String> = there
        .scopes
        .iter()
        .flat_map(|s| s.iter().map(ToString::to_string))
        .collect();
    assert_eq!(scopes, ["tasks:read"]);
    // Nothing known left is no right at all, and not "no limit".
    let newer = changed(&text, |v| {
        v["principal"]["scopes"] = serde_json::json!(["Not:a:scope"]);
    });
    let there = read(&newer, PLUGIN, now()).unwrap().principal;
    assert_eq!(there.scopes, Some(ScopeSet::default()));
}

#[test]
fn an_unknown_limit_of_an_agent_is_refused() {
    let (_, text) = sealed();
    let agent = |policies: serde_json::Value| {
        serde_json::json!({
            "grant_id": GrantId::new(), "subject": "TH-1", "toolsets": [], "tools": null,
            "policies": policies, "resource_limit": null, "sandbox": null,
            "expires_at": now(), "project": null,
        })
    };
    for (policies, known) in [
        (serde_json::json!({ "tasks:write": "review" }), true),
        (serde_json::json!({ "tasks:write": "ask_twice" }), false),
        (serde_json::json!({ "Not:a:scope": "deny" }), false),
    ] {
        let text = changed(&text, |v| v["principal"]["agent"] = agent(policies.clone()));
        let answer = read(&text, PLUGIN, now());
        assert_eq!(answer.is_ok(), known, "{policies}: {answer:?}");
    }
}

#[test]
fn an_old_caller_can_be_exchanged_for_a_while() {
    let (sealer, text) = sealed();
    let later = |s| Timestamp::from_jiff(now().as_jiff() + jiff::SignedDuration::from_secs(s));
    assert!(sealer.open_to_renew(&text, later(630)).is_ok());
    assert_eq!(
        sealer.open_to_renew(&text, later(631)),
        Err(CallerError::Expired)
    );
    let admin = changed(&text, |v| v["principal"]["role"] = "admin".into());
    assert_eq!(sealer.open_to_renew(&admin, now()), Err(CallerError::Seal));
}

#[test]
fn nobody_goes_on_asking_because_a_text_is_exchanged_again_and_again() {
    let later = |s| Timestamp::from_jiff(now().as_jiff() + jiff::SignedDuration::from_secs(s));
    let (sealer, text) = sealed();
    let mut caller = sealer.open(&text, now()).unwrap();
    assert!(!caller.is_asking(now()), "the plugin named them");
    caller.asked_at = Some(now());
    let mut asks = Vec::new();
    for at in [0, 600, 1200] {
        assert_eq!(caller.asked_at, Some(now()));
        asks.push(caller.is_asking(later(at)));
        let text = sealer.seal(&caller, later(at));
        caller = sealer.open_to_renew(&text, later(at + 600)).unwrap();
    }
    assert_eq!(asks, [true, true, false]);
}

#[test]
fn an_unknown_field_or_version_is_refused_and_not_ignored() {
    let (_, text) = sealed();
    let cases: [fn(&mut serde_json::Value); 6] = [
        |v| v["version"] = 1.into(),
        |v| v["later"] = true.into(),
        |v| v["principal"]["later"] = true.into(),
        |v| v["principal"]["kind"] = "ghost".into(),
        |v| v["principal"]["projects"] = serde_json::json!({ "some": [] }),
        |v| v["actor"]["user"]["later"] = true.into(),
    ];
    for (i, change) in cases.into_iter().enumerate() {
        let refused = read(&changed(&text, change), PLUGIN, now());
        assert!(
            matches!(refused, Err(CallerError::Unknown(_))),
            "case {i}: {refused:?}"
        );
    }
}
