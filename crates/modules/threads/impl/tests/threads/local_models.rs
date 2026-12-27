//! Local models for OpenCode (OS5d-1, plan `2026-12-18-os5d1-opencode-local-models`): a thread on
//! a model of this computer's own model server needs no AI account (D3), runs on a host runner
//! only, checked again at admission (D4), and OpenCode's availability depends on the place (D6).

use serde_json::{Value, json};
use wrapt_core::principal::DataClass;
use wrapt_threads::{grants, sandbox};
use wrapt_threads_api::{
    AgentUnavailableCode, BucketProvider, BucketSharing, ContinueOnRunner, QueueReason,
    RequestHandover, ThreadAgent, ThreadOptions, ThreadStatus, ThreadsError,
};

use super::agent_availability::{account, agent, field, host_listing, host_profile, model};
use super::opencode::live_grant_classes;
use super::support::*;

const HOST: &str = "managed-local";
const QWEN: &str = "ollama/qwen3.8:27b";
const OPUS: &str = "anthropic/claude-opus-5-5";
const SOL: &str = "openai/gpt-6.1-sol";
const ELSEWHERE: &str = "Local models run only for agents in folders on this computer.";

/// A pool with no account at all, a host runner, and an OpenCode that lists one local model after
/// the vendors' ones, as the driver does.
async fn only_ollama() -> Fx {
    let fx = Fx::with_pool().await;
    host_profile(&fx, HOST).await;
    list(&fx, &[OPUS, SOL, QWEN]).await;
    fx
}

async fn list(fx: &Fx, ids: &[&str]) {
    let models: Vec<Value> = ids
        .iter()
        .map(|id| model(id, id.split_once('/').unwrap().1))
        .collect();
    host_listing(fx, "opencode", json!(models), None).await;
}

async fn options(fx: &Fx) -> ThreadOptions {
    fx.service.options(&fx.cx(member(1))).await.unwrap()
}

async fn create(fx: &Fx, body: Value) -> Result<wrapt_threads_api::Thread, ThreadsError> {
    fx.service.create(&fx.cx(member(1)), input(body)).await
}

fn local(runner: &str) -> Value {
    json!({"goal": "x", "agent": "opencode", "model": QWEN, "runner": runner})
}

async fn leases(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM threads.pool_lease")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn status_of(fx: &Fx, key: &str) -> (ThreadStatus, Option<QueueReason>) {
    let t = fx.service.get(&fx.cx(member(1)), key).await.unwrap();
    (t.summary.status, t.queue_reason)
}

#[tokio::test]
async fn with_only_a_local_model_opencode_is_available_on_this_computer_and_nowhere_else() {
    let fx = only_ollama().await;
    let o = options(&fx).await;
    let oc = agent(&o, ThreadAgent::Opencode);
    assert_eq!(
        oc.unavailable.as_ref().map(|u| u.code),
        Some(AgentUnavailableCode::NotConnected),
        "everywhere but this computer it still needs a key"
    );
    let host = oc.host.as_ref().expect("this computer listed OpenCode");
    assert_eq!(host.unavailable, None);
    assert_eq!(host.default_model, QWEN);
    let reason = |id: &str| {
        host.model_options
            .iter()
            .find(|m| m.id == id)
            .unwrap()
            .unavailable_reason
            .clone()
    };
    assert_eq!(reason(QWEN), None);
    assert_eq!(
        reason(OPUS).as_deref(),
        Some("No Anthropic API key is connected.")
    );
    assert_eq!(
        reason(SOL).as_deref(),
        Some("No OpenAI API key is connected.")
    );
    // The host's answer is whole: what holds everywhere is repeated there.
    let claude = agent(&o, ThreadAgent::Claude);
    assert!(claude.unavailable.is_some() && claude.host.is_none());
    list(&fx, &[OPUS, SOL]).await;
    let o = options(&fx).await;
    let host = agent(&o, ThreadAgent::Opencode).host.clone().unwrap();
    assert_eq!(
        host.unavailable.map(|u| u.code),
        Some(AgentUnavailableCode::NotConnected),
        "without a local model it needs a key here too"
    );
}

#[tokio::test]
async fn a_key_keeps_its_default_and_the_switch_and_the_data_classes_still_decide() {
    let fx = only_ollama().await;
    fx.accept_pooled().await;
    account(
        &fx,
        "openai-key-01",
        BucketProvider::OpenaiApi,
        BucketSharing::Pooled,
        None,
    )
    .await;
    let o = options(&fx).await;
    let oc = agent(&o, ThreadAgent::Opencode);
    assert_eq!(oc.unavailable, None);
    assert_eq!(oc.host.as_ref().unwrap().default_model, SOL);
    fx.set("threads.opencode_enabled", json!(false)).await;
    let o = options(&fx).await;
    let host = agent(&o, ThreadAgent::Opencode).host.clone().unwrap();
    assert_eq!(
        host.unavailable.map(|u| u.code),
        Some(AgentUnavailableCode::NotEnabled)
    );
    assert!(matches!(
        create(&fx, local(HOST)).await.unwrap_err(),
        ThreadsError::AgentUnavailable
    ));
}

