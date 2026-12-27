//! D18 for the registry: who creates, reads and edits what (members own drafts, reviewers and
//! admins edit any, guests read what is shared, agents name the version they overwrite, a
//! read-only token never writes).

use wrapt_ab_api::{AbError, ExperimentStatus, UpdateExperiment};
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role, ScopeSet};
use wrapt_core::{Actor, Ctx};

use crate::registry::input;
use crate::support::{Fx, admin, guest, member, user};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Expect {
    Ok,
    Forbidden,
    NotFound,
    Precondition,
}

fn outcome<T>(r: Result<T, AbError>) -> Expect {
    match r {
        Ok(_) => Expect::Ok,
        Err(AbError::Forbidden) => Expect::Forbidden,
        Err(AbError::NotFound) => Expect::NotFound,
        Err(AbError::PreconditionRequired) => Expect::Precondition,
        Err(e) => panic!("unexpected {e:?}"),
    }
}

fn scoped(n: u128, scopes: &[&str]) -> Principal {
    let set: ScopeSet = scopes.iter().map(|s| s.parse().unwrap()).collect();
    Principal::new(user(n), Role::Member, PrincipalKind::Pat).with_scopes(set)
}

fn agent_cx(fx: &Fx, n: u128) -> Ctx {
    let info = AgentInfo {
        kind: AgentKind::Thread,
        reference: "TH-1".parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "codex".to_owned(),
    };
    let principal =
        Principal::new(user(n), Role::Member, PrincipalKind::Agent).with_agent(AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        ));
    Ctx::builder(
        Actor::Agent {
            user_id: user(n),
            agent: info,
        },
        principal,
        fx.clock.clone(),
    )
    .build()
    .unwrap()
}

fn rename() -> UpdateExperiment {
    UpdateExperiment {
        title: Some("Renamed".into()),
        ..Default::default()
    }
}

