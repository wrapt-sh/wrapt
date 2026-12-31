//! Home's Ask and a service plugin's proxied tool (HL2, ADR-0129 decision 3), through the assembled
//! app: the plugin `acme-sync` is installed against a fake service (the rig of
//! `plugin_service_proxy.rs`) and the provider is a fake Anthropic server. The plugin's read tool is
//! listed for a personal access token, but an Ask turn is neither offered it nor can call it, and
//! the plugin's service receives nothing. Needs `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::plugin_service_proxy::{mcp_list, world_with_settings};
use crate::support;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::mcp::pat;
use support::{APP_ORIGIN, TOM, body_json, get_with, send, sign_in};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

/// The fake Messages API: a call to the plugin's tool first, then an answer.
struct Provider(std::sync::atomic::AtomicUsize);

impl Respond for Provider {
    fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
        let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (stop, content) = if n == 0 {
            (
                "tool_use",
                json!([{"type": "tool_use", "id": "toolu_plugin", "name": "acme-sync_look",
                    "input": {"q": "x"}}]),
            )
        } else {
            ("end_turn", json!([{"type": "text", "text": "Done."}]))
        };
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_fictional", "type": "message", "role": "assistant",
            "model": "claude-opus-5-5", "content": content, "stop_reason": stop,
            "stop_sequence": null, "usage": {"input_tokens": 12, "output_tokens": 4}}))
    }
}

#[tokio::test]
async fn a_service_plugins_read_tool_is_neither_offered_to_ask_nor_callable_by_it() {
    let provider = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(Provider(std::sync::atomic::AtomicUsize::new(0)))
        .mount(&provider)
        .await;
    let uri = provider.uri();
    let w = world_with_settings(
        "/mcp",
        json!({
            "scopes": ["threads:read"],
            "data_classes": [],
            "mcp_tools": [{"name": "acme-sync.look", "access": "read"}],
        }),
        &[
            ("WRAPT__AI__ANTHROPIC__API_KEY", "sk-ant-test-fake-0000"),
            ("WRAPT__AI__ANTHROPIC__BASE_URL", uri.as_str()),
        ],
    )
    .await;

    // The plugin tool exists: a member's personal access token lists it.
    let token = pat(&w.t, TOM).await;
    let names = mcp_list(&w, &token).await;
    assert!(names.contains(&"acme-sync_look".to_owned()), "{names:?}");
    w.svc.clear();

    // Tom asks; the model asks for the plugin tool.
    let cookie = sign_in(&w.app, TOM).await;
    let csrf = support::authenticate(&w.t, &cookie)
        .await
        .csrf_token
        .unwrap();
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/asks")
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("x-csrf-token", &csrf)
        .header("idempotency-key", uuid::Uuid::now_v7().simple().to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"question": "Look it up with the plugin.", "project": "default"}).to_string(),
        ))
        .unwrap();
    let res = send(&w.app, request, None).await;
    assert_eq!(res.status(), 202);
    let ask = body_json(res).await;
    let id = ask["id"].as_str().unwrap().to_owned();
    let mut done = Value::Null;
    for _ in 0..600 {
        done = body_json(
            send(
                &w.app,
                get_with(&format!("/api/v1/asks/{id}"), &cookie),
                None,
            )
            .await,
        )
        .await;
        if done["state"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(done["state"], "answered", "{done}");

    let requests: Vec<Value> = provider
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let offered: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(offered.contains(&"threads_search"), "{offered:?}");
    assert_eq!(
        offered.contains(&"tasks_search"),
        cfg!(feature = "bundled-plugins"),
        "{offered:?}"
    );
    assert!(
        !offered.iter().any(|n| n.starts_with("acme-sync")),
        "{offered:?}"
    );
    // The call was refused by the toolbelt: the plugin's service saw nothing.
    let result = requests[1]["messages"]
        .as_array()
        .and_then(|m| m.last())
        .and_then(|m| m["content"].as_array())
        .and_then(|b| b.iter().find(|b| b["type"] == "tool_result"))
        .unwrap();
    assert_eq!(result["is_error"], true, "{result}");
    assert!(w.svc.tool_calls().is_empty(), "{:?}", w.svc.tool_calls());
}
