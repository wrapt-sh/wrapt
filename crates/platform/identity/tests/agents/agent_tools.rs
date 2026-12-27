//! The exact tool list on agent grants (AG6d D7). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{Fixture, TOM, fixture, member_cx, seeds};
use wrapt_core::auth::{Authorization, Credentials};
use wrapt_core::id::GrantId;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock, Ctx};
use wrapt_db::Tx;
use wrapt_identity::{
    AgentAmendment, AgentGrant, AgentToken, Authentication, Binding, Listener, NewAgentGrant,
    SCHEMA,
};
use wrapt_testkit::system_ctx;

const HOUR: i64 = 3_600;
const SANDBOX: &str = "sb-fictional-tools";

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn at(f: &Fixture, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

fn new_grant(f: &Fixture, sandbox: &str, tools: Option<Vec<String>>) -> NewAgentGrant {
    NewAgentGrant {
        on_behalf_of: TOM,
        subject: "TH-1".parse().unwrap(),
        scopes: vec!["tasks:read".parse().unwrap()],
        data_classes: vec![DataClass::Revenue],
        resource_limit: None,
        toolsets: vec!["core".to_owned(), "tasks".to_owned()],
        tools,
        policies: json!({"*": {"mode": "deny"}}),
        binding: Binding::Sandbox,
        sandbox_id: Some(sandbox.to_owned()),
        expires_at: at(f, 2 * HOUR),
        project_id: None,
    }
}

fn list() -> Vec<String> {
    vec![
        "toolset:core".to_owned(),
        "toolset:tasks".to_owned(),
        "tool:loops.report_run".to_owned(),
    ]
}

async fn issue(f: &Fixture, sandbox: &str, tools: Option<Vec<String>>) -> AgentGrant {
    let cx = member_cx(f, TOM);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let g = f
        .identity
        .agent_grants()
        .issue(&mut tx, &cx, new_grant(f, sandbox, tools))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    g
}

fn sys(f: &Fixture) -> Ctx {
    system_ctx(f.clock.clone())
}

async fn token(f: &Fixture, id: GrantId) -> AgentToken {
    f.identity
        .agent_grants()
        .mint_token(&sys(f), id)
        .await
        .unwrap()
}

async fn resolve(f: &Fixture, token: &str) -> Authentication {
    f.identity
        .resolve(&Credentials {
            listener: Listener::Sandbox,
            session: None,
            authorization: Some(Authorization::Bearer(token.to_owned())),
            client_ip: None,
            sandbox: Some(SANDBOX.to_owned()),
        })
        .await
        .unwrap()
}

fn tools_of(auth: &Authentication) -> Option<Vec<String>> {
    let Authentication::Agent { principal, .. } = auth else {
        panic!("expected an agent")
    };
    principal.agent.as_ref().unwrap().tools.clone()
}

#[tokio::test]
async fn a_tool_list_round_trips_through_get_and_the_sandbox_session() {
    let f = seeded().await;
    let g = issue(&f, SANDBOX, Some(list())).await;
    assert_eq!(g.tools, Some(list()));
    let got = f
        .identity
        .agent_grants()
        .get(&member_cx(&f, TOM), g.id)
        .await
        .unwrap();
    assert_eq!(got.tools, Some(list()));
    let session = f
        .identity
        .agent_grants()
        .sandbox_session(&sys(&f), SANDBOX)
        .await
        .unwrap();
    assert_eq!(session.tools, Some(list()));
}

#[tokio::test]
async fn authentication_puts_the_list_on_the_scope_and_none_stays_none() {
    let f = seeded().await;
    let g = issue(&f, SANDBOX, Some(list())).await;
    let t = token(&f, g.id).await;
    assert_eq!(tools_of(&resolve(&f, &t.token).await), Some(list()));

    let f = seeded().await;
    let g = issue(&f, SANDBOX, None).await;
    assert_eq!(g.tools, None);
    let t = token(&f, g.id).await;
    assert_eq!(tools_of(&resolve(&f, &t.token).await), None);
    let session = f
        .identity
        .agent_grants()
        .sandbox_session(&sys(&f), SANDBOX)
        .await
        .unwrap();
    assert_eq!(session.tools, None);
}

#[tokio::test]
async fn amending_the_access_keeps_the_list() {
    let f = seeded().await;
    let g = issue(&f, SANDBOX, Some(list())).await;
    let amended = f
        .identity
        .agent_grants()
        .amend(
            &member_cx(&f, TOM),
            g.id,
            AgentAmendment {
                scopes: vec!["tasks:read".parse().unwrap()],
                data_classes: vec![],
                toolsets: vec!["core".to_owned()],
                policies: json!({"*": {"mode": "deny"}}),
                expires_at: at(&f, 3 * HOUR),
            },
        )
        .await
        .unwrap();
    assert_eq!(amended.tools, Some(list()));
    let t = token(&f, g.id).await;
    assert_eq!(tools_of(&resolve(&f, &t.token).await), Some(list()));
}

#[tokio::test]
async fn the_access_fingerprint_changes_when_the_list_differs() {
    let f = seeded().await;
    let a = issue(&f, "sb-fp-a", Some(list())).await;
    let b = issue(&f, "sb-fp-b", Some(vec!["toolset:core".to_owned()])).await;
    let c = issue(&f, "sb-fp-c", None).await;
    let mut prints = Vec::new();
    for (g, sandbox) in [(a.id, "sb-fp-a"), (b.id, "sb-fp-b"), (c.id, "sb-fp-c")] {
        let t = token(&f, g).await;
        let auth = f
            .identity
            .resolve(&Credentials {
                listener: Listener::Sandbox,
                session: None,
                authorization: Some(Authorization::Bearer(t.token)),
                client_ip: None,
                sandbox: Some(sandbox.to_owned()),
            })
            .await
            .unwrap();
        prints.push(auth.access_fingerprint().unwrap());
    }
    assert_ne!(prints[0], prints[1]);
    assert_ne!(prints[0], prints[2]);
    assert_ne!(prints[1], prints[2]);
}
