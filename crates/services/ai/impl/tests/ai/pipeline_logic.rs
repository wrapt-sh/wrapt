#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use pipeline_support::*;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use wrapt_ai::{
    Ai, AiConfig, OverrideSource, RouteOverride, RouteOverrides, body::NoopBodySink,
    metrics::Metrics,
};
use wrapt_ai_api::{AiError, AiService, Model, OnTruncated, Output, Retry};
use wrapt_core::principal::DataClass;

#[tokio::test]
async fn happy_text_records_every_column_and_provenance() {
    let db = database().await;
    let p = fake(vec![answer("end_turn", "Fictional answer")]);
    let (ai, route) = make(&db, p, g3::ROUTE);
    let cx = cx();
    let result = ai.call(&cx, route, input()).await.unwrap();
    assert_eq!(result.value, json!("Fictional answer"));
    assert_eq!(result.usage.input_tokens, 12);
    assert_eq!(result.usage.output_tokens, 4);
    assert_eq!(result.usage.cache_read_tokens, 6);
    assert_eq!(result.usage.cache_creation_tokens, 3);
    assert_eq!(result.usage.web_search_requests, 1);
    assert_eq!(result.provenance.model, "claude-opus-5-5");
    assert_eq!(result.provenance.prompt_id, "tasks.answer");
    assert_eq!(result.provenance.prompt_version, 1);
    assert_eq!(result.provenance.input_refs, vec!["N-7"]);
    assert_eq!(result.provenance.created_at, cx.now());
    let rows = rows(&db).await;
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    let expected = json!({"id":result.provenance.ai_call_id,"created_at":cx.now(),"finished_at":cx.now(),
        "route":"tasks.answer","prompt_id":"tasks.answer","prompt_version":1,"model":"claude-opus-5-5",
        "served_model":"claude-opus-5-5","provider":"fake","geo":"global","lane":"interactive","kind":"call",
        "actor":cx.actor(),"on_behalf_of":cx.actor().user_id(),"subject_ref":"T-4","run_ref":"L-3/run-2","thread_ref":"TH-8",
        "input_refs":["N-7"],"data_classes":[],"input_tokens":12,"output_tokens":4,"cache_read_tokens":6,"cache_creation_tokens":3,
        "web_search_requests":1,"iterations":2,"fallback_used":false,"stop_reason":"end_turn","refusal_category":null,
        "outcome":"succeeded","error_code":null,"latency_ms":0,"attempts":1,"request_id":null,"batch_id":null,"custom_id":null});
    // PostgreSQL and Timestamp use different RFC3339 spelling for the same instant.
    let mut r = r.clone();
    for key in ["created_at", "finished_at"] {
        let t: wrapt_core::Timestamp = r[key].as_str().unwrap().parse().unwrap();
        r[key] = json!(t);
    }
    assert_eq!(r, expected);
    db.close().await.unwrap();
}
#[tokio::test]
async fn json_validates_the_full_original_schema() {
    let db = database().await;
    let (ai, r) = make(
        &db,
        fake(vec![answer("end_turn", r#"{"answer":"valid"}"#)]),
        wrapt_ai_api::RouteSpec {
            output: Output::Json(g3::schema),
            ..g3::ROUTE
        },
    );
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap().value,
        json!({"answer":"valid"})
    );
    assert_eq!(rows(&db).await.len(), 1);
    db.close().await.unwrap();
}
#[tokio::test]
async fn preflight_rejects_classes_unknown_and_disabled_without_requests() {
    let db = database().await;
    let p = fake(vec![]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    for class in [DataClass::CrmPii, DataClass::Secrets] {
        let mut i = input();
        i.classes.push(class);
        assert_eq!(
            ai.call(&cx(), r, i).await.unwrap_err(),
            AiError::ClassNotAllowed { class }
        );
    }
    static UNKNOWN: wrapt_ai_api::RouteSpec = wrapt_ai_api::RouteSpec {
        id: "tasks.unknown",
        ..g3::ROUTE
    };
    assert_eq!(
        ai.call(&cx(), &UNKNOWN, input()).await.unwrap_err(),
        AiError::UnknownRoute
    );
    assert_eq!(
        Ai::disabled().call(&cx(), r, input()).await.unwrap_err(),
        AiError::NotConfigured
    );
    let overrides = RouteOverrides(
        [(
            r.id.into(),
            RouteOverride {
                disabled: true,
                ..Default::default()
            },
        )]
        .into(),
    );
    let (ai, r) = configured(
        &db,
        p.clone(),
        g3::ROUTE,
        OverrideSource::Fixed(overrides),
        Arc::new(NoopBodySink),
        Arc::new(Metrics::default()),
        AiConfig::default(),
    );
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap_err(),
        AiError::RouteDisabled
    );
    assert!(p.requests().is_empty());
    assert!(rows(&db).await.is_empty());
    db.close().await.unwrap();
}
#[tokio::test]
async fn refusal_and_truncation_are_recorded_and_have_retry_contracts() {
    let db = database().await;
    let p = fake(vec![
        answer("refusal", "discarded"),
        answer("max_tokens", "partial"),
    ]);
    let (ai, r) = make(&db, p, g3::ROUTE);
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap_err(),
        AiError::Refused { category: None }
    );
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap_err(),
        AiError::Truncated {
            context_window: false
        }
    );
    let rows = rows(&db).await;
    assert_eq!(rows[0]["outcome"], "refused");
    assert_eq!(rows[1]["error_code"], "truncated");
    db.close().await.unwrap();
}
#[tokio::test]
async fn truncation_retries_a_fresh_request_once_and_records_kind() {
    let db = database().await;
    let p = fake(vec![
        answer("max_tokens", "partial"),
        answer("end_turn", "complete"),
    ]);
    let (ai, r) = make(
        &db,
        p.clone(),
        wrapt_ai_api::RouteSpec {
            on_truncated: OnTruncated::RetryOnce { max_tokens: 8000 },
            ..g3::ROUTE
        },
    );
    assert_eq!(ai.call(&cx(), r, input()).await.unwrap().value, "complete");
    let requests = p.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["max_tokens"], 8000);
    assert_eq!(requests[0]["messages"], requests[1]["messages"]);
    let rows = rows(&db).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["kind"], "truncation_retry");
    db.close().await.unwrap();
}
#[tokio::test]
async fn context_window_exhaustion_is_never_retried() {
    let db = database().await;
    let p = fake(vec![answer("model_context_window_exceeded", "partial")]);
    let (ai, r) = make(
        &db,
        p.clone(),
        wrapt_ai_api::RouteSpec {
            on_truncated: OnTruncated::RetryOnce { max_tokens: 8000 },
            ..g3::ROUTE
        },
    );
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap_err(),
        AiError::Truncated {
            context_window: true
        }
    );
    assert_eq!(p.requests().len(), 1);
    db.close().await.unwrap();
}
#[tokio::test]
async fn schema_retry_is_append_only_and_reports_only_paths_and_keywords() {
    let db = database().await;
    let p = fake(vec![
        answer("end_turn", r#"{"answer":"x"}"#),
        answer("end_turn", r#"{"answer":"y"}"#),
    ]);
    let (ai, r) = make(
        &db,
        p.clone(),
        wrapt_ai_api::RouteSpec {
            output: Output::Json(g3::schema),
            ..g3::ROUTE
        },
    );
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap_err(),
        AiError::SchemaInvalid {
            errors: vec!["/answer: minLength".into()]
        }
    );
    let req = p.requests();
    assert_eq!(req.len(), 2);
    assert_eq!(req[1]["messages"][0], req[0]["messages"][0]);
    assert_eq!(
        req[1]["messages"][1],
        json!({"role":"assistant","content":[{"type":"text","text":r#"{"answer":"x"}"#}]})
    );
    assert!(
        req[1]["messages"][2]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("/answer: minLength")
    );
    assert_eq!(rows(&db).await[1]["kind"], "schema_retry");
    db.close().await.unwrap();
}
#[tokio::test]
async fn pause_turn_continues_three_times_with_lossless_echo_then_stops() {
    let db = database().await;
    let p = fake((0..4).map(|_| answer("pause_turn", "continued")).collect());
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap_err(),
        AiError::InvalidRequest
    );
    assert_eq!(p.requests().len(), 4);
    let rows = rows(&db).await;
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1]["kind"], "continuation");
    db.close().await.unwrap();
}
#[tokio::test]
async fn overload_retries_same_row_and_preserves_attempts() {
    let db = database().await;
    let p = fake(vec![error(529, "30"), answer("end_turn", "ok")]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    ai.call(&cx(), r, input()).await.unwrap();
    assert_eq!(p.requests().len(), 2);
    let rows = rows(&db).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["attempts"], 2);
    db.close().await.unwrap();
}
#[tokio::test]
async fn exhausted_overload_unavailable_and_spend_limit_are_sanitized() {
    let db = database().await;
    for (status, expected) in [
        (
            529,
            AiError::Overloaded {
                retry_after: Duration::from_secs(30),
            },
        ),
        (500, AiError::Unavailable),
        (401, AiError::Auth),
        (400, AiError::InvalidRequest),
    ] {
        let p = fake((0..3).map(|_| error(status, "1")).collect());
        let (ai, r) = make(&db, p, g3::ROUTE);
        let e = ai.call(&cx(), r, input()).await.unwrap_err();
        assert_eq!(e, expected);
        assert!(!e.to_string().contains("PRIVATE"));
    }
    let p = fake(vec![wrapt_ai::testing::ScriptedResponse::json(
        429,
        http::HeaderMap::new(),
        json!({"error":{"details":{"error_code":"enforced_spend_limit_reached"}}}),
    )]);
    let (ai, r) = make(&db, p, g3::ROUTE);
    let e = ai.call(&cx(), r, input()).await.unwrap_err();
    assert_eq!(e, AiError::SpendLimit);
    assert_eq!(e.retry(), Retry::After(Duration::from_secs(3600)));
    db.close().await.unwrap();
}
#[tokio::test]
async fn effective_model_override_is_used_per_call() {
    let db = database().await;
    let p = fake(vec![answer("end_turn", "ok")]);
    let overrides = RouteOverrides(
        [(
            g3::ROUTE.id.into(),
            RouteOverride {
                model: Some(Model::Sonnet5_5),
                ..Default::default()
            },
        )]
        .into(),
    );
    let (ai, r) = configured(
        &db,
        p.clone(),
        g3::ROUTE,
        OverrideSource::Fixed(overrides),
        Arc::new(NoopBodySink),
        Arc::new(Metrics::default()),
        AiConfig::default(),
    );
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap().provenance.model,
        "claude-sonnet-5-5"
    );
    assert_eq!(p.requests()[0]["model"], "claude-sonnet-5-5");
    db.close().await.unwrap();
}

#[tokio::test]
async fn continuation_success_keeps_normal_turns_successful_and_applies_fallback_echo() {
    use wrapt_ai::testing::ScriptedResponse;
    let db = database().await;
    let mut message = wire::message("pause_turn");
    message["content"] = json!([
        {"type":"thinking","thinking":"discard","signature":"old"},
        {"type":"redacted_thinking","data":"discard"},
        {"type":"tool_use","id":"old_tool","name":"lookup","input":{}},
        {"type":"server_tool_use","id":"unpaired","name":"web_search","input":{}},
        {"type":"server_tool_use","id":"paired","name":"web_search","input":{}},
        {"type":"web_search_tool_result","tool_use_id":"paired","content":[]},
        {"type":"text","text":"preserved"}, {"type":"fallback","model":"claude-sonnet-5-5"},
        {"type":"thinking","thinking":"keep","signature":"new"}, {"type":"future_block","opaque":{"keep":true}}
    ]);
    let p = fake(vec![
        ScriptedResponse::json(200, http::HeaderMap::new(), message.clone()),
        answer("stop_sequence", "done"),
    ]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let result = ai.call(&cx(), r, input()).await.unwrap();
    assert_eq!(result.stop_reason, wrapt_ai_api::StopReason::StopSequence);
    let requests = p.requests();
    assert_eq!(requests[1]["messages"][0], requests[0]["messages"][0]);
    assert_eq!(
        requests[1]["messages"][1]["content"],
        serde_json::Value::Array(message["content"].as_array().unwrap()[4..].to_vec())
    );
    let rows = rows(&db).await;
    assert_eq!(rows[0]["outcome"], "succeeded");
    assert_eq!(rows[0]["fallback_used"], true);
    assert_eq!(rows[1]["kind"], "continuation");
    db.close().await.unwrap();
}
#[tokio::test]
async fn second_truncation_is_terminal_and_unknown_stop_reason_is_preserved() {
    let db = database().await;
    let p = fake(vec![
        answer("max_tokens", "partial"),
        answer("max_tokens", "partial"),
    ]);
    let (ai, r) = make(
        &db,
        p.clone(),
        wrapt_ai_api::RouteSpec {
            on_truncated: OnTruncated::RetryOnce { max_tokens: 8000 },
            ..g3::ROUTE
        },
    );
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap_err(),
        AiError::Truncated {
            context_window: false
        }
    );
    assert_eq!(p.requests().len(), 2);
    let (ai, r) = make(&db, fake(vec![answer("future_reason", "done")]), g3::ROUTE);
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap().stop_reason,
        wrapt_ai_api::StopReason::Other("future_reason".into())
    );
    assert_eq!(rows(&db).await[2]["stop_reason"], "future_reason");
    db.close().await.unwrap();
}

