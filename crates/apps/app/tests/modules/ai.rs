//! SV5 G6: AI registrations, disabled mode, and agent search through the real composition.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fixture;
use crate::support;

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::mcp;
use support::{
    MAYA, TestApp, app_with, body_json, config, http_app, load_fixture_people, send, session_cx,
};
use tracing::instrument::WithSubscriber;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_ai_api::{AiError, CallInput, RouteSpec};
use wrapt_app::{BuildError, Overrides, ProcessRole, build_with};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_core::{Actor, Ctx};
use wrapt_db::Tx;
use wrapt_egress_api::internal::{EgressDenial, SandboxEgress};
use wrapt_egress_api::{
    DirectoryError, EffectivePolicy, EgressDirectory, GlobalLists, PolicyInputs,
};
use wrapt_files::testing::MemoryStore;
use wrapt_files::{FilesConfig, ObjectStore};
use wrapt_identity::{Binding, NewAgentGrant};
use wrapt_testkit::{TestDb, manual_clock};

const KEY: &str = "sk-ant-test-fake-0000";
const KEY_ENV: &str = "WRAPT__AI__ANTHROPIC__API_KEY";
const HOST: &str = "localhost:5173";
const SANDBOX: &str = "sb-ai-fictional";

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Logs {
    fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync + use<> {
        let logs = self.clone();
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || logs.clone())
            .finish()
    }
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[tokio::test]
async fn ai_service_migrator_and_admin_overrides_are_registered() {
    let t = app_with(vec![]).await;
    assert!(
        t.app
            .services
            .iter()
            .any(|s| s.id == "ai" && s.schema == wrapt_ai::SCHEMA)
    );
    assert!(!t.app.module_ids().contains(&"ai"));
    assert!(
        t.app
            .plan
            .specs()
            .iter()
            .any(|m| m.schema() == &wrapt_ai::SCHEMA)
    );
    let setting = t
        .app
        .platform
        .settings
        .registry()
        .get("ai.route_overrides")
        .unwrap();
    assert_eq!(setting.owner(), "ai");
    assert!(setting.admin_only());
    assert_eq!(
        t.app.platform.settings.get(&wrapt_ai::ROUTE_OVERRIDES),
        Default::default()
    );
}

static INVALID: RouteSpec = RouteSpec {
    max_tokens: 0,
    ..fixture::ROUTE
};

#[tokio::test]
async fn ai_route_problems_name_the_route_and_use_the_current_origin_even_without_a_key() {
    let test = TestDb::new().await.unwrap();
    let err = build_with(
        config(&test, &[]),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            extra: vec![Box::new(|app| {
                app.service("wrong", support::WIDGETS)
                    .migrations(wrapt_fixture_widgets::migrator_spec())
                    .ai_route(&INVALID, fixture::PROMPTS)
                    .ai_route(&fixture::ROUTE, fixture::PROMPTS);
            })],
            ..Overrides::default()
        },
    )
    .await
    .unwrap_err();
    let BuildError::Registration { problems } = err else {
        panic!("wrong build error");
    };
    for expected in ["max_tokens", "registration origin", "duplicate route"] {
        assert!(
            problems
                .iter()
                .any(|p| p.contains("smoke.text") && p.contains(expected)),
            "{problems:?}"
        );
    }
}

#[tokio::test]
async fn absent_empty_and_blank_keys_disable_ai_and_omit_internet_search() {
    for key in [None, Some(""), Some("   ")] {
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let pairs: Vec<_> = key.map(|k| (KEY_ENV, k)).into_iter().collect();
        let cfg = config(&test, &pairs);
        let t = support::build_on(test, cfg, ProcessRole::Server, vec![]).await;
        let cx = Ctx::system("test.ai", t.clock.clone());
        assert_eq!(
            t.app
                .platform
                .ai
                .service()
                .call(
                    &cx,
                    &wrapt_ai::web_search::WEB_SEARCH_ROUTE,
                    CallInput::default()
                )
                .await
                .unwrap_err(),
            AiError::NotConfigured
        );
        assert_eq!(
            t.app
                .platform
                .ai
                .web_search()
                .search(&cx, "fictional docs", 1)
                .await
                .unwrap_err(),
            AiError::NotConfigured
        );
        load_fixture_people(&t).await;
        let http = http_app(&t);
        let token = mcp::pat(&t, MAYA).await;
        let body = body_json(send(&http, mcp::list(HOST, Some(&token)), None).await).await;
        assert!(!mcp::tool_names(&body).contains(&"internet_search".to_owned()));
    }
}