async fn set_status(fx: &Fx, status: ExperimentStatus) {
    sqlx::query("UPDATE experiments.experiment SET status = $1")
        .bind(status.as_str())
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn create_by_role() {
    let fx = Fx::new().await;
    fx.reviewers(&[user(5)]).await;
    let task = fx.task("todo").await;
    let rows: Vec<(&str, Ctx, Expect)> = vec![
        ("member", fx.cx(member(1)), Expect::Ok),
        ("reviewer", fx.cx(member(5)), Expect::Ok),
        ("admin", fx.cx(admin(4)), Expect::Ok),
        ("guest", fx.cx(guest(3)), Expect::Forbidden),
        (
            "read-only token",
            fx.cx(scoped(1, &["ab:read"])),
            Expect::Forbidden,
        ),
        (
            "write token",
            fx.cx(scoped(1, &["ab:read", "ab:write"])),
            Expect::Ok,
        ),
        ("agent", agent_cx(&fx, 1), Expect::Ok),
    ];
    for (name, cx, want) in rows {
        assert_eq!(
            outcome(fx.service.create(&cx, input(&task)).await),
            want,
            "{name}"
        );
    }
}

#[tokio::test]
async fn agent_created_drafts_are_marked() {
    let fx = Fx::new().await;
    let task = fx.task("todo").await;
    let e = fx
        .service
        .create(&agent_cx(&fx, 1), input(&task))
        .await
        .unwrap();
    assert!(e.ai_drafted);
}

#[tokio::test]
async fn update_by_role_and_status() {
    let fx = Fx::new().await;
    fx.reviewers(&[user(5)]).await;
    let task = fx.task("todo").await;
    fx.service
        .create(&fx.cx(member(1)), input(&task))
        .await
        .unwrap();
    // (name, principal, status of the experiment, expected)
    let rows: Vec<(&str, Ctx, ExperimentStatus, Expect)> = vec![
        (
            "owner, draft",
            fx.cx(member(1)),
            ExperimentStatus::Draft,
            Expect::Ok,
        ),
        (
            "owner, review",
            fx.cx(member(1)),
            ExperimentStatus::Review,
            Expect::Ok,
        ),
        (
            "owner, running",
            fx.cx(member(1)),
            ExperimentStatus::Running,
            Expect::Ok,
        ),
        (
            "other member, draft",
            fx.cx(member(2)),
            ExperimentStatus::Draft,
            Expect::Forbidden,
        ),
        (
            "other member, running",
            fx.cx(member(2)),
            ExperimentStatus::Running,
            Expect::Forbidden,
        ),
        (
            "reviewer, running",
            fx.cx(member(5)),
            ExperimentStatus::Running,
            Expect::Ok,
        ),
        (
            "reviewer, decided",
            fx.cx(member(5)),
            ExperimentStatus::Decided,
            Expect::Ok,
        ),
        (
            "admin, stopped",
            fx.cx(admin(4)),
            ExperimentStatus::Stopped,
            Expect::Ok,
        ),
        (
            "guest",
            fx.cx(guest(3)),
            ExperimentStatus::Draft,
            Expect::Forbidden,
        ),
        (
            "read-only token",
            fx.cx(scoped(1, &["ab:read"])),
            ExperimentStatus::Draft,
            Expect::Forbidden,
        ),
        (
            "agent without version",
            agent_cx(&fx, 1),
            ExperimentStatus::Draft,
            Expect::Precondition,
        ),
    ];
    for (name, cx, status, want) in rows {
        set_status(&fx, status).await;
        let mut patch = rename();
        // Make every successful row a real change.
        patch.title = Some(format!("Renamed by {name}"));
        assert_eq!(
            outcome(fx.service.update(&cx, "AB-1", patch, None).await),
            want,
            "{name}"
        );
    }
    // An agent that names the version overwrites like its user.
    set_status(&fx, ExperimentStatus::Draft).await;
    let current = fx
        .service
        .get(&fx.cx(admin(4)), "AB-1")
        .await
        .unwrap()
        .version;
    let e = fx
        .service
        .update(&agent_cx(&fx, 1), "AB-1", rename(), Some(current))
        .await
        .unwrap();
    assert_eq!(e.title, "Renamed");
}

#[tokio::test]
async fn read_by_role_and_visibility() {
    let fx = Fx::new().await;
    let task = fx.task("todo").await;
    fx.service
        .create(&fx.cx(member(1)), input(&task))
        .await
        .unwrap();
    let rows: Vec<(&str, Ctx, Expect)> = vec![
        ("member", fx.cx(member(2)), Expect::Ok),
        ("admin", fx.cx(admin(4)), Expect::Ok),
        ("guest outside the ACL", fx.cx(guest(3)), Expect::NotFound),
        (
            "read-only token",
            fx.cx(scoped(2, &["ab:read"])),
            Expect::Ok,
        ),
        (
            "token of another module",
            fx.cx(scoped(2, &["notes:read"])),
            Expect::NotFound,
        ),
    ];
    for (name, cx, want) in rows {
        assert_eq!(outcome(fx.service.get(&cx, "AB-1").await), want, "{name}");
    }
    sqlx::query("UPDATE experiments.experiment SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid]")
        .bind(user(3).to_string())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        outcome(fx.service.get(&fx.cx(guest(3)), "AB-1").await),
        Expect::Ok
    );
    assert_eq!(
        outcome(fx.service.get(&fx.cx(member(2)), "AB-1").await),
        Expect::NotFound
    );
}

