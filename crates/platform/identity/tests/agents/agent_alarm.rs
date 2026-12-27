//! Token replay from a non-matching sandbox (AG6a G2, ADR-0057 control 14): the request is still
//! refused, a security audit row is written and `AgentAlarm::raise` is called, at most once per
//! grant per minute. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use serde_json::json;
use support::{Fixture, TOM, ZOE, advance, fixture, member_cx, seeds};
use wrapt_core::alarm::{AgentAlarm, AgentAlarmKind};
use wrapt_core::auth::{Authorization, Credentials};
use wrapt_core::id::GrantId;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock, Ctx};
use wrapt_db::Tx;
use wrapt_identity::{
    AgentToken, Authentication, Binding, IdentityError, IdentityEvent, Listener, NewAgentGrant,
    SCHEMA,
};
use wrapt_testkit::system_ctx;

const HOUR: i64 = 3_600;

#[derive(Default)]
struct Recorder(Mutex<Vec<AgentAlarmKind>>);

impl Recorder {
    fn seen(&self) -> Vec<AgentAlarmKind> {
        self.0.lock().unwrap().clone()
    }
}

impl AgentAlarm for Recorder {
    fn raise(&self, _cx: &Ctx, kind: AgentAlarmKind) {
        self.0.lock().unwrap().push(kind);
    }
}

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

async fn grant(f: &Fixture, user: wrapt_core::id::UserId, sandbox: &str) -> (GrantId, AgentToken) {
    let cx = member_cx(f, user);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let g = f
        .identity
        .agent_grants()
        .issue(
            &mut tx,
            &cx,
            NewAgentGrant {
                tools: None,
                on_behalf_of: user,
                subject: "TH-1".parse().unwrap(),
                scopes: vec!["tasks:read".parse().unwrap()],
                data_classes: vec![DataClass::Revenue],
                resource_limit: None,
                toolsets: vec!["core".to_owned()],
                policies: json!({}),
                binding: Binding::Sandbox,
                sandbox_id: Some(sandbox.to_owned()),
                expires_at: at(f, 2 * HOUR),
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let t = f
        .identity
        .agent_grants()
        .mint_token(&system_ctx(f.clock.clone()), g.id)
        .await
        .unwrap();
    (g.id, t)
}

async fn resolve(
    f: &Fixture,
    token: &str,
    sandbox: Option<&str>,
) -> Result<Authentication, IdentityError> {
    f.identity
        .resolve(&Credentials {
            listener: Listener::Sandbox,
            session: None,
            authorization: Some(Authorization::Bearer(token.to_owned())),
            client_ip: None,
            sandbox: sandbox.map(str::to_owned),
        })
        .await
}

fn mismatches(f: &Fixture) -> Vec<IdentityEvent> {
    f.sink
        .events()
        .into_iter()
        .filter(|e| matches!(e, IdentityEvent::AgentTokenSandboxMismatch { .. }))
        .collect()
}

#[tokio::test]
async fn a_live_token_from_another_sandbox_is_refused_audited_and_raised_once_a_minute() {
    let f = seeded().await;
    let alarm = Arc::new(Recorder::default());
    assert!(f.identity.set_agent_alarm(alarm.clone()));
    assert!(
        !f.identity.set_agent_alarm(Arc::new(Recorder::default())),
        "the first registration wins"
    );
    let (g, t) = grant(&f, TOM, "th-1").await;
    f.sink.take();

    // The right sandbox: no alarm.
    resolve(&f, &t.token, Some("th-1")).await.unwrap();
    assert!(alarm.seen().is_empty());

    // The wrong one: 401 every time, one audit row and one alarm for the first.
    for _ in 0..3 {
        let r = resolve(&f, &t.token, Some("th-9")).await;
        assert!(matches!(r, Err(IdentityError::Unauthenticated)), "{r:?}");
    }
    assert_eq!(
        alarm.seen(),
        vec![AgentAlarmKind::TokenSandboxMismatch {
            grant_id: g,
            presented_sandbox: Some("th-9".to_owned()),
        }]
    );
    assert_eq!(
        mismatches(&f),
        vec![IdentityEvent::AgentTokenSandboxMismatch {
            grant_id: g,
            user_id: TOM,
            presented_sandbox: Some("th-9".to_owned()),
        }]
    );

    // A minute later it raises again (and the legitimate sandbox still works).
    advance(&f, 59);
    let _ = resolve(&f, &t.token, Some("th-9")).await;
    assert_eq!(alarm.seen().len(), 1);
    advance(&f, 1);
    let _ = resolve(&f, &t.token, Some("th-8")).await;
    assert_eq!(alarm.seen().len(), 2);
    assert_eq!(mismatches(&f).len(), 2);
    resolve(&f, &t.token, Some("th-1")).await.unwrap();
}

#[tokio::test]
async fn the_throttle_is_per_grant() {
    let f = seeded().await;
    let alarm = Arc::new(Recorder::default());
    f.identity.set_agent_alarm(alarm.clone());
    let (g1, t1) = grant(&f, TOM, "th-1").await;
    let (g2, t2) = grant(&f, ZOE, "th-2").await;
    let _ = resolve(&f, &t1.token, Some("th-2")).await;
    let _ = resolve(&f, &t2.token, Some("th-1")).await;
    let grants: Vec<_> = alarm.seen().iter().map(AgentAlarmKind::grant_id).collect();
    assert_eq!(grants, vec![g1, g2]);
}

#[tokio::test]
async fn an_ill_formed_sandbox_header_is_not_passed_on_and_no_alarm_registered_is_fine() {
    let f = seeded().await;
    let (_, t) = grant(&f, TOM, "th-1").await;
    f.sink.take();
    // No hook: still 401, still audited.
    let r = resolve(&f, &t.token, Some("not a sandbox id <script>")).await;
    assert!(matches!(r, Err(IdentityError::Unauthenticated)));
    assert_eq!(
        mismatches(&f),
        vec![IdentityEvent::AgentTokenSandboxMismatch {
            grant_id: mismatches_grant(&f),
            user_id: TOM,
            presented_sandbox: None,
        }]
    );
}

fn mismatches_grant(f: &Fixture) -> GrantId {
    match mismatches(f).remove(0) {
        IdentityEvent::AgentTokenSandboxMismatch { grant_id, .. } => grant_id,
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn a_dead_token_or_a_missing_header_raises_nothing() {
    let f = seeded().await;
    let alarm = Arc::new(Recorder::default());
    f.identity.set_agent_alarm(alarm.clone());
    let (g, t) = grant(&f, TOM, "th-1").await;
    // No header at all.
    assert!(resolve(&f, &t.token, None).await.is_err());
    // Revoked grant, wrong sandbox: the token is not live, so it is plain unauthenticated.
    f.identity
        .agent_grants()
        .revoke(&member_cx(&f, TOM), g, "thread_finished")
        .await
        .unwrap();
    assert!(resolve(&f, &t.token, Some("th-9")).await.is_err());
    assert!(alarm.seen().is_empty());
    assert!(mismatches(&f).is_empty());
}
