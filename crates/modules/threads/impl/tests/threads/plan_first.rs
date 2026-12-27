//! Plan first (threads-composer TC5, ADR-0052 amendment 2026-12-05): the model option, the
//! `plan` flag on a message and on create, the capability gate (E6), the start gap and the
//! command poll's hold-back.

use serde_json::{Value, json};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CAPABILITY_PLAN_MODE_V1, CAPABILITY_RELAY_PLAN_MODE_V1, DriverCommand, DriverCommandBody,
    DriverCommandsQuery, MachineInfo, StateReport, Transition,
};
use wrapt_threads_api::{SandboxState, ThreadsError};

use super::stream::live;
use super::support::http::{Api, Reply};
use super::support::*;

const OPUS: &str = "claude-opus-5-5";
const SONNET: &str = "claude-sonnet-5-5";
const CODEX: &str = "gpt-6.1-sol";
const UNSUPPORTED: &str = "this machine image cannot plan first; rebuild the thread image (it needs the plan_mode_v1 capability)";
const BOTH: [&str; 2] = [CAPABILITY_PLAN_MODE_V1, CAPABILITY_RELAY_PLAN_MODE_V1];
const MESSAGES: &str = "/api/v1/threads/{key}/messages";

async fn post(api: &Api, key: &str, body: Value) -> Reply {
    api.call(
        "tok-ann",
        "POST",
        MESSAGES,
        &format!("/api/v1/threads/{key}/messages"),
        &[],
        Some(body),
    )
    .await
}