#[tokio::test]
async fn flags_by_role() {
    use crate::flags::{force, make_flag, new_flag, rules as flag_rules};
    use serde_json::json;
    use wrapt_ab_api::{FlagType, KillFlag};

    let fx = Fx::new().await;
    fx.reviewers(&[user(5)]).await;
    let cx = |p| fx.cx(p);

    // Create: members, reviewers and admins; not guests or read-only tokens.
    let rows: Vec<(&str, Ctx, Expect)> = vec![
        ("member", cx(member(1)), Expect::Ok),
        ("reviewer", cx(member(5)), Expect::Ok),
        ("admin", cx(admin(4)), Expect::Ok),
        ("guest", cx(guest(3)), Expect::Forbidden),
        (
            "read-only token",
            cx(scoped(1, &["ab:read"])),
            Expect::Forbidden,
        ),
        (
            "write token",
            cx(scoped(1, &["ab:read", "ab:write"])),
            Expect::Ok,
        ),
        ("agent", agent_cx(&fx, 1), Expect::Ok),
    ];
    for (i, (name, who, want)) in rows.into_iter().enumerate() {
        let got = fx
            .flags
            .create_flag(
                &who,
                new_flag(&format!("role-flag-{i}"), FlagType::Boolean, json!(false)),
            )
            .await;
        assert_eq!(outcome(got), want, "create: {name}");
    }

    // Read: everyone but a guest.
    let flag = make_flag(&fx, "role-flag", FlagType::Boolean, json!(false)).await;
    let rows: Vec<(&str, Ctx, Expect)> = vec![
        ("member", cx(member(2)), Expect::Ok),
        ("read-only token", cx(scoped(2, &["ab:read"])), Expect::Ok),
        ("agent", agent_cx(&fx, 2), Expect::Ok),
        ("guest", cx(guest(3)), Expect::Forbidden),
        (
            "other module token",
            cx(scoped(2, &["notes:read"])),
            Expect::Forbidden,
        ),
    ];
    for (name, who, want) in rows {
        assert_eq!(
            outcome(fx.flags.get_flag(&who, &flag.key).await),
            want,
            "get: {name}"
        );
    }

    // Rules outside production: any member who may write; an agent names the version.
    let version = fx
        .flags
        .get_flag(&cx(member(1)), &flag.key)
        .await
        .unwrap()
        .version;
    let rows: Vec<(&str, Ctx, Option<wrapt_core::Version>, Expect)> = vec![
        ("member", cx(member(2)), None, Expect::Ok),
        ("guest", cx(guest(3)), None, Expect::Forbidden),
        (
            "read-only token",
            cx(scoped(2, &["ab:read"])),
            None,
            Expect::Forbidden,
        ),
        (
            "agent without a version",
            agent_cx(&fx, 2),
            None,
            Expect::Precondition,
        ),
    ];
    for (name, who, expected, want) in rows {
        let got = fx
            .flags
            .set_flag_rules(
                &who,
                &flag.key,
                "development",
                flag_rules(vec![force(json!(true))]),
                expected,
            )
            .await;
        assert_eq!(outcome(got), want, "rules: {name}");
    }
    let current = fx
        .flags
        .get_flag(&cx(member(1)), &flag.key)
        .await
        .unwrap()
        .version;
    assert!(current > version);
    fx.flags
        .set_flag_rules(
            &agent_cx(&fx, 2),
            &flag.key,
            "development",
            flag_rules(vec![]),
            Some(current),
        )
        .await
        .unwrap();

    // Kill: reviewers and admins only; never an agent or a token.
    let kill = |environment: &str| KillFlag {
        environment: environment.into(),
        value: None,
        reason: "test".into(),
    };
    let rows: Vec<(&str, Ctx, &str, Expect)> = vec![
        ("member", cx(member(2)), "staging", Expect::Forbidden),
        ("guest", cx(guest(3)), "staging", Expect::Forbidden),
        (
            "write token",
            cx(scoped(2, &["ab:read", "ab:write"])),
            "staging",
            Expect::Forbidden,
        ),
        ("agent", agent_cx(&fx, 5), "staging", Expect::Forbidden),
        ("reviewer", cx(member(5)), "staging", Expect::Ok),
        ("admin", cx(admin(4)), "development", Expect::Ok),
    ];
    for (name, who, environment, want) in rows {
        let got = fx
            .flags
            .kill_flag(&who, &flag.key, kill(environment), None)
            .await;
        assert_eq!(outcome(got), want, "kill: {name}");
    }
}
