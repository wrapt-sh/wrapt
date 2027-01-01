//! The people and agents of the tests about loops: a token of Maya's, and the agent of a run with
//! the grant that the engine gives it.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role, Scope, ScopeSet};
use wrapt_core::time::Clock;

use crate::support::{self, MAYA, TestApp};

pub(crate) fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

pub(crate) fn cx(t: &TestApp, principal: Principal, actor: Actor) -> Ctx {
    let clock: Arc<dyn Clock> = t.clock.clone();
    Ctx::builder(actor, principal, clock).build().unwrap()
}

/// A PAT of Maya's with `list`.
pub(crate) fn pat_cx(t: &TestApp, list: &[&str]) -> Ctx {
    cx(
        t,
        Principal::new(MAYA, Role::Admin, PrincipalKind::Pat).with_scopes(scopes(list)),
        Actor::User { user_id: MAYA },
    )
}

/// The agent of the run `L-1/run-1` with `toolsets` and `list`.
pub(crate) fn agent_cx(t: &TestApp, toolsets: &[&str], list: &[&str]) -> Ctx {
    let info = AgentInfo {
        kind: AgentKind::LoopRun,
        reference: "L-1/run-1".parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "loops".to_owned(),
    };
    let scope = AgentScope::new(
        info.grant_id,
        info.reference.clone(),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    )
    .with_toolsets(toolsets.iter().copied());
    let principal = Principal::new(MAYA, Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(list))
        .with_agent(scope);
    cx(
        t,
        principal,
        Actor::Agent {
            user_id: MAYA,
            agent: info,
        },
    )
}

/// The context of a grant as the engine issues it (`grant_parts`), for the run of a loop with this definition, tool list and policies.
pub(crate) async fn grant_cx_of(
    t: &TestApp,
    subject: &str,
    sandbox: &str,
    def: &wrapt_loops_api::LoopDefinition,
    allowed: &[String],
    policies: &Value,
) -> Ctx {
    use wrapt_core::auth::{Authenticator, Authorization, Credentials, Listener};
    use wrapt_core::time::Timestamp;
    use wrapt_db::Tx;
    use wrapt_identity::{Binding, NewAgentGrant};
    use wrapt_loops_api::RunMode;

    let (scopes, toolsets, policies) =
        wrapt_loops::grant_parts(def, allowed, RunMode::Normal, policies);
    let cx = support::session_cx(t, MAYA, Role::Admin, 60);
    let expires_at = Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    );
    let identity = &t.app.platform.identity;
    let mut tx = Tx::begin(&t.app.platform.db, wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    let grant = identity
        .agent_grants()
        .issue(
            &mut tx,
            &cx,
            NewAgentGrant {
                tools: None,
                on_behalf_of: MAYA,
                subject: subject.parse().unwrap(),
                scopes: scopes.iter().map(|s| s.parse().unwrap()).collect(),
                data_classes: vec![],
                resource_limit: None,
                toolsets,
                policies,
                binding: Binding::Sandbox,
                sandbox_id: Some(sandbox.to_owned()),
                expires_at,
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let system = Ctx::system("test", t.clock.clone());
    let token = identity
        .agent_grants()
        .mint_token(&system, grant.id)
        .await
        .unwrap()
        .token;
    let who = Authenticator::authenticate(
        identity,
        &Credentials {
            listener: Listener::Sandbox,
            session: None,
            authorization: Some(Authorization::Bearer(token)),
            client_ip: None,
            sandbox: Some(sandbox.to_owned()),
        },
    )
    .await
    .unwrap();
    let clock: Arc<dyn Clock> = t.clock.clone();
    Ctx::builder(who.actor(), (*who.principal).clone(), clock)
        .build()
        .unwrap()
}

/// Two loops of Maya with one run each, and their references.
pub(crate) async fn two_runs(t: &TestApp) -> [String; 2] {
    let sys = Ctx::system("loops.composed.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &sys)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(&t.app.platform.db, &sys, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let maya = pat_cx(
        t,
        &[
            "loops:read",
            "loops:write",
            "tasks:read",
            "notes:read",
            "notes:write",
        ],
    );
    let tools = &t.app.platform.tools;
    let mut runs = Vec::new();
    for n in 1..=2 {
        let made = tools
            .call(
                &maya,
                "loops_create",
                json!({"idempotency_key": format!("c{n}"), "name": format!("Fictional loop {n}"),
                       "definition": {"instructions": "Triage the open errors."}}),
            )
            .await
            .unwrap();
        let started = tools
            .call(
                &maya,
                "loops_run",
                json!({"idempotency_key": format!("r{n}"), "ref": made.value["loop"]["ref"],
                       "mode": "test"}),
            )
            .await
            .unwrap();
        runs.push(started.value["ref"].as_str().unwrap().to_owned());
    }
    runs.try_into().unwrap()
}