struct Directory;
#[async_trait]
impl EgressDirectory for Directory {
    async fn sandboxes(&self, _: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError> {
        Ok(vec![])
    }
    async fn policy_for_subject(
        &self,
        _: &Ctx,
        subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError> {
        let lists = GlobalLists::parse("", "", "").unwrap();
        Ok((subject == "TH-1").then(|| EffectivePolicy::compute(&lists, &PolicyInputs::default())))
    }
    async fn record_denials(&self, _: &Ctx, _: &[EgressDenial]) -> Result<(), DirectoryError> {
        Ok(())
    }
}

async fn setup(server: &MockServer, store: Arc<MemoryStore>) -> TestApp {
    let mut files = FilesConfig::new("ai-fictional");
    files.create_buckets = true;
    setup_with(server, Some((store, files)), None).await
}

async fn setup_with(
    server: &MockServer,
    files: Option<(Arc<dyn ObjectStore>, FilesConfig)>,
    search_backend: Option<Arc<dyn wrapt_mcp::SearchBackend>>,
) -> TestApp {
    let test = TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let cfg = config(
        &test,
        &[
            (KEY_ENV, KEY),
            ("WRAPT__AI__ANTHROPIC__BASE_URL", &server.uri()),
            ("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081"),
        ],
    );
    let clock: Arc<ManualClock> = manual_clock();
    let app = build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(clock.clone()),
            files,
            search_backend,
            extra: vec![Box::new(|app| {
                app.egress_directory(Arc::new(Directory));
                fixture::register(app);
            })],
            ..Overrides::default()
        },
    )
    .await
    .unwrap();
    TestApp { test, app, clock }
}

async fn agent(t: &TestApp) -> (String, Actor) {
    let cx = session_cx(t, MAYA, wrapt_core::principal::Role::Admin, 60);
    let expires_at = wrapt_core::Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    );
    let mut tx = Tx::begin(&t.app.platform.db, wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    let grant = t
        .app
        .platform
        .identity
        .agent_grants()
        .issue(
            &mut tx,
            &cx,
            NewAgentGrant {
                tools: None,
                on_behalf_of: MAYA,
                subject: "TH-1".parse().unwrap(),
                scopes: vec!["internet:read".parse().unwrap()],
                data_classes: vec![],
                resource_limit: None,
                toolsets: vec!["internet".into()],
                policies: json!({"*":{"mode":"review"}}),
                binding: Binding::Sandbox,
                sandbox_id: Some(SANDBOX.into()),
                expires_at,
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let system = Ctx::system("test.ai", t.clock.clone());
    let token = t
        .app
        .platform
        .identity
        .agent_grants()
        .mint_token(&system, grant.id)
        .await
        .unwrap();
    let actor = grant.actor();
    (token.token, actor)
}

fn search_response() -> Value {
    json!({"id":"msg_fictional", "type":"message", "role":"assistant", "model":"claude-opus-5-5",
        "content":[{"type":"web_search_tool_result", "tool_use_id":"srv_1", "content":[
            {"type":"web_search_result", "title":"Fictional docs", "url":"https://docs.example/guide", "encrypted_content":"fictional", "page_age":"1 day ago"}]},
            {"type":"text", "text":"Fictional documentation.", "citations":[{"type":"web_search_result_location", "url":"https://docs.example/guide", "cited_text":"Fictional docs"}]}],
        "stop_reason":"end_turn", "usage":{"input_tokens":12,"output_tokens":8,"server_tool_use":{"web_search_requests":1}}})
}

#[tokio::test]
async fn agent_search_uses_ai_route_records_the_agent_and_stores_bodies_without_secrets() {
    let logs = Logs::default();
    async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(search_response()))
            .expect(1)
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::new());
        let t = setup(&server, store.clone()).await;
        load_fixture_people(&t).await;
        let (token, expected_actor) = agent(&t).await;
        let request = mcp::request(
            "localhost:8081",
            Some(&token),
            Some(SANDBOX),
            "tools/call",
            Some("internet_search"),
            json!({"name":"internet_search", "arguments":{"query":"fictional docs", "limit":1}}),
        );
        // The sandbox-bound token is only accepted by the sandbox listener.
        let sandbox_http = wrapt_app::http::sandbox_app(&t.app).unwrap();
        let body = body_json(send(&sandbox_http, request, None).await).await;
        assert_eq!(
            mcp::ok_content(&body)["results"][0]["url"],
            "https://docs.example/guide"
        );
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests[0].headers["user-agent"], "wrapt-ai");
        let request: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            request["tools"][0],
            json!({"type":"web_search_20250305", "name":"web_search", "max_uses":1})
        );
        assert!(!request.to_string().contains(KEY));
        let (id, route, actor, on_behalf_of, outcome, record): (
            uuid::Uuid,
            String,
            Value,
            uuid::Uuid,
            String,
            Value,
        ) = sqlx::query_as(
            "SELECT id, route, actor, on_behalf_of, outcome, to_jsonb(c) FROM ai.call c",
        )
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        assert_eq!(route, "ai.web_search");
        assert_eq!(outcome, "succeeded");
        let actor: Actor = serde_json::from_value(actor).unwrap();
        assert_eq!(actor, expected_actor);
        assert_eq!(on_behalf_of, MAYA.as_uuid());
        assert!(!record.to_string().contains("fictional docs"));
        assert!(!record.to_string().contains(KEY));
        let keys = store
            .list_keys("ai-fictional-llm-logs", "calls/")
            .await
            .unwrap();
        assert_eq!(
            keys,
            vec![format!(
                "calls/{}/{id}.json",
                t.clock.now().as_jiff().strftime("%Y/%m/%d")
            )]
        );
        let bytes = store.get_object("ai-fictional-llm-logs", &keys[0]).unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["ai_call_id"], id.to_string());
        assert_eq!(body["route"], "ai.web_search");
        assert_eq!(body["request"], request);
        assert!(body["response"]["Ok"]["content"].is_array());
        assert!(!String::from_utf8(bytes).unwrap().contains(KEY));
        assert_eq!(store.bucket_expiry_days("ai-fictional-llm-logs"), Some(30));
        assert_eq!(store.bucket_setup("ai-fictional-llm-logs"), None);
    }
    .with_subscriber(logs.subscriber())
    .await;
    assert!(!logs.text().contains(KEY));
}