fn pointer(r: &Reply) -> String {
    r.body["errors"][0]["pointer"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

async fn announce(fx: &Fx, key: &str, capabilities: &[&str]) {
    fx.exec(
        &format!(
            "UPDATE threads.sandbox SET machine = '{}'::jsonb WHERE thread_id = $1",
            json!({"capabilities": capabilities})
        ),
        key,
    )
    .await;
}

async fn poll(fx: &Fx) -> Vec<DriverCommand> {
    sandbox::driver_commands(
        &fx.deps,
        "th-1",
        &DriverCommandsQuery {
            generation: 1,
            after: 0,
            wait: None,
        },
    )
    .await
    .unwrap()
    .commands
}

/// The `plan` flag of each `send` the poll returns, in order.
async fn send_plans(fx: &Fx) -> Vec<bool> {
    poll(fx)
        .await
        .into_iter()
        .filter_map(|c| match c.body {
            DriverCommandBody::Send { plan, .. } => Some(plan),
            _ => None,
        })
        .collect()
}

async fn stored_sends(fx: &Fx) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM threads.driver_command WHERE kind = 'send' ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn user_messages(fx: &Fx) -> Vec<Value> {
    sqlx::query_scalar("SELECT payload FROM threads.event WHERE kind = 'message.user' ORDER BY seq")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

async fn create_on(fx: &Fx, body: Value) -> Result<wrapt_threads_api::Thread, ThreadsError> {
    fx.service.create(&fx.cx(member(1)), input(body)).await
}

fn invalid_pointers(e: &ThreadsError) -> Vec<String> {
    match e {
        ThreadsError::Invalid(errors) => errors.iter().map(|f| f.pointer.clone()).collect(),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[tokio::test]
async fn options_offer_plan_mode_for_the_claude_models_only() {
    let api = Api::new().await;
    let r = api
        .call(
            "tok-ann",
            "GET",
            &format!("{}/options", super::support::http::THREADS),
            &format!("{}/options", super::support::http::THREADS),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    // Plan first is Claude Code's, for every model it lists (OS5b-1: an agent capability).
    let mut seen = 0;
    for agent in r.body["agents"].as_array().unwrap() {
        let claude = agent["agent"] == "claude";
        for m in agent["model_options"].as_array().unwrap() {
            assert_eq!(m["plan_mode"].as_bool(), Some(claude), "{m}");
            seen += 1;
        }
    }
    assert!(seen > 3);
    let ids: Vec<&str> = r.body["agents"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|a| a["models"].as_array().unwrap().iter())
        .filter_map(serde_json::Value::as_str)
        .collect();
    for id in [OPUS, SONNET, CODEX] {
        assert!(ids.contains(&id), "{id}");
    }
}

#[tokio::test]
async fn a_plan_message_is_sent_with_the_flag_and_stored_with_it() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    announce(&api.fx, &key, &BOTH).await;
    let r = post(&api, &key, json!({"text": "Plan the fix", "plan": true})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = post(&api, &key, json!({"text": "Now do it"})).await;
    assert_eq!(r.status, 201, "{}", r.body);

    let sends = stored_sends(&api.fx).await;
    assert_eq!(sends.len(), 2, "{sends:?}");
    assert_eq!(sends[0]["plan"], true);
    assert!(
        sends[1].get("plan").is_none(),
        "old payloads unchanged: {}",
        sends[1]
    );
    let messages = user_messages(&api.fx).await;
    let plan = messages
        .iter()
        .find(|m| m["text"] == "Plan the fix")
        .unwrap();
    assert_eq!(plan["plan"], true);
    let plain = messages.iter().find(|m| m["text"] == "Now do it").unwrap();
    assert!(plain.get("plan").is_none(), "{plain}");
    assert_eq!(send_plans(&api.fx).await, [true, false]);
}

#[tokio::test]
async fn plan_on_a_codex_thread_is_a_422() {
    let api = Api::new().await;
    api.fx.set("threads.codex_enabled", json!(true)).await;
    let t = api
        .create("tok-ann", &[], json!({"goal": "a", "agent": "codex"}))
        .await;
    assert_eq!(t.status, 201, "{}", t.body);
    let r = post(&api, "TH-1", json!({"text": "Plan it", "plan": true})).await;
    assert_eq!(
        (r.status, pointer(&r).as_str()),
        (422, "/plan"),
        "{}",
        r.body
    );
    assert!(stored_sends(&api.fx).await.is_empty());
}

#[tokio::test]
async fn an_outdated_machine_refuses_plan_with_guest_outdated() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    assert_eq!(api.get("tok-ann", &key).await.body["plan_mode"], true);
    for caps in [
        vec![],
        vec![CAPABILITY_PLAN_MODE_V1],
        vec![CAPABILITY_RELAY_PLAN_MODE_V1],
    ] {
        announce(&api.fx, &key, &caps).await;
        let r = post(&api, &key, json!({"text": "Plan it", "plan": true})).await;
        assert_eq!(
            (r.status, r.reason()),
            (409, "guest_outdated"),
            "{caps:?}: {}",
            r.body
        );
        assert_eq!(api.get("tok-ann", &key).await.body["plan_mode"], false);
    }
    // A message that does not ask for a plan still goes through.
    let r = post(&api, &key, json!({"text": "Hello"})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(stored_sends(&api.fx).await.len(), 1);
}

#[tokio::test]
async fn plan_first_marks_the_first_input_and_its_stored_message() {
    let fx = Fx::new().await;
    let t = create_on(
        &fx,
        json!({"message": "Plan the redirect fix", "plan_first": true}),
    )
    .await
    .unwrap();
    let sends = stored_sends(&fx).await;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert_eq!(sends[0]["plan"], true);
    let messages = user_messages(&fx).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["plan"], true);
    // The flag reaches the driver once the machine declares both capabilities.
    announce(&fx, &t.summary.key, &BOTH).await;
    assert_eq!(send_plans(&fx).await, [true]);

    let plain = create_on(&fx, json!({"message": "Just do it"}))
        .await
        .unwrap();
    assert!(plain.summary.key.starts_with("TH-"));
    let messages = user_messages(&fx).await;
    assert!(messages[1].get("plan").is_none(), "{}", messages[1]);
}

#[tokio::test]
async fn plan_first_is_refused_without_a_message_for_codex_and_on_an_old_runner() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.set("threads.codex_enabled", json!(true)).await;
    let e = create_on(fx, json!({"goal": "a", "plan_first": true}))
        .await
        .unwrap_err();
    assert_eq!(invalid_pointers(&e), ["/plan_first"]);
    let e = create_on(
        fx,
        json!({"message": "Plan it", "agent": "codex", "plan_first": true}),
    )
    .await
    .unwrap_err();
    assert_eq!(invalid_pointers(&e), ["/plan_first"]);

    fx.announce("lima", "k8s", "k8s:fx/lima", "unprivileged")
        .await;
    let old = create_on(fx, json!({"goal": "old", "runner": "lima"}))
        .await
        .unwrap();
    ready(&api, &old.summary.key.to_lowercase(), &["skills_v1"]).await;
    let e = create_on(
        fx,
        json!({"message": "Plan it", "runner": "lima", "plan_first": true}),
    )
    .await
    .unwrap_err();
    assert_eq!(invalid_pointers(&e), ["/plan_first"]);
    assert_eq!(fx.thread_count().await, 1);
    // Once a guest of that runner announces the capability, it accepts plan first.
    fx.advance(10);
    let new = create_on(fx, json!({"goal": "new", "runner": "lima"}))
        .await
        .unwrap();
    ready(
        &api,
        &new.summary.key.to_lowercase(),
        &["skills_v1", CAPABILITY_PLAN_MODE_V1],
    )
    .await;
    create_on(
        fx,
        json!({"message": "Plan it", "runner": "lima", "plan_first": true}),
    )
    .await
    .unwrap();
}

async fn ready(api: &Api, sandbox_id: &str, capabilities: &[&str]) {
    let r = StateReport {
        epoch: None,
        runner_user: None,
        generation: 1,
        transition: Transition::Attach,
        attempt: 1,
        state: SandboxState::Ready,
        machine: Some(MachineInfo {
            id: "m-fictional-1".to_owned(),
            address: Some("10.20.0.7".parse().unwrap()),
            image: Some("registry.example/wrapt-thread:stable".to_owned()),
            limits: None,
            zone: None,
            started_at: None,
            wrapt: None,
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
        }),
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    };
    sandbox::report_state(&api.fx.deps, sandbox_id, &r)
        .await
        .unwrap();
}

async fn status_detail(api: &Api, number: i64) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, failure_detail FROM threads.thread WHERE number = $1")
        .bind(number)
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_guest_without_plan_mode_fails_the_start_of_a_thread_with_a_plan_send() {
    let api = Api::new().await;
    for body in [
        json!({"message": "Plan a", "plan_first": true}),
        json!({"message": "Plan b", "plan_first": true}),
        json!({"message": "Plan c", "plan_first": true}),
        json!({"message": "Just c"}),
    ] {
        create_on(&api.fx, body).await.unwrap();
    }
    ready(&api, "th-1", &[]).await;
    let (status, detail) = status_detail(&api, 1).await;
    assert_eq!(status, "failed");
    assert_eq!(detail.as_deref(), Some(UNSUPPORTED));
    // The guest alone is not enough: the control plane's marker is needed too.
    ready(&api, "th-2", &[CAPABILITY_PLAN_MODE_V1]).await;
    assert_eq!(status_detail(&api, 2).await.1.as_deref(), Some(UNSUPPORTED));
    ready(&api, "th-3", &BOTH).await;
    assert_eq!(status_detail(&api, 3).await.0, "provisioning");
    // Nothing asked for: an old guest is fine.
    ready(&api, "th-4", &[]).await;
    assert_eq!(status_detail(&api, 4).await.0, "provisioning");
}

#[tokio::test]
async fn the_poll_holds_a_plan_send_until_the_machine_announces() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    // A plain message first, then a plan one: the poll stops ahead of the plan send.
    api.fx
        .exec(
            "UPDATE threads.sandbox SET machine = '{\"vm\": \"vm-example\"}'::jsonb, state = 'booting' WHERE thread_id = $1",
            &key,
        )
        .await;
    assert_eq!(post(&api, &key, json!({"text": "First"})).await.status, 201);
    // Posting plan is allowed while the machine has not announced (it is not outdated yet).
    let r = post(&api, &key, json!({"text": "Plan it", "plan": true})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(post(&api, &key, json!({"text": "Last"})).await.status, 201);
    assert_eq!(
        send_plans(&api.fx).await,
        [false],
        "held before the plan send"
    );

    // Announced with both: delivered, in order.
    announce(&api.fx, &key, &BOTH).await;
    assert_eq!(send_plans(&api.fx).await, [false, true, false]);
}

#[tokio::test]
async fn the_poll_skips_plan_sends_for_a_machine_that_announced_without_them() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    api.fx
        .exec(
            "UPDATE threads.sandbox SET machine = '{\"vm\": \"vm-example\"}'::jsonb, state = 'booting' WHERE thread_id = $1",
            &key,
        )
        .await;
    let r = post(&api, &key, json!({"text": "Plan it", "plan": true})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        post(&api, &key, json!({"text": "Then this"})).await.status,
        201
    );
    announce(&api.fx, &key, &[CAPABILITY_PLAN_MODE_V1]).await;
    assert_eq!(send_plans(&api.fx).await, [false]);
    let skipped: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.driver_command
         WHERE kind = 'send' AND outcome = 'skipped' AND acked_at IS NOT NULL",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(skipped, 1);
}
