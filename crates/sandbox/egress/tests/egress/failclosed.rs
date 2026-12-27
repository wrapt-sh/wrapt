//! Fail-closed behaviour (AG3 plan D6).

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::common::*;

fn echo_opts(echo: &Echo) -> Opts {
    Opts {
        resolver: HashMap::from([
            ("allowed.example".to_owned(), vec![echo.addr]),
            ("later.example".to_owned(), vec![echo.addr]),
        ]),
        exempt: vec![echo.addr],
        ..Opts::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn everything_is_refused_before_the_first_directory_fetch() {
    let echo = spawn_echo().await;
    let mut opts = echo_opts(&echo);
    opts.core_down_at_start = true;
    let stack = Stack::start(opts).await;

    let (status, _s, head) = connect(stack.egress.proxy_addr, "allowed.example:443").await;
    assert_eq!(status, 403);
    assert!(has(&head, "egress_not_ready"));
    assert_eq!(
        raw(stack.egress.inject_addr, &get(&mcp_host(), "/mcp"))
            .await
            .status,
        403
    );
    assert_eq!(echo.accepted.load(Ordering::Relaxed), 0);

    // The core comes up: the tier starts serving without a restart.
    stack.core.state.down.store(false, Ordering::Relaxed);
    stack.ready().await;
    let (status, _s, _) = connect(stack.egress.proxy_addr, "allowed.example:443").await;
    assert_eq!(status, 200);
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_core_down_the_last_snapshot_keeps_serving() {
    let echo = spawn_echo().await;
    let stack = Stack::start(echo_opts(&echo)).await;
    stack.ready().await;
    stack.core.state.down.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(300)).await;

    let (status, _s, _) = connect(stack.egress.proxy_addr, "allowed.example:443").await;
    assert_eq!(status, 200, "established sandboxes keep working");
    // No new bindings while the core is down: a new sandbox is not learned.
    let mut dir = stack.core.state.directory.lock().unwrap().clone();
    dir.push(sandbox_entry(
        "sb-new",
        "127.0.0.9",
        "allowed.example\n",
        false,
    ));
    stack.core.state.set_directory(dir);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        stack
            .egress
            .state
            .lookup("127.0.0.9".parse().unwrap())
            .is_err()
    );
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sandbox_removed_from_the_directory_is_refused_on_the_next_poll() {
    let echo = spawn_echo().await;
    let stack = Stack::start(echo_opts(&echo)).await;
    stack.ready().await;
    let (status, _s, _) = connect(stack.egress.proxy_addr, "allowed.example:443").await;
    assert_eq!(status, 200);

    stack.core.state.set_directory(vec![]);
    let state = stack.egress.state.clone();
    eventually("the sandbox is gone", || state.sandbox_ids().is_empty()).await;
    let (status, _s, head) = connect(stack.egress.proxy_addr, "allowed.example:443").await;
    assert_eq!(status, 403);
    assert!(has(&head, "unknown_source"));
    assert_eq!(
        raw(stack.egress.inject_addr, &get(&mcp_host(), "/mcp"))
            .await
            .status,
        403
    );
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_cached_token_gives_503_and_a_410_drops_it_at_once() {
    let stack = Stack::start(Opts::default()).await;
    stack.ready().await;
    let inject = stack.egress.inject_addr;
    assert_eq!(raw(inject, &get(&mcp_host(), "/mcp")).await.status, 200);

    // A 404 (no grant) leaves no token.
    stack
        .core
        .state
        .set_session(SANDBOX, SessionScript::NotFound);
    let state = stack.egress.state.clone();
    eventually("token dropped on 404", || state.session(SANDBOX).is_none()).await;
    let r = raw(inject, &get(&mcp_host(), "/mcp")).await;
    assert_eq!(r.status, 503);
    assert!(r.body().contains("sandbox_session_unavailable"));

    // A fresh grant, then a token that is already expired is not used.
    let token = fake_token("hrn_agt_");
    stack.core.state.set_session(
        SANDBOX,
        SessionScript::Ok {
            token: token.clone(),
            acme: None,
            expires_in_secs: 1800,
        },
    );
    eventually("token back", || state.session(SANDBOX).is_some()).await;
    assert_eq!(raw(inject, &get(&mcp_host(), "/mcp")).await.status, 200);
    stack.core.state.set_session(
        SANDBOX,
        SessionScript::Ok {
            token: token.clone(),
            acme: None,
            expires_in_secs: -1,
        },
    );
    eventually("expired token unusable", || {
        state.session(SANDBOX).is_none()
    })
    .await;
    assert_eq!(raw(inject, &get(&mcp_host(), "/mcp")).await.status, 503);

    // 410 grant_revoked.
    stack.core.state.set_session(
        SANDBOX,
        SessionScript::Ok {
            token,
            acme: None,
            expires_in_secs: 1800,
        },
    );
    eventually("token back again", || state.session(SANDBOX).is_some()).await;
    stack.core.state.set_session(SANDBOX, SessionScript::Gone);
    eventually("token dropped on 410", || state.session(SANDBOX).is_none()).await;
    let before = stack.core.state.seen_paths().len();
    assert_eq!(raw(inject, &get(&mcp_host(), "/mcp")).await.status, 503);
    assert_eq!(
        stack.core.state.seen_paths().len(),
        before,
        "nothing was forwarded"
    );
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_exception_applies_on_the_next_poll() {
    let echo = spawn_echo().await;
    let stack = Stack::start(echo_opts(&echo)).await;
    stack.ready().await;
    let (status, _s, head) = connect(stack.egress.proxy_addr, "later.example:443").await;
    assert_eq!(status, 403, "{}", String::from_utf8_lossy(&head));

    stack.core.state.set_directory(vec![sandbox_entry(
        SANDBOX,
        "127.0.0.1",
        "allowed.example\nlater.example\n",
        false,
    )]);
    eventually("the exception is live", || {
        stack
            .egress
            .state
            .entry(SANDBOX)
            .is_some_and(|e| e.policy.connect("later.example", 443).is_allow())
    })
    .await;
    let (status, _s, _) = connect(stack.egress.proxy_addr, "later.example:443").await;
    assert_eq!(status, 200);
    stack.egress.shutdown().await;
}
