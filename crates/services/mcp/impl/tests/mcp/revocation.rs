//! D6: an agent token stops working the moment its grant is revoked, the agents are frozen or
//! the token expires; agent tokens work on the sandbox listener only, with the right sandbox id.
//! Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::json;
use support::world::{AgentCreds, GrantSpec, MAYA, World};
use wrapt_core::principal::Role;

async fn status(w: &World, who: &AgentCreds) -> u16 {
    w.agent_call(who, "wrapt_whoami", json!({})).await.0
}

fn spec() -> GrantSpec {
    GrantSpec::new(&["tasks:read"])
}

#[tokio::test]
async fn revoking_a_grant_stops_its_token_at_once() {
    let w = World::new().await;
    let who = w.grant(spec()).await;
    assert_eq!(status(&w, &who).await, 200);
    assert_eq!(status(&w, &who).await, 200, "a cached resolution works too");
    w.identity
        .agent_grants()
        .revoke(
            &w.session_cx(support::world::TOM, Role::Member),
            who.grant_id,
            "done",
        )
        .await
        .unwrap();
    assert_eq!(status(&w, &who).await, 401);
    // another grant of the same user is not affected
    let other = w.grant(spec()).await;
    assert_eq!(status(&w, &other).await, 200);
}

#[tokio::test]
async fn freezing_stops_every_agent_and_unfreezing_does_not_revive_old_grants() {
    let w = World::new().await;
    let first = w.grant(spec()).await;
    let second = w.grant(spec()).await;
    assert_eq!(status(&w, &first).await, 200);
    assert_eq!(status(&w, &second).await, 200);

    let maya = w.session_cx(MAYA, Role::Admin);
    w.identity
        .agent_grants()
        .freeze(&maya, "drill")
        .await
        .unwrap();
    assert_eq!(status(&w, &first).await, 401);
    assert_eq!(status(&w, &second).await, 401);

    w.identity
        .agent_grants()
        .unfreeze(&maya, "drill over")
        .await
        .unwrap();
    assert_eq!(status(&w, &first).await, 401, "the old grant stays dead");
    assert_eq!(status(&w, &second).await, 401);
    let fresh = w.grant(spec()).await;
    assert_eq!(
        status(&w, &fresh).await,
        200,
        "a grant issued afterwards works"
    );
}

#[tokio::test]
async fn a_token_expires_after_thirty_minutes() {
    let w = World::new().await;
    let who = w.grant(spec().ttl(3 * 3_600)).await;
    assert_eq!(status(&w, &who).await, 200);
    w.advance(29 * 60);
    assert_eq!(status(&w, &who).await, 200);
    w.advance(2 * 60);
    assert_eq!(status(&w, &who).await, 401);
    // the grant is alive: the broker mints a new token
    let token = w
        .identity
        .agent_grants()
        .mint_token(&wrapt_testkit::system_ctx(w.clock.clone()), who.grant_id)
        .await
        .unwrap();
    let again = AgentCreds {
        token: token.token,
        ..who
    };
    assert_eq!(status(&w, &again).await, 200);
}

#[tokio::test]
async fn a_grant_expires_with_its_ttl() {
    let w = World::new().await;
    let who = w.grant(spec().ttl(10 * 60)).await;
    assert_eq!(status(&w, &who).await, 200);
    w.advance(11 * 60);
    assert_eq!(status(&w, &who).await, 401);
}

#[tokio::test]
async fn agent_tokens_work_on_the_sandbox_listener_only() {
    let w = World::new().await;
    let who = w.grant(spec()).await;
    assert_eq!(status(&w, &who).await, 200);

    // public listener: refused, with or without the sandbox header
    let (code, _) = w
        .call(&w.public, Some(&who.token), None, "wrapt_whoami", json!({}))
        .await;
    assert_eq!(code, 401);
    let (code, _) = w
        .call(
            &w.public,
            Some(&who.token),
            Some(&who.sandbox),
            "wrapt_whoami",
            json!({}),
        )
        .await;
    assert_eq!(code, 401);

    // sandbox listener: a wrong or missing sandbox id is refused
    for sandbox in [Some("sb-other"), None] {
        let (code, _) = w
            .call(
                &w.sandbox,
                Some(&who.token),
                sandbox,
                "wrapt_whoami",
                json!({}),
            )
            .await;
        assert_eq!(code, 401, "{sandbox:?}");
    }
    assert_eq!(status(&w, &who).await, 200, "the right id still works");

    // no credentials at all
    let (code, _) = w
        .call(
            &w.sandbox,
            None,
            Some(&who.sandbox),
            "wrapt_whoami",
            json!({}),
        )
        .await;
    assert_eq!(code, 401);
}

#[tokio::test]
async fn a_pat_works_on_the_public_listener_and_not_on_the_sandbox_one() {
    let w = World::new().await;
    let pat = w.pat(Some(&["tasks:read"])).await;
    let (code, body) = w.pat_call(&pat, "wrapt_whoami", json!({})).await;
    assert_eq!(code, 200);
    assert_eq!(body["result"]["structuredContent"]["kind"], "pat");
    let (code, _) = w
        .call(
            &w.sandbox,
            Some(&pat),
            Some("sb-fictional-0"),
            "wrapt_whoami",
            json!({}),
        )
        .await;
    assert_eq!(code, 401);
}
