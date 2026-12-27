//! OpenCode as a thread agent (ADR-0118 OS5c-1, plan `2026-12-08-opencode-thread-agent`): the
//! options and per-model capacity, the create and patch rules, the API-key accounts of the pool,
//! the data-class gate, the runner capability gate, the session key
//! and the event version. Every key and id is fictional.

use serde_json::{Value, json};
use wrapt_core::principal::DataClass;
use wrapt_threads::pool::{deliver_seat, write_back};
use wrapt_threads::{grants, sandbox};
use wrapt_threads_api::internal::{
    CAPABILITY_OPENCODE_V1, CAPABILITY_RELAY_OPENCODE_V1, MachineInfo, SeatSecret, StateReport,
    StepItem, StepReport, Transition,
};
use wrapt_threads_api::{
    Autonomy, BucketProvider, BucketSharing, CreateBucket, CredentialId, CredentialType,
    RequestHandover, SandboxState, SetCredential, StepState, ThreadAgent, ThreadPatch,
    ThreadStatus, ThreadsError,
};

use super::stream::{batch, ev};
use super::support::*;

const OPUS: &str = "anthropic/claude-opus-5-5";
const SONNET: &str = "anthropic/claude-sonnet-5-5";
const SOL: &str = "openai/gpt-6.1-sol";
const ANTHROPIC_KEY: &str = "sk-ant-api03-fictional-key-AAAA1111";
const OPENAI_KEY: &str = "sk-proj-fictional-key-BBBB2222";
const RESTRICTED: &str = "OpenCode uses API-key accounts, which may not receive restricted data. Start this thread with Claude Code or Codex.";

/// The number of `TH-n`.
fn num(key: &str) -> i64 {
    key.trim_start_matches("TH-").parse().unwrap()
}

fn opencode(goal: &str, model: &str) -> Value {
    json!({"goal": goal, "agent": "opencode", "model": model})
}

