#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use http::HeaderMap;
use pipeline_support::*;
use serde_json::{Value, json};
use std::sync::Arc;
use wrapt_ai::{
    Ai, AiConfig, NoopBodySink, OverrideSource, Registry,
    metrics::Metrics,
    testing::ScriptedResponse,
    web_search::{PROMPTS, WEB_SEARCH_ROUTE},
};
use wrapt_ai_api::{AiError, WebSearch};
use wrapt_core::{
    Ctx,
    actor::{Actor, AgentInfo, AgentKind},
    id::{GrantId, UserId},
    principal::{Principal, PrincipalKind, Role},
};

fn agent() -> Ctx {
    let user = UserId::new();
    Ctx::builder(
        Actor::Agent {
            user_id: user,
            agent: AgentInfo {
                kind: AgentKind::Thread,
                reference: "TH-1".parse().unwrap(),
                grant_id: GrantId::new(),
                provider: "codex".into(),
            },
        },
        Principal::new(user, Role::Member, PrincipalKind::Agent),
        wrapt_testkit::manual_clock(),
    )
    .build()
    .unwrap()
}
fn ai(db: &wrapt_testkit::TestDb, p: Arc<dyn wrapt_ai::Provider>) -> Ai {
    let registry = Registry::build(
        [wrapt_ai::Registration {
            origin: "ai".into(),
            spec: &WEB_SEARCH_ROUTE,
            prompts: PROMPTS,
        }],
        &p.capabilities(),
    )
    .unwrap();
    Ai::new(
        p,
        registry,
        db.db().clone(),
        OverrideSource::default(),
        Arc::new(NoopBodySink),
        Arc::new(Metrics::default()),
        AiConfig::default(),
    )
}
fn hits() -> Value {
    json!([{"type":"web_search_tool_result","tool_use_id":"s1","content":[{"type":"web_search_result","url":"https://first.example/","title":"First","encrypted_content":"opaque","page_age":"2 days"},{"type":"web_search_result","url":"https://second.example/","title":"Second","encrypted_content":"opaque"},{"type":"web_search_result","url":"https://third.example/","title":"Third","encrypted_content":"opaque"}]}, {"type":"text","text":"Sample","citations":[{"type":"web_search_result_location","url":"https://second.example/","cited_text":"Second snippet"},{"type":"web_search_result_location","url":"https://first.example/","cited_text":"First snippet"},{"type":"web_search_result_location","url":"https://first.example/","cited_text":"Later citation"}]}])
}
fn reply(stop: &str, content: Value) -> ScriptedResponse {
    let mut m = wire::message(stop);
    m["content"] = content;
    ScriptedResponse::json(200, HeaderMap::new(), m)
}
#[tokio::test]
async fn results_are_ordered_limited_cited_and_attributed_to_agent() {
    let db = database().await;
    let p = fake(vec![reply("end_turn", hits()), reply("end_turn", hits())]);
    let ai = ai(&db, p.clone());
    let cx = agent();
    let found = ai.search(&cx, "fictional query", 2).await.unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].title, "First");
    assert_eq!(found[0].snippet, "First snippet");
    assert_eq!(found[0].age.as_deref(), Some("2 days"));
    assert_eq!(found[1].snippet, "Second snippet");
    let all = ai.search(&cx, "fictional query", 20).await.unwrap();
    assert_eq!(all[2].snippet, "");
    let sent = p.requests();
    assert_eq!(
        sent[0]["tools"],
        json!([{"type":"web_search_20250305","name":"web_search","max_uses":1}])
    );
    assert!(sent[0]["messages"].to_string().contains("fictional query"));
    let rows = rows(&db).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["actor"], serde_json::to_value(cx.actor()).unwrap());
    assert_eq!(rows[0]["route"], "ai.web_search");
    assert_eq!(rows[0]["web_search_requests"], 1);
    db.close().await.unwrap();
}
#[tokio::test]
async fn search_errors_and_missing_tool_results_never_return_provider_text() {
    let db = database().await;
    let p = fake(vec![
        reply(
            "end_turn",
            json!([{"type":"web_search_tool_result","tool_use_id":"s1","content":{"type":"web_search_tool_result_error","error_code":"unavailable"}},{"type":"text","text":"PROVIDER_TEXT_CANARY"}]),
        ),
        answer("end_turn", "PROVIDER_TEXT_CANARY"),
    ]);
    let ai = ai(&db, p);
    for _ in 0..2 {
        let error = ai.search(&agent(), "query", 3).await.unwrap_err();
        assert!(matches!(
            error,
            AiError::Unavailable | AiError::InvalidRequest
        ));
        assert!(!format!("{error:?}").contains("PROVIDER_TEXT_CANARY"));
    }
    db.close().await.unwrap();
}
#[tokio::test]
async fn pause_turn_echoes_unchanged_and_keeps_search_hits_from_earlier_turn() {
    let db = database().await;
    let raw = hits();
    let p = fake(vec![
        reply("pause_turn", raw.clone()),
        answer("end_turn", "done"),
    ]);
    let ai = ai(&db, p.clone());
    assert_eq!(ai.search(&agent(), "query", 3).await.unwrap().len(), 3);
    assert_eq!(p.requests()[1]["messages"][1]["content"], raw);
    assert_eq!(rows(&db).await.len(), 2);
    db.close().await.unwrap();
}

#[tokio::test]
async fn direct_search_http_shape_uses_pinned_server_tool() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let db = database().await;
    let server = MockServer::start().await;
    let mut message = wire::message("end_turn");
    message["content"] = hits();
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(message))
        .mount(&server)
        .await;
    let ai = ai(&db, Arc::new(wire::provider(&server.uri())));
    assert_eq!(
        ai.search(&agent(), "fictional query", 1)
            .await
            .unwrap()
            .len(),
        1
    );
    let request = server.received_requests().await.unwrap().pop().unwrap();
    let sent: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        sent["tools"],
        json!([{"type":"web_search_20250305","name":"web_search","max_uses":1}])
    );
    assert_eq!(request.headers.get("user-agent").unwrap(), "wrapt-ai");
    db.close().await.unwrap();
}