#[tokio::test]
async fn runtime_settings_are_reread_for_every_call() {
    use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
    let db = wrapt_testkit::TestDb::new().await.unwrap();
    let clock = wrapt_testkit::manual_clock();
    let cx = wrapt_testkit::user_ctx(clock.clone());
    let settings = Settings::new(
        db.db().clone(),
        clock,
        SettingsRegistry::build(vec![("ai".into(), wrapt_ai::route_overrides_spec())]).unwrap(),
        SettingsConfig::default(),
    );
    let p = fake(vec![
        answer("end_turn", "first"),
        answer("end_turn", "second"),
    ]);
    let (ai, r) = configured(
        &db,
        p.clone(),
        g3::ROUTE,
        OverrideSource::Settings(settings.clone()),
        Arc::new(NoopBodySink),
        Arc::new(Metrics::default()),
        AiConfig::default(),
    );
    ai.call(&cx, r, input()).await.unwrap();
    sqlx::query("INSERT INTO settings.value (key,value,version,updated_at) VALUES ('ai.route_overrides',$1,2,$2)").bind(json!({"tasks.answer":{"model":"claude-sonnet-5-5"}})).bind(cx.now()).execute(db.admin()).await.unwrap();
    settings.reload().await.unwrap();
    assert_eq!(
        ai.call(&cx, r, input()).await.unwrap().provenance.model,
        "claude-sonnet-5-5"
    );
    sqlx::query("UPDATE settings.value SET value=$1,version=3 WHERE key='ai.route_overrides'")
        .bind(json!({"tasks.answer":{"disabled":true}}))
        .execute(db.admin())
        .await
        .unwrap();
    settings.reload().await.unwrap();
    let e = ai.call(&cx, r, input()).await.unwrap_err();
    assert_eq!(e, AiError::RouteDisabled);
    assert_eq!(e.retry(), Retry::After(Duration::from_secs(300)));
    assert_eq!(p.requests().len(), 2);
    db.close().await.unwrap();
}
#[tokio::test]
async fn agent_actor_accountable_user_and_allowed_classes_are_retained() {
    use wrapt_core::{
        Ctx,
        actor::{Actor, AgentInfo, AgentKind},
        id::{GrantId, UserId},
        principal::{Principal, PrincipalKind, Role},
    };
    let db = database().await;
    let user = UserId::new();
    let actor = Actor::Agent {
        user_id: user,
        agent: AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-8".parse().unwrap(),
            grant_id: GrantId::new(),
            provider: "codex".into(),
        },
    };
    let cx = Ctx::builder(
        actor.clone(),
        Principal::new(user, Role::Member, PrincipalKind::Agent),
        wrapt_testkit::manual_clock(),
    )
    .build()
    .unwrap();
    let (ai, r) = make(
        &db,
        fake(vec![answer("end_turn", "ok")]),
        wrapt_ai_api::RouteSpec {
            allowed_classes: &[DataClass::CrmPii],
            ..g3::ROUTE
        },
    );
    let mut i = input();
    i.classes.push(DataClass::CrmPii);
    ai.call(&cx, r, i).await.unwrap();
    let row = rows(&db).await.pop().unwrap();
    assert_eq!(row["actor"], json!(actor));
    assert_eq!(row["on_behalf_of"], json!(user));
    assert_eq!(row["data_classes"], json!(["crm.pii"]));
    db.close().await.unwrap();
}