fn invalid_at(e: &ThreadsError) -> Vec<(String, String)> {
    match e {
        ThreadsError::Invalid(errors) => errors
            .iter()
            .map(|f| (f.pointer.clone(), f.message.clone()))
            .collect(),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

/// A pooled API-key account of `provider` with its key, ready to lease.
async fn api_key_account(
    fx: &Fx,
    provider: BucketProvider,
    key: &str,
) -> wrapt_threads_api::PoolBucket {
    let credential_type = match provider {
        BucketProvider::AnthropicApi => CredentialType::AnthropicApiKey,
        _ => CredentialType::OpenaiApiKey,
    };
    fx.pool_service()
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                label: None,
                provider,
                plan: None,
                sharing: BucketSharing::Pooled,
                holder_id: None,
                slots: None,
                account_email: None,
                credential: Some(SetCredential {
                    credential_type,
                    secret: key.to_owned(),
                }),
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn options_offer_opencode_with_its_models_full_access_only() {
    let fx = Fx::new().await;
    let options = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let oc = options
        .agents
        .iter()
        .find(|a| a.agent == ThreadAgent::Opencode)
        .expect("OpenCode is offered");
    assert_eq!(oc.label, "OpenCode");
    // OpenCode's own listing of both vendors (OS5b-1): every model, its efforts as it lists them.
    for model in [OPUS, SONNET, SOL] {
        assert!(oc.models.iter().any(|m| m == model), "{model}");
    }
    assert!(
        oc.models
            .iter()
            .all(|m| m.starts_with("anthropic/") || m.starts_with("openai/"))
    );
    assert_eq!(oc.default_model, OPUS);
    assert_eq!(oc.autonomy, [Autonomy::Autonomous]);
    assert_eq!(oc.disabled_reason, None);
    for model in &oc.model_options {
        assert!(
            model.efforts.windows(2).all(|w| w[0] < w[1]),
            "{}",
            model.id
        );
        assert!(!model.fast && !model.plan_mode, "{}", model.id);
    }
    // The switch, and a person who holds a restricted class, disable it with a reason.
    fx.set("threads.opencode_enabled", json!(false)).await;
    let off = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let oc = off
        .agents
        .iter()
        .find(|a| a.agent == ThreadAgent::Opencode)
        .unwrap();
    assert_eq!(
        oc.disabled_reason.as_deref(),
        Some("An administrator has turned OpenCode off.")
    );
    fx.set("threads.opencode_enabled", json!(true)).await;
    let cx = fx.cx(with_classes(member(2), &[DataClass::Revenue]));
    let held = fx.service.options(&cx).await.unwrap();
    let oc = held
        .agents
        .iter()
        .find(|a| a.agent == ThreadAgent::Opencode)
        .unwrap();
    assert_eq!(oc.disabled_reason.as_deref(), Some(RESTRICTED));
}

#[tokio::test]
async fn create_and_patch_follow_the_opencode_rules() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x", "agent": "opencode"})))
        .await
        .unwrap();
    assert_eq!(t.summary.agent, ThreadAgent::Opencode);
    assert_eq!(t.model, OPUS);
    for (body, at, message) in [
        (
            json!({"autonomy": "ask"}),
            "/autonomy",
            "OpenCode runs with full access only.",
        ),
        (
            json!({"autonomy": "auto"}),
            "/autonomy",
            "Approve for me is available only for Claude Code.",
        ),
        (
            json!({"plan_first": true, "message": "plan it"}),
            "/plan_first",
            "Plan first is available only for Claude Code.",
        ),
    ] {
        let mut body = body;
        body["goal"] = "x".into();
        body["agent"] = "opencode".into();
        let e = fx
            .service
            .create(&cx, input(body.clone()))
            .await
            .unwrap_err();
        assert_eq!(
            invalid_at(&e),
            [(at.to_owned(), message.to_owned())],
            "{body}"
        );
    }
    // A model changes only within its vendor, both ways.
    let model = |m: &str| ThreadPatch {
        model: Some(m.to_owned()),
        ..ThreadPatch::default()
    };
    let e = fx
        .service
        .update(&cx, &t.summary.key, model(SOL), None)
        .await
        .unwrap_err();
    assert_eq!(invalid_at(&e)[0].0, "/model");
    let same = fx
        .service
        .update(&cx, &t.summary.key, model(SONNET), None)
        .await
        .unwrap();
    assert_eq!(same.model, SONNET);
    let openai = fx
        .service
        .create(&cx, input(opencode("y", SOL)))
        .await
        .unwrap();
    let e = fx
        .service
        .update(&cx, &openai.summary.key, model(OPUS), None)
        .await
        .unwrap_err();
    assert_eq!(
        invalid_at(&e),
        [(
            "/model".to_owned(),
            "OpenCode cannot switch between Anthropic and OpenAI models in a thread. Start a new thread for the other model.".to_owned()
        )]
    );
    // The switch refuses it outright.
    fx.set("threads.opencode_enabled", json!(false)).await;
    let e = fx
        .service
        .create(&cx, input(opencode("z", OPUS)))
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::AgentUnavailable);
}

#[tokio::test]
async fn opencode_can_be_the_default_agent_while_it_is_enabled() {
    let fx = Fx::new().await;
    fx.set("threads.default_agent", json!("opencode")).await;
    let t = fx.start("default").await;
    assert_eq!(t.summary.agent, ThreadAgent::Opencode);
    fx.set("threads.opencode_enabled", json!(false)).await;
    let t = fx.start("fallback").await;
    assert_eq!(t.summary.agent, ThreadAgent::Claude);
    let options = fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(options.default_agent, ThreadAgent::Claude);
}

#[tokio::test]
async fn the_created_event_is_version_2_and_names_opencode() {
    let fx = Fx::new().await;
    fx.service
        .create(&fx.cx(member(1)), input(opencode("x", OPUS)))
        .await
        .unwrap();
    let (version, agent): (i16, String) = sqlx::query_as(
        "SELECT schema_version, payload ->> 'agent' FROM events.outbox WHERE type = 'threads.thread.created'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!((version, agent.as_str()), (2, "opencode"));
}

#[tokio::test]
async fn a_holder_of_a_restricted_class_cannot_start_or_take_over_opencode() {
    let fx = Fx::new().await;
    fx.hold(2, DataClass::Revenue).await;
    let holder = fx.cx(with_classes(member(2), &[DataClass::Revenue]));
    let e = fx
        .service
        .create(&holder, input(opencode("numbers", OPUS)))
        .await
        .unwrap_err();
    assert_eq!(
        invalid_at(&e),
        [("/agent".to_owned(), RESTRICTED.to_owned())]
    );
    // A Claude thread is still theirs to start.
    fx.service
        .create(&holder, input(json!({"goal": "numbers"})))
        .await
        .unwrap();
    // An OpenCode thread is never handed to them.
    let mine = fx
        .service
        .create(&fx.cx(member(1)), input(opencode("work", OPUS)))
        .await
        .unwrap();
    let e = fx
        .service
        .request_handover(
            &fx.cx(member(1)),
            &mine.summary.key,
            RequestHandover { to: user(2) },
        )
        .await
        .unwrap_err();
    assert_eq!(invalid_at(&e), [("/to".to_owned(), RESTRICTED.to_owned())]);
}

pub(super) async fn live_grant_classes(fx: &Fx, sandbox: &str) -> Vec<String> {
    let grant = fx
        .deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), sandbox)
        .await
        .unwrap();
    let mut classes: Vec<String> = grant
        .data_classes
        .iter()
        .map(|c| c.as_str().to_owned())
        .collect();
    classes.sort_unstable();
    classes
}