/// An admin, so the owner of every new Wrapt, holds every data class. An API key may not receive
/// restricted data; a model of this computer may (ADR-0118 D11, plan D6).
#[tokio::test]
async fn a_holder_of_a_restricted_class_uses_the_local_models_and_no_api_key() {
    let fx = only_ollama().await;
    fx.accept_pooled().await;
    account(
        &fx,
        "openai-key-01",
        BucketProvider::OpenaiApi,
        BucketSharing::Pooled,
        None,
    )
    .await;
    fx.hold(1, DataClass::Revenue).await;
    let holder = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    let o = fx.service.options(&holder).await.unwrap();
    let oc = agent(&o, ThreadAgent::Opencode);
    assert_eq!(
        oc.unavailable.as_ref().map(|u| u.code),
        Some(AgentUnavailableCode::RestrictedData),
        "elsewhere it runs on an API key only"
    );
    let host = oc.host.as_ref().unwrap();
    assert_eq!(host.unavailable, None);
    assert_eq!(host.default_model, QWEN, "never the connected key's model");
    for m in &host.model_options {
        let reason = (m.id != QWEN).then_some("Not for people who can see restricted data.");
        assert_eq!(m.unavailable_reason.as_deref(), reason, "{}", m.id);
    }
    let t = fx
        .service
        .create(&holder, input(local(HOST)))
        .await
        .unwrap();
    assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    let keyed = json!({"goal": "z", "agent": "opencode", "model": SOL, "runner": HOST});
    let e = fx.service.create(&holder, input(keyed)).await.unwrap_err();
    assert_eq!(field(&e).2, "Not for people who can see restricted data.");
    list(&fx, &[OPUS, SOL]).await;
    let o = fx.service.options(&holder).await.unwrap();
    let host = agent(&o, ThreadAgent::Opencode).host.clone().unwrap();
    assert_eq!(
        host.unavailable.map(|u| u.code),
        Some(AgentUnavailableCode::RestrictedData),
        "without a local model nothing is left"
    );
}

/// The agent's own access never carries a restricted class, whatever its model: the thread of a
/// person who holds one runs on, and only what the person writes or attaches reaches the model.
#[tokio::test]
async fn a_local_thread_runs_on_when_its_owner_holds_a_class_and_can_be_handed_to_a_holder() {
    let fx = only_ollama().await;
    let t = create(&fx, local(HOST)).await.unwrap();
    let sandbox = t.summary.key.to_lowercase();
    fx.hold(1, DataClass::Revenue).await;
    grants::renew(&fx.deps).await.unwrap();
    let cx = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    let now = fx.service.get(&cx, &t.summary.key).await.unwrap();
    assert_eq!(now.summary.status, ThreadStatus::Provisioning);
    assert!(fx.events("threads.thread.suspended").await.is_empty());
    assert!(live_grant_classes(&fx, &sandbox).await.is_empty());
    let other = create(&fx, local(HOST)).await.unwrap();
    fx.hold(2, DataClass::Revenue).await;
    let key = other.summary.key.clone();
    let to = RequestHandover { to: user(2) };
    fx.service.request_handover(&cx, &key, to).await.unwrap();
    let holder = fx.cx(with_classes(member(2), &[DataClass::Revenue]));
    let accepted = fx.service.accept_handover(&holder, &key).await.unwrap();
    if accepted.handover.is_some() {
        wrapt_threads::handover::complete_scrubbing(&fx.deps, &key)
            .await
            .unwrap();
    }
    let done = fx.service.get(&holder, &key).await.unwrap();
    assert_eq!(done.summary.owner_id, user(2));
    assert!(done.handover.is_none());
    let sandbox = key.to_lowercase();
    assert!(live_grant_classes(&fx, &sandbox).await.is_empty());
}

#[tokio::test]
async fn a_thread_on_a_local_model_starts_without_an_account() {
    let fx = only_ollama().await;
    let t = create(&fx, local(HOST)).await.unwrap();
    assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    assert_eq!(leases(&fx).await, 0, "no account is leased");
    let b = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert_eq!(b.model, QWEN);
    assert_eq!(b.seat, None);
    let wire = serde_json::to_value(&b).unwrap();
    assert_eq!(wire["account"], json!("none"));
    // OpenCode is the agent this person can use on this computer, so it is the default there.
    let d = create(&fx, json!({"goal": "y", "runner": HOST}))
        .await
        .unwrap();
    assert_eq!(
        (d.summary.agent, d.model.as_str()),
        (ThreadAgent::Opencode, QWEN)
    );
    // A vendor's model still needs its key, here too.
    let e = create(
        &fx,
        json!({"goal": "z", "agent": "opencode", "model": OPUS, "runner": HOST}),
    )
    .await
    .unwrap_err();
    assert_eq!(field(&e).2, "No Anthropic API key is connected.");
}