#[tokio::test]
async fn runtime_route_overrides_are_read_from_the_platform_settings_handle() {
    let server = MockServer::start().await;
    let mut response = search_response();
    response["content"] = json!([{"type":"text", "text":"Hello."}]);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(&server)
        .await;
    let t = setup(&server, Arc::new(MemoryStore::new())).await;
    let cx = Ctx::system("test.ai", t.clock.clone());
    t.app
        .platform
        .settings
        .update(
            &cx,
            "ai.route_overrides",
            wrapt_settings::SettingPatch::Merge(json!({"smoke.text":{"disabled":true}})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        t.app
            .platform
            .ai
            .service()
            .call(&cx, &fixture::ROUTE, CallInput::default())
            .await
            .unwrap_err(),
        AiError::RouteDisabled
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    t.app
        .platform
        .settings
        .update(
            &cx,
            "ai.route_overrides",
            wrapt_settings::SettingPatch::Merge(
                json!({"smoke.text":{"disabled":false,"model":"claude-sonnet-5-5"}}),
            ),
            None,
        )
        .await
        .unwrap();
    let result = t
        .app
        .platform
        .ai
        .service()
        .call(&cx, &fixture::ROUTE, CallInput::default())
        .await
        .unwrap();
    assert_eq!(result.value, "Hello.");
    let request: Value =
        serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    assert_eq!(request["model"], "claude-sonnet-5-5");
}

#[tokio::test]
async fn disabled_startup_logs_once_without_values() {
    let logs = Logs::default();
    async {
        let t = app_with(vec![]).await;
        let cx = Ctx::system("test.ai", t.clock.clone());
        for _ in 0..2 {
            assert_eq!(
                t.app
                    .platform
                    .ai
                    .service()
                    .call(&cx, &fixture::ROUTE, CallInput::default())
                    .await
                    .unwrap_err(),
                AiError::NotConfigured
            );
        }
    }
    .with_subscriber(logs.subscriber())
    .await;
    let shown = logs.text();
    assert_eq!(shown.matches("AI is disabled:").count(), 1);
    assert!(!shown.contains(KEY));
}

struct SearchOverride;
#[async_trait]
impl wrapt_mcp::SearchBackend for SearchOverride {
    async fn search(
        &self,
        cx: &Ctx,
        _: &str,
        _: usize,
    ) -> Result<Vec<wrapt_mcp::SearchHit>, wrapt_mcp::SearchError> {
        assert!(matches!(cx.actor(), Actor::Agent { .. }));
        Ok(vec![wrapt_mcp::SearchHit {
            title: "Override result".into(),
            url: "https://docs.example/override".into(),
            snippet: String::new(),
            age: None,
        }])
    }
}

#[tokio::test]
async fn an_explicit_search_backend_wins_over_the_configured_ai_adapter() {
    let server = MockServer::start().await;
    let t = setup_with(&server, None, Some(Arc::new(SearchOverride))).await;
    load_fixture_people(&t).await;
    let (token, _) = agent(&t).await;
    let http = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let body = body_json(
        send(
            &http,
            mcp::request(
                "localhost:8081",
                Some(&token),
                Some(SANDBOX),
                "tools/call",
                Some("internet_search"),
                json!({"name":"internet_search", "arguments":{"query":"fictional docs"}}),
            ),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(
        mcp::ok_content(&body)["results"][0]["url"],
        "https://docs.example/override"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

fn failing_store(server: &MockServer) -> Arc<dyn ObjectStore> {
    let cfg = serde_json::from_value(json!({"endpoint":server.uri(), "region":"garage", "access_key_id":"fictional-access", "secret_access_key":"fictional-secret", "operation_timeout_s":1})).unwrap();
    Arc::new(wrapt_files::S3Store::new(&cfg))
}

#[tokio::test]
async fn body_storage_failures_never_fail_startup_or_calls_or_log_content_or_keys() {
    for create_buckets in [false, true] {
        let logs = Logs::default();
        async {
            let server = MockServer::start().await;
            let mut response = search_response();
            response["content"] = json!([{"type":"text", "text":"PRIVATE_BODY_canary"}]);
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(ResponseTemplate::new(200).set_body_json(response))
                .expect(1)
                .mount(&server)
                .await;
            // Both HeadBucket (setup) and PutObject (per-call storage) fail locally.
            let storage = Mock::given(method(if create_buckets { "HEAD" } else { "PUT" }));
            let storage = if create_buckets {
                storage.and(path_regex("llm-logs"))
            } else {
                storage
            };
            storage
                .respond_with(ResponseTemplate::new(403))
                .expect(1)
                .mount(&server)
                .await;
            if create_buckets {
                // The analytics archive buckets (DT3a) are set up on the same store and fail the same way.
                Mock::given(method("HEAD"))
                    .respond_with(ResponseTemplate::new(403))
                    .mount(&server)
                    .await;
            }
            let mut files = FilesConfig::new("PRIVATE_KEY_canary");
            files.create_buckets = create_buckets;
            let t = setup_with(&server, Some((failing_store(&server), files)), None).await;
            let cx = Ctx::system("test.ai", t.clock.clone());
            let result = t
                .app
                .platform
                .ai
                .service()
                .call(&cx, &fixture::ROUTE, CallInput::default())
                .await
                .unwrap();
            assert_eq!(result.value, "PRIVATE_BODY_canary");
            let outcome: String = sqlx::query_scalar("SELECT outcome FROM ai.call")
                .fetch_one(t.test.admin())
                .await
                .unwrap();
            assert_eq!(outcome, "succeeded");
        }
        .with_subscriber(logs.subscriber())
        .await;
        let shown = logs.text();
        for private in [
            KEY,
            "PRIVATE_BODY_canary",
            "PRIVATE_KEY_canary",
            "fictional-secret",
        ] {
            assert!(!shown.contains(private));
        }
        assert!(shown.contains(if create_buckets {
            "AI log bucket could not be set up"
        } else {
            "AI body storage failed"
        }));
    }
}

#[tokio::test]
async fn without_a_files_store_calls_succeed_and_startup_logs_the_missing_bodies_once() {
    let logs = Logs::default();
    async {
        let server = MockServer::start().await;
        let mut response = search_response();
        response["content"] = json!([{"type":"text", "text":"Hello."}]);
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .expect(2)
            .mount(&server)
            .await;
        let t = setup_with(&server, None, None).await;
        let cx = Ctx::system("test.ai", t.clock.clone());
        for _ in 0..2 {
            assert_eq!(
                t.app
                    .platform
                    .ai
                    .service()
                    .call(&cx, &fixture::ROUTE, CallInput::default())
                    .await
                    .unwrap()
                    .value,
                "Hello."
            );
        }
        assert!(!t.app.platform.files.store.is_available());
    }
    .with_subscriber(logs.subscriber())
    .await;
    assert_eq!(logs.text().matches("AI bodies are not kept:").count(), 1);
    assert!(!logs.text().contains(KEY));
}