#[tokio::test]
async fn a_class_gained_while_opencode_runs_never_reaches_its_grant_and_stops_it() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let oc = fx
        .service
        .create(&cx, input(opencode("oc", OPUS)))
        .await
        .unwrap();
    let claude = fx
        .service
        .create(&cx, input(json!({"goal": "cc"})))
        .await
        .unwrap();
    let (oc_box, claude_box) = (
        oc.summary.key.to_lowercase(),
        claude.summary.key.to_lowercase(),
    );
    assert!(live_grant_classes(&fx, &oc_box).await.is_empty());
    let released_before = fx.leases.released.lock().unwrap().len();
    // The owner gains a class while both drivers and leases are active.
    fx.hold(1, DataClass::Revenue).await;
    grants::renew(&fx.deps).await.unwrap();
    assert!(
        live_grant_classes(&fx, &oc_box).await.is_empty(),
        "an OpenCode grant never carries a restricted class"
    );
    assert_eq!(live_grant_classes(&fx, &claude_box).await, ["revenue"]);
    // The OpenCode thread is suspended with its reason and note; its seat is released (the
    // sandbox scrubs the key before the lease frees), the Claude thread runs on.
    let status: String = sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
        .bind(num(&oc.summary.key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "suspended");
    let released = fx.leases.released.lock().unwrap().clone();
    assert!(
        released[released_before..]
            .iter()
            .any(|(thread, _)| *thread == oc.summary.id),
        "{released:?}"
    );
    let suspended = fx.events("threads.thread.suspended").await;
    assert_eq!(suspended.len(), 1);
    let note: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.event e JOIN threads.thread t ON t.id = e.thread_id
         WHERE t.number = $1 AND e.kind = 'system' AND e.payload ->> 'code' = 'endpoint_data_class'",
    )
    .bind(num(&oc.summary.key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(note, 1);
    let claude_status: String =
        sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
            .bind(num(&claude.summary.key))
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_ne!(claude_status, "suspended");
    // A second pass changes nothing more.
    grants::renew(&fx.deps).await.unwrap();
    assert_eq!(fx.events("threads.thread.suspended").await.len(), 1);
}

#[tokio::test]
async fn opencode_leases_only_its_models_vendor_api_key() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    api_key_account(&fx, BucketProvider::AnthropicApi, ANTHROPIC_KEY).await;
    let cx = fx.cx(member(1));
    // No OpenAI key yet: the OpenAI model is refused, and says why (OS5b-1 D3).
    let e = fx
        .service
        .create(&cx, input(opencode("sol", SOL)))
        .await
        .unwrap_err();
    assert_eq!(
        invalid_at(&e),
        [(
            "/model".to_owned(),
            "No OpenAI API key is connected.".to_owned()
        )]
    );
    // An API key never serves Claude Code: it has no account (OS5b-1 D5).
    let e = fx
        .service
        .create(&cx, input(json!({"goal": "cc", "agent": "claude"})))
        .await
        .unwrap_err();
    assert_eq!(invalid_at(&e)[0].0, "/agent", "{e:?}");
    let opus = fx
        .service
        .create(&cx, input(opencode("opus", OPUS)))
        .await
        .unwrap();
    assert_eq!(opus.summary.status, ThreadStatus::Provisioning);
    assert_eq!(
        fx.seat_label(&opus.summary.key).await,
        "Anthropic API key 1"
    );
    let d = deliver_seat(&fx.deps, &opus.summary.key, 1).await.unwrap();
    assert_eq!(d.credential_type, CredentialType::AnthropicApiKey);
    assert_eq!(d.secret.expose(), ANTHROPIC_KEY);
    // Options: each OpenCode model carries its own line.
    let options = fx.service.options(&cx).await.unwrap();
    let oc = options
        .agents
        .iter()
        .find(|a| a.agent == ThreadAgent::Opencode)
        .unwrap();
    let line = |id: &str| {
        oc.model_options
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.capacity.clone())
            .unwrap()
    };
    assert!(line(SOL).would_queue, "no OpenAI key");
    assert_eq!(
        oc.model_options
            .iter()
            .find(|m| m.id == SOL)
            .and_then(|m| m.unavailable_reason.as_deref()),
        Some("No OpenAI API key is connected.")
    );
    assert_eq!(options.capacity[&ThreadAgent::Opencode], line(OPUS));
    // An OpenAI key serves the OpenAI model.
    api_key_account(&fx, BucketProvider::OpenaiApi, OPENAI_KEY).await;
    let later = fx
        .service
        .create(&cx, input(opencode("sol 2", SOL)))
        .await
        .unwrap();
    assert_eq!(later.summary.status, ThreadStatus::Provisioning);
    assert_eq!(fx.seat_label(&later.summary.key).await, "OpenAI API key 1");
}