#[tokio::test]
async fn the_binding_of_a_thread_with_an_account_carries_no_mark() {
    let fx = Fx::new().await;
    create(&fx, json!({"goal": "x"})).await.unwrap();
    let b = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    let wire = serde_json::to_value(&b).unwrap();
    assert_eq!(wire.get("account"), None);
}

#[tokio::test]
async fn a_local_model_is_refused_where_the_agent_does_not_run_on_this_computer() {
    let fx = only_ollama().await;
    let e = create(&fx, local("default")).await.unwrap_err();
    let (pointer, _, message) = field(&e);
    assert_eq!((pointer.as_str(), message.as_str()), ("/model", ELSEWHERE));
}

/// Plan review, Major 1: a queued thread with no runner of its own resolves the default again when
/// it is admitted. It never starts on a local model elsewhere, and starts when it can.
async fn queued_while_the_default_changes(by_project: bool) {
    let fx = only_ollama().await;
    fx.set("threads.default_runner", json!(HOST)).await;
    fx.set("threads.max_running", json!(1)).await;
    fx.set("threads.loop_reserved", json!(0)).await;
    create(&fx, local(HOST)).await.unwrap();
    let body = json!({"goal": "waits", "agent": "opencode", "model": QWEN});
    let waits = create(&fx, body).await.unwrap().summary.key;
    assert_eq!(
        status_of(&fx, &waits).await,
        (ThreadStatus::Queued, Some(QueueReason::Capacity))
    );
    if by_project {
        sqlx::query(
            "INSERT INTO threads.project_setting (platform_project_id, default_runner) VALUES ($1, 'default')",
        )
        .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
        .execute(fx.test.admin())
        .await
        .unwrap();
    } else {
        fx.set("threads.default_runner", json!("default")).await;
    }
    fx.set("threads.max_running", json!(60)).await;
    wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap();
    assert_eq!(
        status_of(&fx, &waits).await,
        (ThreadStatus::Queued, Some(QueueReason::LocalModelElsewhere))
    );
    let sandboxes: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.sandbox")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(sandboxes, 1, "no sandbox is made for it");
    // The person picks this computer again: it starts there.
    fx.service
        .continue_on_runner(
            &fx.cx(member(1)),
            &waits,
            ContinueOnRunner {
                runner: HOST.to_owned(),
                expected_version: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        status_of(&fx, &waits).await,
        (ThreadStatus::Provisioning, None)
    );
}

#[tokio::test]
async fn a_queued_thread_is_not_admitted_elsewhere_after_the_instance_default_changed() {
    queued_while_the_default_changes(false).await;
}

#[tokio::test]
async fn a_queued_thread_is_not_admitted_elsewhere_after_the_project_default_changed() {
    queued_while_the_default_changes(true).await;
}

#[tokio::test]
async fn a_waiting_thread_on_a_local_model_cannot_be_moved_off_this_computer() {
    let fx = only_ollama().await;
    fx.expired(HOST, 60).await;
    let key = create(&fx, local(HOST)).await.unwrap().summary.key;
    assert_eq!(
        status_of(&fx, &key).await,
        (ThreadStatus::Queued, Some(QueueReason::RunnerOffline))
    );
    let e = fx
        .service
        .continue_on_runner(
            &fx.cx(member(1)),
            &key,
            ContinueOnRunner {
                runner: "default".to_owned(),
                expected_version: None,
            },
            None,
        )
        .await
        .unwrap_err();
    let (pointer, _, message) = field(&e);
    assert_eq!((pointer.as_str(), message.as_str()), ("/runner", ELSEWHERE));
}

/// Owner report 2026-12-19: an admin (who holds every data class) on a fresh Wrapt picked a local
/// model and read "OpenCode is not available." under Home's box, which showed the agent's line. A
/// local model waits for no account (D3): its own line says it starts now, beside the agent's line,
/// which is about the API keys.
#[tokio::test]
async fn a_local_model_has_its_own_line_for_a_holder_of_a_restricted_class() {
    let fx = only_ollama().await;
    fx.hold(1, DataClass::Revenue).await;
    let holder = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    let o = fx.service.options(&holder).await.unwrap();
    let line = |id: &str| {
        agent(&o, ThreadAgent::Opencode)
            .host
            .as_ref()
            .and_then(|h| h.model_options.iter().find(|m| m.id == id))
            .and_then(|m| m.capacity.clone())
            .unwrap_or_else(|| panic!("{id} has a capacity line"))
    };
    let qwen = line(QWEN);
    assert_eq!(
        (qwen.message.as_str(), qwen.would_queue),
        ("Starts now.", false)
    );
    assert_eq!(line(OPUS).message, "OpenCode is not available.");
    assert_eq!(
        o.capacity[&ThreadAgent::Opencode].message,
        "OpenCode is not available."
    );
}
