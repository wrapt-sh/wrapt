//! `WRAPT_SANDBOX` (written by threadd next to `WRAPT_TOKEN`) is sent as `X-Workplace-Sandbox`
//! on every request: the core's sandbox listener requires it for agent tokens (F2-6).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use support::tools::ToolServer;

#[tokio::test]
async fn the_sandbox_header_is_sent_on_mcp_and_rest_requests_when_the_variable_is_set() {
    let s = ToolServer::start().await;
    s.raw(200, b"{}");
    s.raw(200, b"{}");
    let vars = [("WRAPT_SANDBOX", "th-12")];
    // A REST call (`api`) and an export download (`get_bytes`).
    let out = s
        .input_with(&["api", "GET", "/api/v1/fx/echo"], "", &vars)
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = s.input_with(&["notes", "export", "N-7"], "", &vars).await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    assert_eq!(seen.len(), 2);
    for req in &seen {
        assert_eq!(
            req.headers["x-workplace-sandbox"], "th-12",
            "{}",
            req.target
        );
        assert_eq!(req.headers["authorization"], "Bearer hrn_pat_fictional");
    }
    // An MCP call.
    s.result(&serde_json::json!({}));
    let _ = s.input_with(&["whoami"], "", &vars).await;
    let last = s.seen().last().unwrap().clone();
    assert_eq!(last.target, "/mcp");
    assert_eq!(last.headers["x-workplace-sandbox"], "th-12");
}

#[tokio::test]
async fn no_sandbox_header_without_the_variable() {
    let s = ToolServer::start().await;
    s.raw(200, b"{}");
    let out = s.run(&["api", "GET", "/api/v1/fx/echo"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!s.seen()[0].headers.contains_key("x-workplace-sandbox"));
}
