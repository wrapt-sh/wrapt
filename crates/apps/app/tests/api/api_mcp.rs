//! The MCP gateway on the public listener of the assembled app (KR10b K9.1, D16): the three
//! platform tools and `search.query` (`tests/mcp_search.rs`), authentication, the host check,
//! the audit rows and the 60-second route timeout. In-process, plus one run over TCP. Needs `WRAPT_TEST_DATABASE_URL`.
//!
//! The jobs actor hook with a live agent grant (D18) is covered by `tests/actor.rs`
//! (`an_agent_actor_with_a_live_grant_runs_with_the_agent_principal_until_it_is_revoked` and
//! `a_job_for_an_agent_is_discarded_and_its_handler_never_runs`), through
//! `App::actor_guard()` of the assembled app.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use axum::http::{StatusCode, header};
use serde_json::{Value, json};
use support::build::of_this_build;
use support::mcp::{self, audit_rows, call, list, ok_content, pat, tool_names};
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, app_with, authenticate, body_json, body_text, http_app,
    load_fixture_people, send, serve_tcp, sign_in,
};
use tokio::sync::Notify;
use wrapt_app::{AppBuilder, BuildError, Overrides, ProcessRole, build_with};
use wrapt_core::principal::DataClass;
use wrapt_http::HttpApp;
use wrapt_mcp_api::{Access, ToolOutput, ToolSpec, Toolset};

/// A `Host` the public listener accepts: the authority of the app origin.
const HOST: &str = "localhost:5173";

async fn setup_with(extra: Vec<support::Adapter>) -> (TestApp, HttpApp) {
    let t = app_with(extra).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    (t, app)
}

async fn setup() -> (TestApp, HttpApp) {
    setup_with(vec![]).await
}

