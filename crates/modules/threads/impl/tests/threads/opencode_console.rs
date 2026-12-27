//! The console of OpenCode threads (OS5c-2, plan `2026-12-20-opencode-console`): where a thread has
//! one (D8), and the model a person chooses in the terminal (D5).

use serde_json::{Value, json};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CAPABILITY_OPENCODE_CONSOLE_V1, CAPABILITY_OPENCODE_V1, CAPABILITY_RELAY_OPENCODE_V1, NewEvent,
    StepItem, StepReport,
};
use wrapt_threads_api::{DriverMode, EventOrigin, StepState, SwitchDriver, Thread, ThreadsError};

use super::agent_availability::field;
use super::opencode::ready;
use super::stream::{batch, ev};
use super::support::*;

const OPUS: &str = "anthropic/claude-opus-5-5";
const QWEN: &str = "ollama/qwen3.8:27b";
const TOO_OLD: &str =
    "This runner's software is too old for OpenCode's console. Update the runner, or use the chat.";

async fn create(fx: &Fx, body: Value) -> Thread {
    fx.service
        .create(&fx.cx(member(1)), input(body))
        .await
        .unwrap()
}
fn opencode(model: &str, runner: &str) -> Value {
    json!({"goal": "x", "agent": "opencode", "model": model, "runner": runner})
}
async fn get(fx: &Fx, key: &str) -> Thread {
    fx.service.get(&fx.cx(member(1)), key).await.unwrap()
}
async fn has_console(fx: &Fx, key: &str) -> Option<bool> {
    get(fx, key).await.runner.unwrap().agent_console
}
async fn to_console(fx: &Fx, key: &str) -> Result<(), ThreadsError> {
    fx.service
        .switch_driver(
            &fx.cx(member(1)),
            key,
            SwitchDriver {
                to: DriverMode::Console,
                interrupt: false,
            },
        )
        .await
        .map(|_| ())
}
/// The thread's agent runs: `start_agent` is done.
async fn started(fx: &Fx, key: &str) {
    sandbox::report_steps(
        &fx.deps,
        &key.to_lowercase(),
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
}
async fn announces(fx: &Fx, key: &str, capabilities: &[&str]) {
    let mut all = vec![CAPABILITY_OPENCODE_V1, CAPABILITY_RELAY_OPENCODE_V1];
    all.extend(capabilities);
    ready(fx, &key.to_lowercase(), &all).await;
}

#[tokio::test]
async fn the_threads_machine_says_whether_opencode_has_a_console() {
    let fx = Fx::new().await;
    fx.announce("lima", "k8s", "k8s:fx/lima", "unprivileged")
        .await;
    let old = create(&fx, opencode(OPUS, "lima")).await.summary.key;
    assert_eq!(has_console(&fx, &old).await, Some(true), "nothing said yet");
    announces(&fx, &old, &[]).await;
    started(&fx, &old).await;
    assert_eq!(has_console(&fx, &old).await, Some(false));
    let e = to_console(&fx, &old).await.unwrap_err();
    assert_eq!(field(&e).0, "/to");
    assert_eq!(field(&e).2, TOO_OLD);
    assert_ne!(get(&fx, &old).await.driver, DriverMode::Console);
    // A thread without a machine yet goes by the runner's newest one.
    let next = create(&fx, opencode(OPUS, "lima")).await.summary.key;
    assert_eq!(has_console(&fx, &next).await, Some(false));
    fx.advance(60);
    announces(&fx, &next, &[CAPABILITY_OPENCODE_CONSOLE_V1]).await;
    started(&fx, &next).await;
    assert_eq!(has_console(&fx, &next).await, Some(true));
    to_console(&fx, &next).await.unwrap();
    assert_eq!(has_console(&fx, &old).await, Some(false), "its own machine");
    // The other agents always have one.
    let claude = create(&fx, json!({"goal": "x", "runner": "lima"})).await;
    let key = claude.summary.key;
    ready(&fx, &key.to_lowercase(), &["skills_v1"]).await;
    started(&fx, &key).await;
    assert_eq!(has_console(&fx, &key).await, Some(true));
    to_console(&fx, &key).await.unwrap();
}

/// A live OpenCode thread on `model`.
async fn live(model: &str) -> (Fx, String) {
    let fx = Fx::new().await;
    fx.announce("lima", "k8s", "k8s:fx/lima", "unprivileged")
        .await;
    let key = create(&fx, opencode(OPUS, "lima")).await.summary.key;
    announces(&fx, &key, &[CAPABILITY_OPENCODE_CONSOLE_V1]).await;
    started(&fx, &key).await;
    sqlx::query("UPDATE threads.thread SET model = $1, effort = 'high'")
        .bind(model)
        .execute(fx.test.admin())
        .await
        .unwrap();
    (fx, key)
}
fn changed(origin: EventOrigin, data: Value) -> NewEvent {
    let mut event = ev("system", data);
    event.origin = origin;
    event
}
async fn after(fx: &Fx, key: &str, event: NewEvent) -> (String, Option<&'static str>) {
    let ack = sandbox::ingest(&fx.deps, &key.to_lowercase(), &batch(1, vec![event]))
        .await
        .unwrap();
    assert_eq!(ack.assigned.len(), 1, "the history keeps it either way");
    let t = get(fx, key).await;
    (t.model, t.effort.map(wrapt_threads_api::Effort::as_str))
}
fn chosen(model: &str, effort: &Value) -> Value {
    let mut data = json!({"code": "model.changed", "text": "x", "model": model});
    if !effort.is_null() {
        data["effort"] = effort.clone();
    }
    data
}

#[tokio::test]
async fn a_model_chosen_in_the_terminal_shows_on_the_thread() {
    let (fx, key) = live(OPUS).await;
    let console =
        |model: &str, effort: Value| changed(EventOrigin::Console, chosen(model, &effort));
    let is = |model: &str, effort| (model.to_owned(), effort);
    // Listed by the catalog, and one it never heard of; no effort is the model's own.
    let sonnet = "anthropic/claude-sonnet-5-5";
    assert_eq!(
        after(&fx, &key, console(sonnet, json!("low"))).await,
        is(sonnet, Some("low"))
    );
    let new = "anthropic/claude-fictional-9";
    assert_eq!(
        after(&fx, &key, console(new, json!("max"))).await,
        is(new, Some("max"))
    );
    assert_eq!(
        after(&fx, &key, console(new, Value::Null)).await,
        is(new, None)
    );
    // Not this thread's account, not an effort, not a model's id, and not from the chat.
    for event in [
        console("openai/gpt-6.1-sol", json!("low")),
        console("ollama/qwen3.8:27b", Value::Null),
        console(sonnet, json!("ultra")),
        console(sonnet, json!(3)),
        console("anthropic/", Value::Null),
        console("anthropic/a\nb", Value::Null),
        changed(EventOrigin::Chat, chosen(sonnet, &json!("low"))),
        changed(
            EventOrigin::Console,
            json!({"code": "model.changed", "text": "x"}),
        ),
    ] {
        assert_eq!(after(&fx, &key, event).await, is(new, None));
    }
}

#[tokio::test]
async fn a_local_thread_stays_on_this_computers_models() {
    let (fx, key) = live(QWEN).await;
    let console = |model: &str| changed(EventOrigin::Console, chosen(model, &Value::Null));
    let other = "ollama/fictional-new:8b";
    assert_eq!(
        after(&fx, &key, console(other)).await,
        (other.to_owned(), None)
    );
    // One that Ollama runs elsewhere, and one of an account: a person with restricted data may be here.
    for model in ["ollama/glm-5:cloud", "ollama/glm-5:120b-cloud", OPUS] {
        assert_eq!(
            after(&fx, &key, console(model)).await,
            (other.to_owned(), None)
        );
    }
}

#[tokio::test]
async fn another_agents_report_changes_no_model() {
    let fx = Fx::new().await;
    let key = super::stream::live(&fx).await;
    let before = get(&fx, &key).await.model;
    let event = changed(
        EventOrigin::Console,
        chosen("claude-fictional-9", &Value::Null),
    );
    assert_eq!(after(&fx, &key, event).await.0, before);
}
