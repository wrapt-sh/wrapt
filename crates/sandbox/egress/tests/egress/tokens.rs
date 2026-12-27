//! Tokens never reach the client or the logs, in success and in every failure mode.

use std::sync::atomic::Ordering;

use crate::common::*;

#[tokio::test(flavor = "multi_thread")]
async fn tokens_never_reach_the_client_or_the_logs() {
    let upstream = spawn_http().await;
    let agent = fake_token("hrn_agt_");
    let acme = fake_token("acme_");
    let opts = Opts {
        sandboxes: vec![sandbox_entry(
            SANDBOX,
            "127.0.0.1",
            "allowed.example\n",
            true,
        )],
        session: Some(SessionScript::Ok {
            token: agent.clone(),
            acme: Some(acme.clone()),
            expires_in_secs: 1800,
        }),
        acme_upstream: Some(upstream.addr),
        ..Opts::default()
    };
    let stack = Stack::start(opts).await;
    stack.ready().await;
    let inject = stack.egress.inject_addr;
    let secrets = [agent.as_str(), acme.as_str(), SERVICE_TOKEN];
    let mut replies = Vec::new();

    // Success, and upstream errors.
    replies.push(raw(inject, &get(&mcp_host(), "/mcp")).await);
    replies.push(raw(inject, &get(&mcp_host(), "/mcp?code=500")).await);
    replies.push(raw(inject, &get(&mcp_host(), "/mcp?code=401")).await);
    replies.push(raw(inject, &get(&acme_host(), "/v1/x")).await);
    replies.push(raw(inject, &get(&acme_host(), "/v1/x?code=500")).await);
    assert_eq!(replies[1].status, 500);
    assert_eq!(replies[2].status, 401);

    // Core down: the cached session keeps serving.
    stack.core.state.down.store(true, Ordering::Relaxed);
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let during = raw(inject, &get(&mcp_host(), "/mcp")).await;
    assert_eq!(during.status, 200, "{}", during.text());
    replies.push(during);

    // Expired session.
    stack.core.state.down.store(false, Ordering::Relaxed);
    stack.core.state.set_session(
        SANDBOX,
        SessionScript::Ok {
            token: agent.clone(),
            acme: Some(acme.clone()),
            expires_in_secs: -60,
        },
    );
    let state = stack.egress.state.clone();
    eventually("the expired session is cached", || {
        state.session(SANDBOX).is_none()
    })
    .await;
    let expired = raw(inject, &get(&mcp_host(), "/mcp")).await;
    assert_eq!(expired.status, 503);
    assert!(expired.body().contains("sandbox_session_unavailable"));
    replies.push(expired);

    // 410.
    stack.core.state.set_session(SANDBOX, SessionScript::Gone);
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let gone = raw(inject, &get(&acme_host(), "/v1/x")).await;
    assert_eq!(gone.status, 503);
    replies.push(gone);

    for (i, r) in replies.iter().enumerate() {
        for secret in secrets {
            assert!(
                !has(&r.raw, secret),
                "reply {i} leaked a credential:\n{}",
                r.text()
            );
        }
    }
    // Let the access records flush, then check the logs of the whole run.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let logs = stack.logs.text();
    assert!(logs.contains("egress.access"), "the run logged accesses");
    for secret in secrets {
        assert!(!logs.contains(secret), "a credential reached the logs");
    }
    // What the core and the provider received did carry them (the test proves injection happened).
    assert!(stack.core.state.seen_paths().iter().any(|s| {
        s.headers
            .get("authorization")
            .is_some_and(|v| v == &format!("Bearer {agent}"))
    }));
    stack.egress.shutdown().await;
}