#[tokio::test]
async fn a_pat_lists_the_core_internet_loops_mcp2_and_threads_tools() {
    let (t, app) = setup().await;
    let token = pat(&t, MAYA).await;
    let res = send(&app, list(HOST, Some(&token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(
        tool_names(&body),
        of_this_build(&[
            // The A/B tests module's tools (DT10 D19): five reads and three writes.
            "ab_get_experiment",
            "ab_get_flags",
            "ab_get_results",
            "ab_plan_sample",
            "ab_propose_change",
            "ab_propose_experiment",
            "ab_search_experiments",
            "ab_submit_review",
            "boards_add_items",
            "boards_arrange_items",
            "boards_create_board",
            "boards_find",
            "boards_fit_frame",
            "boards_get",
            "boards_list",
            "boards_place_item",
            "boards_read_items",
            "boards_revert_edit",
            "boards_update_items",
            "campaigns_add_task",
            "campaigns_create",
            "campaigns_create_link",
            "campaigns_get",
            "campaigns_import_attendees",
            "campaigns_launch",
            "campaigns_leads",
            "campaigns_link_lead",
            "campaigns_list",
            "campaigns_log_feedback",
            "campaigns_partners",
            "campaigns_performance",
            "campaigns_propose_access",
            "campaigns_record_readout",
            "campaigns_record_spend",
            "campaigns_spend",
            "campaigns_stop",
            "campaigns_unlink_lead",
            "campaigns_update",
            "campaigns_upsert_partner",
            "comments_create",
            "comments_list",
            "crm_acknowledge_signal",
            "crm_add_contact",
            "crm_get_company",
            "crm_propose_field",
            "crm_propose_merge",
            "crm_search",
            "crm_set_next_action",
            "crm_timeline",
            "crm_update_stage",
            "crm_upsert_company",
            "inbox_list",
            "inbox_notify",
            "inbox_resolve",
            "internet_fetch",
            "links_list",
            // The Loops module's tools (AG7 §5.7): four reads and four writes.
            "loops_create",
            "loops_get",
            "loops_get_run",
            "loops_list",
            "loops_list_runs",
            "loops_report_run",
            "loops_run",
            "loops_update",
            "meetings_add_draft",
            "meetings_get",
            "meetings_get_transcript",
            "meetings_list",
            "meetings_list_action_items",
            "meetings_list_decisions",
            "meetings_search",
            "meetings_set_recording",
            "meetings_share",
            "notes_attach",
            "notes_create",
            "notes_edit",
            "notes_get",
            "notes_list",
            "notes_revert_edit",
            "notes_search",
            // The Outreach tools (ML1b T4): the draft tool and the list of one's own drafts.
            "outreach_draft",
            "outreach_drafts",
            // The plugins list (PL1b A3): the installed plugins and their state.
            "plugins_list",
            // The product analytics tools (DT4b B5, DT6b I1): eight reads and two writes.
            "product_account_usage",
            "product_create_annotation",
            "product_describe",
            "product_funnel",
            "product_impact",
            "product_propose_event",
            "product_query",
            "product_query_metric",
            "product_retention",
            "product_user_activity",
            // The Revenue tools (DT7c J1): six reads and one proposal.
            "revenue_get_cashflow",
            "revenue_get_cohorts",
            "revenue_get_customer",
            "revenue_get_summary",
            "revenue_list_movements",
            "revenue_propose_change",
            "revenue_search_customers",
            "review_feedback",
            "review_get",
            "review_propose",
            "search_query",
            "tasks_branch_name",
            "tasks_create",
            "tasks_edit_description",
            "tasks_get",
            "tasks_link",
            "tasks_search",
            "tasks_update",
            "threads_add_context",
            "threads_get",
            "threads_get_context",
            "threads_link_pr",
            "threads_post_message",
            "threads_request_approval",
            "threads_search",
            // The web analytics tools (DT5b B9): seven reads and the goal and event writes.
            "web_attribution",
            "web_company_visits",
            "web_define_event",
            "web_define_goal",
            "web_describe",
            "web_funnel",
            "web_query",
            "web_realtime",
            "web_visitor_journey",
            "wrapt_get",
            "wrapt_whoami",
        ])
    );
}

#[tokio::test]
async fn whoami_returns_maya_for_her_pat() {
    let (t, app) = setup().await;
    let token = pat(&t, MAYA).await;
    let res = send(
        &app,
        call(HOST, Some(&token), "wrapt_whoami", json!({})),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    let me = ok_content(&body);
    assert_eq!(me["user"]["handle"], "@maya");
    assert_eq!(me["user"]["display_name"], "Maya Lind");
    assert_eq!(me["user"]["role"], "admin");
    assert_eq!(me["kind"], "pat");
}

#[tokio::test]
async fn anonymous_is_401_with_www_authenticate() {
    let (_t, app) = setup().await;
    let res = send(&app, list(HOST, None), None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert!(res.headers().contains_key(header::WWW_AUTHENTICATE));
}

#[tokio::test]
async fn a_session_cookie_is_403() {
    let (t, app) = setup().await;
    let cookie = sign_in(&app, MAYA).await;
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    // CSRF-valid, so the refusal is the gateway's (sessions do not use /mcp), not the stack's.
    let mut req = list(HOST, None);
    req.headers_mut()
        .insert(header::COOKIE, cookie.parse().unwrap());
    req.headers_mut()
        .insert(header::ORIGIN, APP_ORIGIN.parse().unwrap());
    req.headers_mut()
        .insert("x-csrf-token", csrf.parse().unwrap());
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let text = body_text(res).await;
    assert!(
        !text.contains("CSRF"),
        "the refusal is not the CSRF check: {text}"
    );
}

#[tokio::test]
async fn a_host_outside_the_allowed_list_is_refused() {
    let (t, app) = setup().await;
    let token = pat(&t, MAYA).await;
    for host in ["evil.example", "localhost:5174", "localhost"] {
        let res = send(&app, list(host, Some(&token)), None).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{host}");
    }
    // The listener address and its loopback spellings are accepted.
    for host in ["localhost:5173", "localhost:8080", "127.0.0.1:8080"] {
        let res = send(&app, list(host, Some(&token)), None).await;
        assert_eq!(res.status(), StatusCode::OK, "{host}");
    }
}

#[tokio::test]
async fn every_call_writes_one_audit_row_with_the_encoding_of_the_design() {
    let (t, app) = setup().await;
    let token = pat(&t, MAYA).await;

    // A valid call.
    let res = send(
        &app,
        call(HOST, Some(&token), "wrapt_whoami", json!({})),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    // The digit-heavy hash case of the review: its SHA-256 holds a run of seven digits.
    let args = json!({"refs": ["T-1"]});
    let full = wrapt_mcp::audit::args_hash(&args);
    let res = send(&app, call(HOST, Some(&token), "wrapt_get", args), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    // Hostile argument names: an email, a URL, a long digit run and 100 keys.
    let mut hostile = serde_json::Map::new();
    hostile.insert("maya@fictional.example".to_owned(), json!(1));
    hostile.insert("https://fictional.example/x".to_owned(), json!(2));
    hostile.insert("k12345678901234".to_owned(), json!(3));
    for i in 0..100 {
        hostile.insert(format!("key_{i}"), json!(i));
    }
    let res = send(
        &app,
        call(HOST, Some(&token), "wrapt_whoami", Value::Object(hostile)),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);

    let rows = audit_rows(&t).await;
    assert_eq!(rows.len(), 3, "one row per call: {rows:#?}");
    for row in &rows {
        assert_eq!(row.action, "mcp.call");
        assert_eq!(row.actor_kind, "user");
        assert!(row.request_id.is_some());
        assert!(row.details["latency_ms"].is_u64());
        assert!(row.details["result_chars"].is_u64());
    }

    let valid = &rows[0];
    assert_eq!(valid.outcome, "success");
    assert_eq!(valid.details["tool"], "wrapt.whoami");
    assert_eq!(valid.details["arg_keys"], json!([]));
    assert_eq!(valid.details["other_keys"], 0);
    assert_eq!(valid.details["args_hash"].as_str().unwrap().len(), 32);

    let hashed = &rows[1];
    assert_eq!(hashed.details["tool"], "wrapt.get");
    assert_eq!(hashed.details["arg_keys"], json!(["refs"]));
    assert_eq!(hashed.details["args_hash"], full[..32]);
    assert!(
        !serde_json::to_string(&hashed.details)
            .unwrap()
            .contains(&full),
        "only the first 32 characters of the digest are kept"
    );

    let hostile = &rows[2];
    let keys = hostile.details["arg_keys"].as_array().unwrap();
    assert_eq!(keys.len(), 32, "at most 32 names are listed");
    assert_eq!(hostile.details["other_keys"], 103 - 32);
    let text = serde_json::to_string(&hostile.details).unwrap();
    for needle in ["@", "://", "12345678901234"] {
        assert!(!text.contains(needle), "{needle} in {text}");
    }
    // The failure is the arguments', recorded as a failed call, not a lost record.
    assert_eq!(hostile.outcome, "failed");
}

#[tokio::test]
async fn no_audit_draft_is_rejected_by_the_content_gate() {
    use std::sync::Mutex;
    use tracing_subscriber::layer::SubscriberExt as _;

    #[derive(Clone, Default)]
    struct Errors(Arc<Mutex<Vec<String>>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Errors {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() == tracing::Level::ERROR {
                let mut text = String::new();
                event.record(
                    &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                        text.push_str(&format!("{}={value:?} ", field.name()));
                    },
                );
                self.0.lock().unwrap().push(text);
            }
        }
    }
    let errors = Errors::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::Registry::default().with(errors.clone()),
    );

    let (t, app) = setup().await;
    let token = pat(&t, MAYA).await;
    for args in [
        json!({"refs": ["T-1"]}),
        json!({"refs": ["T-1234567"]}),
        json!({"maya@fictional.example": 1, "a1234567890": 2}),
    ] {
        send(&app, call(HOST, Some(&token), "wrapt_get", args), None).await;
    }
    let rows = audit_rows(&t).await;
    assert_eq!(rows.len(), 3);
    let logged = errors.0.lock().unwrap().clone();
    assert!(
        logged.iter().all(|l| !l.contains("audit record dropped")),
        "{logged:?}"
    );
}

/// A test-only read tool that waits for the test to release it.
fn gated_tool(started: Arc<Notify>, release: Arc<Notify>) -> ToolSpec {
    fn schema() -> schemars::Schema {
        schemars::json_schema!({"type": "object", "additionalProperties": false})
    }
    ToolSpec {
        name: "threads.slow_read",
        title: "Slow read",
        description: "slow keywords first. A fictional tool that waits for the test.",
        toolset: Toolset::Threads,
        access: Access::Read,
        scopes: &["threads:read"],
        data_classes: &[] as &[DataClass],
        external_channel: false,
        untrusted_output: false,
        input: schema,
        output: schema,
        always_load: true,
        expensive: false,
        run_scoped: false,
        handler: Arc::new(move |_call| {
            let (started, release) = (started.clone(), release.clone());
            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                Ok(ToolOutput::ok(json!({"done": true})))
            })
        }),
    }
}

#[tokio::test]
async fn a_tool_that_takes_twelve_seconds_completes_on_mcp() {
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let tool = gated_tool(started.clone(), release.clone());
    let (t, app) = setup_with(vec![Box::new(move |b: &mut AppBuilder| {
        b.mcp_tool(tool);
    })])
    .await;
    let token = pat(&t, MAYA).await;

    let request = tokio::spawn({
        let app = app.clone();
        async move {
            let res = send(
                &app,
                call(HOST, Some(&token), "threads_slow_read", json!({})),
                None,
            )
            .await;
            let status = res.status();
            (status, body_json(res).await)
        }
    });
    started.notified().await;
    // Twelve seconds pass in the handler: past the 10 s default, inside the route's 60 s. Time is
    // frozen only for the jump, so the database traffic around it runs in real time.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(12)).await;
    tokio::time::resume();
    release.notify_one();
    let (status, body) = request.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ok_content(&body)["done"], true);
}

#[tokio::test]
async fn a_bad_tool_is_a_build_error() {
    let t = wrapt_testkit::TestDb::new().await.unwrap();
    let config = support::config(&t, &[]);
    let tool = ToolSpec {
        name: "no_dot_in_this_name",
        ..gated_tool(Arc::new(Notify::new()), Arc::new(Notify::new()))
    };
    let result = build_with(
        config,
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&t).await),
            extra: vec![Box::new(move |b: &mut AppBuilder| {
                b.mcp_tool(tool);
            })],
            ..Overrides::default()
        },
    )
    .await;
    assert!(
        matches!(result, Err(BuildError::Mcp(_))),
        "{:?}",
        result.err()
    );
}

#[tokio::test]
async fn a_pat_calls_whoami_over_tcp() {
    let (t, app) = setup().await;
    let token = pat(&t, TOM).await;
    let (addr, stop, server) = serve_tcp(app).await;
    let mut headers = mcp::envelope_headers("tools/call", Some("wrapt_whoami"));
    headers.push(("Authorization".to_owned(), format!("Bearer {token}")));
    let headers: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let body = mcp::envelope_body(
        1,
        "tools/call",
        json!({"name": "wrapt_whoami", "arguments": {}}),
    );
    let res = support::raw_with_host(addr, HOST, "POST", "/mcp", &headers, &body).await;
    assert_eq!(res.status, 200, "{}", res.body);
    let json = res.json();
    assert_eq!(ok_content(&json)["user"]["handle"], "@tom");
    // A disallowed Host over the wire is refused too.
    let res = support::raw_with_host(addr, "evil.example", "POST", "/mcp", &headers, &body).await;
    assert_eq!(res.status, 403);
    // And a GET is a 405, not a stream.
    let res = support::raw_with_host(addr, HOST, "GET", "/mcp", &headers, "").await;
    assert_eq!(res.status, 405);
    stop.cancel();
    server.await.unwrap().unwrap();
}