#[tokio::test]
async fn api_key_accounts_are_checked_and_never_written_back_or_delivered_to_restricted_threads() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let b = api_key_account(&fx, BucketProvider::AnthropicApi, ANTHROPIC_KEY).await;
    assert_eq!(b.plan, "API key");
    assert_eq!(b.label, "Anthropic API key 1");
    assert_eq!(b.slots, 2);
    assert_eq!(b.account_email, None);
    for (credential_type, secret, at) in [
        (
            CredentialType::AnthropicApiKey,
            "short",
            "/credential/secret",
        ),
        (
            CredentialType::AnthropicApiKey,
            "sk-ant-api03 fictional key with spaces",
            "/credential/secret",
        ),
        (
            CredentialType::ClaudeOauthToken,
            "sk-ant-oat01-fictional-secret-ZZZZ0000",
            "/credential/credential_type",
        ),
    ] {
        let e = fx
            .pool_service()
            .create_bucket(
                &fx.admin_cx(),
                CreateBucket {
                    label: Some(format!("bad {at}")),
                    provider: BucketProvider::AnthropicApi,
                    plan: None,
                    sharing: BucketSharing::Pooled,
                    holder_id: None,
                    slots: None,
                    account_email: None,
                    credential: Some(SetCredential {
                        credential_type,
                        secret: secret.to_owned(),
                    }),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(invalid_at(&e)[0].0, at, "{secret}");
        let text = format!("{e:?}");
        assert!(!text.contains("fictional"), "the key is never echoed");
    }
    let t = fx
        .service
        .create(&fx.cx(member(1)), input(opencode("x", OPUS)))
        .await
        .unwrap();
    let credential: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM threads.pool_credential WHERE credential_type = 'anthropic_api_key'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let e = write_back(
        &fx.deps,
        CredentialId::from_uuid(credential),
        &t.summary.key,
        1,
        &SeatSecret::new("sk-ant-api03-fictional-key-OTHER0000"),
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(invalid_at(&e)[0].0, "/content");
    // A thread that carries a restricted class never gets the key (the delivery backstop).
    sqlx::query("UPDATE threads.thread SET classes = ARRAY['revenue'] WHERE number = $1")
        .bind(num(&t.summary.key))
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        deliver_seat(&fx.deps, &t.summary.key, 1).await.unwrap_err(),
        ThreadsError::NoEligibleSeat
    );
}

pub async fn ready(fx: &Fx, sandbox_id: &str, capabilities: &[&str]) {
    let r = StateReport {
        epoch: None,
        runner_user: None,
        generation: 1,
        transition: Transition::Attach,
        attempt: 1,
        state: SandboxState::Ready,
        machine: Some(MachineInfo {
            id: "m-fictional-oc".to_owned(),
            address: Some("10.20.0.9".parse().unwrap()),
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
    sandbox::report_state(&fx.deps, sandbox_id, &r)
        .await
        .unwrap();
}

async fn status_detail(fx: &Fx, number: i64) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, failure_detail FROM threads.thread WHERE number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_runner_without_opencode_refuses_it_and_a_fresh_one_decides_at_ready() {
    let fx = Fx::new().await;
    fx.announce("lima", "k8s", "k8s:fx/lima", "unprivileged")
        .await;
    fx.announce("fresh", "k8s", "k8s:fx/fresh", "unprivileged")
        .await;
    let cx = fx.cx(member(1));
    // lima's newest guest announced its capabilities without OpenCode: refused up front.
    let old = fx
        .service
        .create(&cx, input(json!({"goal": "old", "runner": "lima"})))
        .await
        .unwrap();
    ready(
        &fx,
        &old.summary.key.to_lowercase(),
        &["skills_v1", CAPABILITY_OPENCODE_V1],
    )
    .await;
    let mut body = opencode("x", OPUS);
    body["runner"] = "lima".into();
    let e = fx.service.create(&cx, input(body)).await.unwrap_err();
    assert_eq!(
        invalid_at(&e),
        [(
            "/agent".to_owned(),
            "This runner's software is too old for OpenCode threads. Update the runner, or use Claude Code or Codex.".to_owned()
        )]
    );
    // A runner nothing reported on is let through; its ready report decides.
    let mut body = opencode("y", OPUS);
    body["runner"] = "fresh".into();
    let gap = fx.service.create(&cx, input(body.clone())).await.unwrap();
    let ok = fx.service.create(&cx, input(body)).await.unwrap();
    ready(
        &fx,
        &gap.summary.key.to_lowercase(),
        &[CAPABILITY_OPENCODE_V1],
    )
    .await;
    let (status, detail) = status_detail(&fx, num(&gap.summary.key)).await;
    assert_eq!(status, "failed");
    assert_eq!(
        detail.as_deref(),
        Some(
            "this runner's software is too old for OpenCode threads; update the runner (it needs the opencode_v1 and relay_opencode_v1 capabilities)"
        )
    );
    ready(
        &fx,
        &ok.summary.key.to_lowercase(),
        &[CAPABILITY_OPENCODE_V1, CAPABILITY_RELAY_OPENCODE_V1],
    )
    .await;
    assert_eq!(
        status_detail(&fx, num(&ok.summary.key)).await.0,
        "provisioning"
    );
}

#[tokio::test]
async fn session_started_keeps_the_opencode_session_key_for_the_binding() {
    let fx = Fx::new().await;
    let t = fx
        .service
        .create(&fx.cx(member(1)), input(opencode("x", OPUS)))
        .await
        .unwrap();
    let sandbox_id = t.summary.key.to_lowercase();
    sandbox::report_steps(
        &fx.deps,
        &sandbox_id,
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: None,
                finished_at: None,
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    let binding = sandbox::binding(&fx.deps, &sandbox_id).await.unwrap();
    assert_eq!(
        binding.session_id, None,
        "no session before the driver says so"
    );
    let started = |id: &str| {
        ev(
            "system",
            json!({"code": "session.started", "text": "OpenCode session started", "session_id": id}),
        )
    };
    sandbox::ingest(
        &fx.deps,
        &sandbox_id,
        &batch(1, vec![started("ses_fictional0001")]),
    )
    .await
    .unwrap();
    sandbox::ingest(
        &fx.deps,
        &sandbox_id,
        &batch(1, vec![started("ses_fictional0002")]),
    )
    .await
    .unwrap();
    // A new session (a machine that lost its volume started one) replaces the lost one.
    let binding = sandbox::binding(&fx.deps, &sandbox_id).await.unwrap();
    assert_eq!(binding.session_id.as_deref(), Some("ses_fictional0002"));
    // A malformed id is ignored.
    sandbox::ingest(
        &fx.deps,
        &sandbox_id,
        &batch(1, vec![started("not a key!")]),
    )
    .await
    .unwrap();
    let binding = sandbox::binding(&fx.deps, &sandbox_id).await.unwrap();
    assert_eq!(binding.session_id.as_deref(), Some("ses_fictional0002"));
}

#[tokio::test]
async fn a_refused_model_change_puts_the_opencode_thread_back_on_the_settings_in_force() {
    // PR review M1: the driver names the model and effort still in force; the thread shows them.
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut body = opencode("x", OPUS);
    body["effort"] = "high".into();
    let t = fx.service.create(&cx, input(body)).await.unwrap();
    let sandbox_id = t.summary.key.to_lowercase();
    sandbox::report_steps(
        &fx.deps,
        &sandbox_id,
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: None,
                finished_at: None,
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    let changed = fx
        .service
        .update(
            &cx,
            &t.summary.key,
            ThreadPatch {
                model: Some(SONNET.to_owned()),
                effort: Some(Some(wrapt_threads_api::Effort::Low)),
                ..ThreadPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(changed.model, SONNET);
    let refused = |data: Value| ev("system", data);
    sandbox::ingest(
        &fx.deps,
        &sandbox_id,
        &batch(
            1,
            vec![refused(json!({"code": "model.refused", "model": OPUS, "effort": "high", "fast": false,
                "text": "OpenCode did not take anthropic/claude-sonnet-5-5 at effort low: refused; anthropic/claude-opus-5-5 stays on."}))],
        ),
    )
    .await
    .unwrap();
    let now = fx.service.get(&cx, &t.summary.key).await.unwrap();
    assert_eq!(now.model, OPUS);
    assert_eq!(now.effort, Some(wrapt_threads_api::Effort::High));
    // A refusal that names no effort leaves the model's default.
    sandbox::ingest(
        &fx.deps,
        &sandbox_id,
        &batch(
            1,
            vec![refused(
                json!({"code": "model.refused", "model": SONNET, "fast": false, "text": "refused"}),
            )],
        ),
    )
    .await
    .unwrap();
    let now = fx.service.get(&cx, &t.summary.key).await.unwrap();
    assert_eq!((now.model.as_str(), now.effort), (SONNET, None));
}
