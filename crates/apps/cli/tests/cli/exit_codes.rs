//! Exit codes from real responses (plan D15, E3), through `wrapt api` and through the MCP path:
//! one decoder, one table. Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use support::{Options, TestServer, env_for, run};
use wrapt_cli::MemoryStore;
use wrapt_http::ratelimit::RateQuota;

#[tokio::test]
async fn api_maps_problems_to_exit_codes_and_writes_them_to_stderr() {
    let s = TestServer::start().await;
    let pat = s.pat(None).await;
    let store = MemoryStore::new();
    let cases: &[(&[&str], u8, &str)] = &[
        (&["api", "GET", "/api/v1/fx/forbidden"], 5, "forbidden"),
        (&["api", "GET", "/api/v1/fx/nothing-here"], 4, "not_found"),
        (
            &["api", "POST", "/api/v1/fx/conflict", "--data", "{}"],
            6,
            "conflict",
        ),
    ];
    for (args, exit, code) in cases {
        let out = run(args, env_for(&s, Some(&pat.token)), &store).await;
        assert_eq!(out.code, *exit, "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        let problem = out.error();
        assert_eq!(problem["code"], *code, "{out:?}");
        assert_eq!(
            problem["status"],
            serde_json::json!(match *exit {
                5 => 403,
                4 => 404,
                _ => 409,
            })
        );
    }
    // No token: the stack answers unauthenticated.
    let out = run(
        &["api", "GET", "/api/v1/fx/items"],
        env_for(&s, None),
        &store,
    )
    .await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(out.error()["code"], "unauthenticated");
    // A garbage body that is not a problem: exit 1.
    s.shutdown().await;
}

#[tokio::test]
async fn a_refused_connection_exits_1_with_a_network_error() {
    let store = MemoryStore::new();
    let env = wrapt_cli::Env::empty().with_var("WRAPT_URL", "http://127.0.0.1:1");
    for args in [
        &["whoami"][..],
        &["api", "GET", "/x"][..],
        &["tools", "list"][..],
    ] {
        let out = run(args, env.clone(), &store).await;
        assert_eq!(out.code, 1, "{args:?}: {out:?}");
        let e = out.error();
        assert_eq!(e["code"], "network_error");
        assert_eq!(e["retryable"], true);
        assert!(e["message"].as_str().is_some());
    }
}

#[tokio::test]
async fn the_mcp_path_exits_3_without_a_token_and_with_a_revoked_one() {
    let s = TestServer::start().await;
    let store = MemoryStore::new();
    let out = run(&["whoami"], env_for(&s, None), &store).await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(out.error()["code"], "unauthenticated");

    let pat = s.pat(None).await;
    let out = run(&["whoami"], env_for(&s, Some(&pat.token)), &store).await;
    assert_eq!(out.code, 0, "{out:?}");
    s.revoke(&pat).await;
    let out = run(&["whoami"], env_for(&s, Some(&pat.token)), &store).await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(out.error()["code"], "unauthenticated");
    for args in [&["tools", "list"][..], &["get", "WG-1"][..]] {
        let out = run(args, env_for(&s, Some(&pat.token)), &store).await;
        assert_eq!(out.code, 3, "{args:?}: {out:?}");
    }
    s.shutdown().await;
}

#[tokio::test]
async fn the_mcp_path_exits_7_past_the_token_bucket() {
    let s = TestServer::start_with(Options {
        token_quota: Some(RateQuota::new(1, 3600, 1)),
    })
    .await;
    let pat = s.pat(None).await;
    let store = MemoryStore::new();
    let first = run(&["whoami"], env_for(&s, Some(&pat.token)), &store).await;
    assert_eq!(first.code, 0, "{first:?}");
    let second = run(&["whoami"], env_for(&s, Some(&pat.token)), &store).await;
    assert_eq!(second.code, 7, "{second:?}");
    assert_eq!(second.error()["code"], "rate_limited");
    // The same bucket through REST.
    let third = run(
        &["api", "GET", "/api/v1/fx/items"],
        env_for(&s, Some(&pat.token)),
        &store,
    )
    .await;
    assert_eq!(third.code, 7, "{third:?}");
    s.shutdown().await;
}

#[tokio::test]
async fn a_tool_error_is_mapped_by_its_code() {
    let s = TestServer::start().await;
    let pat = s.pat(None).await;
    let store = MemoryStore::new();
    for (tool, exit, code) in [
        ("tasks.fixture_deny", 5, "forbidden"),
        ("tasks.fixture_conflict", 6, "conflict"),
        ("tasks.fixture_missing", 4, "not_found"),
        ("tasks.fixture_throttled", 7, "rate_limited"),
        ("tasks.fixture_internal", 1, "internal"),
    ] {
        // Doc form and wire form behave the same.
        for name in [tool.to_owned(), tool.replace('.', "_")] {
            let out = run(
                &["tools", "call", &name],
                env_for(&s, Some(&pat.token)),
                &store,
            )
            .await;
            assert_eq!(out.code, exit, "{name}: {out:?}");
            assert!(out.stdout.is_empty(), "{out:?}");
            let e = out.error();
            assert_eq!(e["code"], code, "{out:?}");
            assert!(
                e["message"].is_string() && e["retryable"].is_boolean() && e.get("hint").is_some()
            );
        }
    }

    // An invalid argument is a validation error: exit 2.
    let out = run(
        &["tools", "call", "wrapt.get", "--args", r#"{"refs": []}"#],
        env_for(&s, Some(&pat.token)),
        &store,
    )
    .await;
    assert_eq!(out.code, 2, "{out:?}");
    assert_eq!(out.error()["code"], "validation_failed");

    // An unknown tool is a JSON-RPC error: exit 1.
    let out = run(
        &["tools", "call", "nothing.here"],
        env_for(&s, Some(&pat.token)),
        &store,
    )
    .await;
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.error()["message"]
            .as_str()
            .unwrap()
            .contains("unknown tool")
    );
    s.shutdown().await;
}
