//! The assistant on Home reads tasks (ADR-0129), also when Tasks is a program of its own: a tool of
//! our own plugin is offered like one of the server. The provider is a fake Messages API.
//! `plugins/ask_plugin_tool.rs` has the other side, somebody else's plugin.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

use crate::support::integrations::Api;
use crate::support::realtime::app_on;
use crate::tasks_form::{self, Tasks};

/// The model looks for tasks first and then answers.
struct Model(AtomicUsize);

impl Respond for Model {
    fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
        let (stop, content) = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            let call = json!({"type": "tool_use", "id": "toolu_1", "name": "tasks_search",
                "input": {"text": "login"}});
            ("tool_use", call)
        } else {
            let text = json!({"type": "text", "text": "One task is open: [[T-1]]."});
            ("end_turn", text)
        };
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_fictional", "type": "message", "role": "assistant",
            "model": "claude-opus-5-5", "content": [content], "stop_reason": stop,
            "stop_sequence": null, "usage": {"input_tokens": 12, "output_tokens": 4}}))
    }
}

#[tokio::test]
async fn the_assistant_is_offered_the_read_tools_of_tasks_and_answers_from_them() {
    let provider = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(Model(AtomicUsize::new(0)))
        .mount(&provider)
        .await;
    let uri = provider.uri();
    let settings = [
        ("WRAPT__AI__ANTHROPIC__API_KEY", "sk-ant-test-fake-0000"),
        ("WRAPT__AI__ANTHROPIC__BASE_URL", uri.as_str()),
    ];
    let t = app_on(tasks_form::database().await, &settings).await;
    let _tasks = Tasks::start(&t).await;
    let api = Api::from_app(t).await;
    let maya = Some(&api.maya);
    let wish = json!({"title": "Fix the login page"});
    let (status, _, task) = api.call(maya, "POST", "/api/v1/tasks", Some(&wish)).await;
    assert_eq!((status, &task["key"]), (201, &json!("T-1")), "{task}");

    let wish = json!({"question": "What is open about the login?", "project": "default"});
    let (status, _, ask) = api.call(maya, "POST", "/api/v1/asks", Some(&wish)).await;
    assert_eq!(status, 202, "{ask}");
    let at = format!("/api/v1/asks/{}", ask["id"].as_str().unwrap());
    let mut done = Value::Null;
    for _ in 0..600 {
        (_, _, done) = api.call(maya, "GET", &at, None).await;
        if done["state"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(done["state"], "answered", "{done}");

    let asked = provider.received_requests().await.unwrap();
    let asked: Vec<Value> = asked.iter().map(|r| r.body_json().unwrap()).collect();
    assert_eq!(asked.len(), 2, "{asked:?}");
    let offered: Vec<&str> = asked[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for read in ["tasks_search", "tasks_get", "tasks_branch_name"] {
        assert!(offered.contains(&read), "{read}: {offered:?}");
    }
    for write in ["tasks_create", "tasks_update", "tasks_link"] {
        assert!(!offered.contains(&write), "{write}: {offered:?}");
    }
    // The model gets the answer as of any tool of the server, marked once as the words of others,
    // and the task is one of the sources.
    let heard = asked[1]["messages"].as_array().unwrap().last().unwrap();
    let heard = heard["content"][0]["content"].to_string();
    assert!(heard.contains("Fix the login page"), "{heard}");
    assert_eq!(heard.matches("untrusted").count(), 1, "{heard}");
    assert!(done.to_string().contains("T-1"), "{done}");
}
