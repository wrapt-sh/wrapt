//! Who can start a thread with which agent (OS5b-1, plan `2026-12-10-threads-model-picker-providers`
//! D3, D4, D5, D7): the connection state of the pool, the options' `unavailable`, order and
//! defaults, the host runner's own catalog, OpenCode's per-vendor models,
//! and the create and patch checks. Every account, key and model is fictional.

use serde_json::{Value, json};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CAPABILITY_EFFORT_DEFAULT_V1, CAPABILITY_MODEL_CONTROLS_V1, CAPABILITY_RELAY_MODEL_CONTROLS_V1,
};
use wrapt_threads_api::{
    AgentOption, AgentUnavailableCode, BucketProvider, BucketSharing, CreateBucket, CredentialType,
    Effort, PoolBucket, SetCredential, ThreadAgent, ThreadOptions, ThreadPatch, ThreadStatus,
    ThreadsError,
};

use super::stream::{batch, ev, live};
use super::support::*;

const ANTHROPIC_KEY: &str = "sk-ant-api03-fictional-key-AAAA1111";
const OPENAI_KEY: &str = "sk-proj-fictional-key-BBBB2222";
const MANAGED: &str = "managed-local";
const OPUS: &str = "claude-opus-5-5";
const SOL: &str = "gpt-6.1-sol";

/// An account of `provider` with a live credential.
pub async fn account(
    fx: &Fx,
    label: &str,
    provider: BucketProvider,
    sharing: BucketSharing,
    holder: Option<u128>,
) -> PoolBucket {
    let (credential_type, secret) = match provider {
        BucketProvider::Anthropic => (CredentialType::ClaudeOauthToken, pooling::TOKEN_A),
        BucketProvider::Openai => (CredentialType::CodexAuthJson, pooling::CODEX_JSON),
        BucketProvider::AnthropicApi => (CredentialType::AnthropicApiKey, ANTHROPIC_KEY),
        BucketProvider::OpenaiApi => (CredentialType::OpenaiApiKey, OPENAI_KEY),
    };
    fx.pool_service()
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                label: Some(label.to_owned()),
                provider,
                plan: None,
                sharing,
                holder_id: holder.map(user),
                slots: Some(1),
                account_email: None,
                credential: Some(SetCredential {
                    credential_type,
                    secret: secret.to_owned(),
                }),
            },
        )
        .await
        .unwrap()
}

/// Sets a bucket's status directly (cooling for an hour).
pub async fn status(fx: &Fx, bucket: &PoolBucket, status: &str) {
    sqlx::query(
        "UPDATE threads.capacity_bucket
         SET status = $2, cooling_until = CASE WHEN $2 = 'cooling' THEN $3 ELSE NULL END
         WHERE id = $1",
    )
    .bind(bucket.id.as_uuid())
    .bind(status)
    .bind(plus(fx.now(), 3600))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

pub fn agent(options: &ThreadOptions, agent: ThreadAgent) -> &AgentOption {
    options
        .agents
        .iter()
        .find(|a| a.agent == agent)
        .unwrap_or_else(|| panic!("{agent:?} is listed"))
}

fn code(options: &ThreadOptions, of: ThreadAgent) -> Option<AgentUnavailableCode> {
    agent(options, of).unavailable.as_ref().map(|u| u.code)
}

fn order(options: &ThreadOptions) -> Vec<ThreadAgent> {
    options.agents.iter().map(|a| a.agent).collect()
}

/// `(pointer, code, message)` of a 422.
pub fn field(e: &ThreadsError) -> (String, String, String) {
    match e {
        ThreadsError::Invalid(errors) => (
            errors[0].pointer.clone(),
            errors[0].code.clone(),
            errors[0].message.clone(),
        ),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

async fn options_of(fx: &Fx, n: u128) -> ThreadOptions {
    fx.service.options(&fx.cx(member(n))).await.unwrap()
}

/// The managed local runner's profile (`RunnerOption.local`), enabled and live.
pub async fn managed_local(fx: &Fx) {
    host_profile(fx, MANAGED).await;
}

/// A host runner profile named `name` (the managed one is `managed-local`), enabled and live.
pub async fn host_profile(fx: &Fx, name: &str) {
    let mut deps = fx.deps.clone();
    deps.host_runner_enabled = true;
    wrapt_threads::runner::create_profile(
        &deps,
        &wrapt_threads::runner::NewProfile {
            name: name.to_owned(),
            kind: "host".to_owned(),
            config: json!({"root": "/srv/wp-host"}),
            secret_refs: json!({}),
            capabilities: json!({"docker_in_thread": "none", "isolation": "process"}),
            backend_identity: Some(format!("host:fx/{name}")),
            allowed_for: wrapt_threads_api::AllowedFor::default(),
            enabled: true,
            by: None,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE threads.runner_profile SET enabled = true WHERE name = $1")
        .bind(name)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.live(name).await;
}

/// A model entry as the host catalog stores it.
pub fn model(id: &str, label: &str) -> Value {
    json!({"id": id, "label": label, "efforts": ["low", "medium", "high"], "default_effort": null, "fast": false})
}

/// Writes the host row of `agent` as a successful listing.
pub async fn host_listing(fx: &Fx, agent: &str, models: Value, default_model: Option<&str>) {
    sqlx::query(
        "INSERT INTO threads.agent_catalog (place, agent, models, default_model, version, listed_at, attempted_at)
         VALUES ('host', $1, $2, $3, '9.9.9', $4, $4)
         ON CONFLICT (place, agent) DO UPDATE SET models = EXCLUDED.models,
             default_model = EXCLUDED.default_model, version = EXCLUDED.version,
             listed_at = EXCLUDED.listed_at, attempted_at = EXCLUDED.attempted_at,
             error_code = NULL, error = NULL",
    )
    .bind(agent)
    .bind(models)
    .bind(default_model)
    .bind(fx.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// Writes the host row of `agent` as a failed attempt that never listed.
pub async fn host_failure(fx: &Fx, agent: &str, code: &str) {
    sqlx::query(
        "INSERT INTO threads.agent_catalog (place, agent, attempted_at, error_code, error)
         VALUES ('host', $1, $2, $3, 'claude is not installed on this computer')
         ON CONFLICT (place, agent) DO UPDATE SET attempted_at = EXCLUDED.attempted_at,
             error_code = EXCLUDED.error_code, error = EXCLUDED.error",
    )
    .bind(agent)
    .bind(fx.now())
    .bind(code)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// The owner's case (2026-12-10): only a Codex account. Claude Code is not connected and listed
/// after Codex, Codex lists the catalog's models and is the default, although
/// `threads.default_agent` is `claude`; a Claude thread is refused and none is written.
#[tokio::test]
async fn with_only_a_codex_account_codex_comes_first_and_is_the_default() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    account(
        &fx,
        "codex-pool-01",
        BucketProvider::Openai,
        BucketSharing::Pooled,
        None,
    )
    .await;
    let o = options_of(&fx, 1).await;
    assert_eq!(
        order(&o),
        [
            ThreadAgent::Codex,
            ThreadAgent::Claude,
            ThreadAgent::Opencode
        ]
    );
    assert_eq!(o.default_agent, ThreadAgent::Codex);
    let claude = agent(&o, ThreadAgent::Claude);
    let u = claude
        .unavailable
        .clone()
        .expect("Claude Code is unavailable");
    assert_eq!(u.code, AgentUnavailableCode::NotConnected);
    assert_eq!(u.reason, "Not connected");
    assert_eq!(
        u.detail,
        "Ask an administrator to connect a Claude account."
    );
    assert_eq!(u.href, None, "a member is never sent to an admin page");
    assert_eq!(claude.disabled_reason.as_deref(), Some(u.detail.as_str()));
    // Its models are still listed.
    assert!(
        claude.models.iter().any(|m| m == OPUS),
        "{:?}",
        claude.models
    );
    let codex = agent(&o, ThreadAgent::Codex);
    assert_eq!(codex.unavailable, None);
    assert_eq!(codex.disabled_reason, None);
    assert!(codex.models.iter().any(|m| m == SOL), "{:?}", codex.models);
    assert_eq!(codex.default_model, SOL);
    assert!(codex.models_version.is_some());
    assert_eq!(
        code(&o, ThreadAgent::Opencode),
        Some(AgentUnavailableCode::NotConnected)
    );
    // An administrator is told where to connect one.
    let admin = fx.service.options(&fx.admin_cx()).await.unwrap();
    let u = agent(&admin, ThreadAgent::Claude)
        .unavailable
        .clone()
        .unwrap();
    assert_eq!(u.detail, "Connect a Claude account in AI accounts.");
    assert_eq!(u.href.as_deref(), Some("/admin/threads.pool"));

    let e = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "agent": "claude"})),
        )
        .await
        .unwrap_err();
    assert_eq!(
        field(&e),
        (
            "/agent".to_owned(),
            "not_connected".to_owned(),
            "Ask an administrator to connect a Claude account.".to_owned()
        )
    );
    assert_eq!(fx.thread_count().await, 0);
    // With no agent named, the thread runs the connected one.
    let t = fx
        .service
        .create(&fx.cx(member(1)), start_input("y"))
        .await
        .unwrap();
    assert_eq!(t.summary.agent, ThreadAgent::Codex);
    assert_eq!(t.model, SOL);
}

#[tokio::test]
async fn the_configured_default_agent_wins_only_while_it_is_usable() {
    let fx = Fx::with_pool().await;
    fx.set("threads.default_agent", json!("codex")).await;
    account(
        &fx,
        "claude-seat-01",
        BucketProvider::Anthropic,
        BucketSharing::Personal,
        Some(1),
    )
    .await;
    let o = options_of(&fx, 1).await;
    assert_eq!(o.default_agent, ThreadAgent::Claude);
    assert_eq!(order(&o)[0], ThreadAgent::Claude);
    let t = fx.start("default").await;
    assert_eq!(t.summary.agent, ThreadAgent::Claude);
    // Nothing usable: the setting stays the default, and the picker says why.
    let other = options_of(&fx, 2).await;
    assert_eq!(other.default_agent, ThreadAgent::Codex);
    assert_eq!(
        order(&other),
        [
            ThreadAgent::Claude,
            ThreadAgent::Codex,
            ThreadAgent::Opencode
        ]
    );
}

#[tokio::test]
async fn the_connection_state_follows_the_accounts_a_person_may_use() {
    let fx = Fx::with_pool().await;
    assert_eq!(
        code(&options_of(&fx, 1).await, ThreadAgent::Claude),
        Some(AgentUnavailableCode::NotConnected),
        "no account"
    );
    // Another person's own seat does not count.
    let seat = account(
        &fx,
        "claude-seat-02",
        BucketProvider::Anthropic,
        BucketSharing::Personal,
        Some(2),
    )
    .await;
    assert_eq!(
        code(&options_of(&fx, 1).await, ThreadAgent::Claude),
        Some(AgentUnavailableCode::NotConnected)
    );
    assert_eq!(code(&options_of(&fx, 2).await, ThreadAgent::Claude), None);
    for (state, expected) in [
        ("cooling", None),
        ("unhealthy", Some(AgentUnavailableCode::SignInExpired)),
        ("disabled", Some(AgentUnavailableCode::NotConnected)),
        ("draining", Some(AgentUnavailableCode::NotConnected)),
        ("ok", None),
    ] {
        status(&fx, &seat, state).await;
        assert_eq!(
            code(&options_of(&fx, 2).await, ThreadAgent::Claude),
            expected,
            "{state}"
        );
    }
    status(&fx, &seat, "unhealthy").await;
    let u = agent(&options_of(&fx, 2).await, ThreadAgent::Claude)
        .unavailable
        .clone()
        .unwrap();
    assert_eq!(u.reason, "Sign-in expired");
    assert_eq!(
        u.detail,
        "Claude refused the account's sign-in. Ask an administrator to sign in again."
    );
    // A revoked credential is no account.
    sqlx::query("UPDATE threads.pool_credential SET revoked_at = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        code(&options_of(&fx, 2).await, ThreadAgent::Claude),
        Some(AgentUnavailableCode::NotConnected)
    );
    // A pooled account counts before an administrator accepted pooling (THR-FR-124 says what
    // to do then).
    account(
        &fx,
        "claude-pool-01",
        BucketProvider::Anthropic,
        BucketSharing::Pooled,
        None,
    )
    .await;
    assert_eq!(code(&options_of(&fx, 1).await, ThreadAgent::Claude), None);
    // OpenCode is connected with either vendor's key.
    assert_eq!(
        code(&options_of(&fx, 1).await, ThreadAgent::Opencode),
        Some(AgentUnavailableCode::NotConnected)
    );
    account(
        &fx,
        "openai-key-01",
        BucketProvider::OpenaiApi,
        BucketSharing::Pooled,
        None,
    )
    .await;
    assert_eq!(code(&options_of(&fx, 1).await, ThreadAgent::Opencode), None);
}

/// Review M4: OpenCode lists every model; the ones of a vendor the viewer has no key of carry the
/// reason, and the default is the connected vendor's.
#[tokio::test]
async fn opencode_marks_the_models_of_a_vendor_without_a_key_and_defaults_to_a_connected_one() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let key = account(
        &fx,
        "anthropic-key-01",
        BucketProvider::AnthropicApi,
        BucketSharing::Pooled,
        None,
    )
    .await;
    let o = options_of(&fx, 1).await;
    let oc = agent(&o, ThreadAgent::Opencode);
    assert_eq!(oc.unavailable, None);
    assert_eq!(oc.default_model, "anthropic/claude-opus-5-5");
    assert!(oc.models.iter().any(|m| m == "openai/gpt-6.1-sol"));
    for m in &oc.model_options {
        if m.id.starts_with("openai/") {
            assert_eq!(
                m.unavailable_reason.as_deref(),
                Some("No OpenAI API key is connected."),
                "{}",
                m.id
            );
        } else {
            assert_eq!(m.unavailable_reason, None, "{}", m.id);
        }
    }
    // A model of the vendor without a key is refused at create.
    let e = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "agent": "opencode", "model": "openai/gpt-6.1-sol"})),
        )
        .await
        .unwrap_err();
    assert_eq!(
        field(&e),
        (
            "/model".to_owned(),
            "invalid_value".to_owned(),
            "No OpenAI API key is connected.".to_owned()
        )
    );
    // Only an OpenAI key: an OpenAI model is the default.
    status(&fx, &key, "disabled").await;
    account(
        &fx,
        "openai-key-01",
        BucketProvider::OpenaiApi,
        BucketSharing::Pooled,
        None,
    )
    .await;
    let o = options_of(&fx, 1).await;
    let oc = agent(&o, ThreadAgent::Opencode);
    assert_eq!(oc.default_model, "openai/gpt-6.1-sol");
    let opus = oc
        .model_options
        .iter()
        .find(|m| m.id == "anthropic/claude-opus-5-5")
        .unwrap();
    assert_eq!(
        opus.unavailable_reason.as_deref(),
        Some("No Anthropic API key is connected.")
    );
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "agent": "opencode"})),
        )
        .await
        .unwrap();
    assert_eq!(t.model, "openai/gpt-6.1-sol");
}

/// Review M3: the host's `cli_not_found` is the host's alone; the options carry it in `host`, and
/// only when the host runner is listed.
#[tokio::test]
async fn a_missing_cli_on_this_computer_is_reported_for_the_host_runner_only() {
    let fx = Fx::new().await;
    host_failure(&fx, "claude", "cli_not_found").await;
    let o = options_of(&fx, 1).await;
    assert_eq!(agent(&o, ThreadAgent::Claude).host, None, "no host runner");
    managed_local(&fx).await;
    let o = options_of(&fx, 1).await;
    assert!(o.runners.iter().any(|r| r.local));
    let claude = agent(&o, ThreadAgent::Claude);
    assert_eq!(claude.unavailable, None);
    let host = claude
        .host
        .clone()
        .expect("the host listed Claude Code or failed to");
    let u = host.unavailable.expect("not on this computer");
    assert_eq!(u.code, AgentUnavailableCode::CliNotFound);
    assert_eq!(u.reason, "CLI not found");
    assert_eq!(
        u.detail,
        "Claude Code is not installed on this computer. Install it, or ask an administrator to; Wrapt checks again when you open this menu."
    );
    assert_eq!(u.href, None);
    // It never listed: the host uses the image catalog.
    assert_eq!(host.models, claude.models);
    assert_eq!(host.models_listed_at, None);
    assert_eq!(o.default_agent, ThreadAgent::Claude, "the remote default");
    assert_eq!(agent(&o, ThreadAgent::Codex).host, None, "never attempted");
    let admin = fx.service.options(&fx.admin_cx()).await.unwrap();
    let u = agent(&admin, ThreadAgent::Claude)
        .host
        .clone()
        .unwrap()
        .unavailable
        .unwrap();
    assert_eq!(u.href.as_deref(), Some("/admin/threads.runners"));
}

/// PR review M2: every host runner runs on this computer, not only the managed one, so the
/// options carry the host's catalog and its `cli_not_found` for a custom-named host profile too,
/// as create already checks by the profile's kind.
#[tokio::test]
async fn a_custom_host_runner_gets_the_host_catalog_and_its_missing_cli() {
    let fx = Fx::new().await;
    host_profile(&fx, "lab-host").await;
    host_failure(&fx, "claude", "cli_not_found").await;
    host_listing(
        &fx,
        "codex",
        json!([model("gpt-7-nova", "GPT-7 Nova"), model(SOL, "GPT-6.1-Sol")]),
        Some("gpt-7-nova"),
    )
    .await;
    let o = options_of(&fx, 1).await;
    let lab = o.runners.iter().find(|r| r.name == "lab-host").unwrap();
    assert!(!lab.local, "only the managed runner is Worktree");
    let claude = agent(&o, ThreadAgent::Claude)
        .host
        .clone()
        .expect("a host runner is offered");
    assert_eq!(
        claude.unavailable.map(|u| u.code),
        Some(AgentUnavailableCode::CliNotFound)
    );
    let codex = agent(&o, ThreadAgent::Codex).host.clone().unwrap();
    assert_eq!(codex.models, ["gpt-7-nova", SOL]);
    let e = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "agent": "claude", "runner": "lab-host"})),
        )
        .await
        .unwrap_err();
    assert_eq!(field(&e).1, "cli_not_found");
}

/// PR review M3: the host's OpenCode models carry their vendor's capacity line, as the image's do:
/// with the Anthropic key free and the OpenAI key cooling, an OpenAI model queues and an
/// Anthropic one starts now.
#[tokio::test]
async fn host_models_carry_their_vendors_capacity() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    managed_local(&fx).await;
    account(
        &fx,
        "anthropic-key-01",
        BucketProvider::AnthropicApi,
        BucketSharing::Pooled,
        None,
    )
    .await;
    let openai = account(
        &fx,
        "openai-key-01",
        BucketProvider::OpenaiApi,
        BucketSharing::Pooled,
        None,
    )
    .await;
    status(&fx, &openai, "cooling").await;
    host_listing(
        &fx,
        "opencode",
        json!([
            model("anthropic/claude-opus-5-5", "Claude Opus 5.5"),
            model("openai/gpt-6.1-sol", "GPT-6.1 Sol")
        ]),
        None,
    )
    .await;
    let o = options_of(&fx, 1).await;
    let host = agent(&o, ThreadAgent::Opencode).host.clone().unwrap();
    let line = |id: &str| {
        host.model_options
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.capacity.clone())
            .unwrap_or_else(|| panic!("{id} has a capacity line"))
    };
    assert!(
        line("openai/gpt-6.1-sol").would_queue,
        "the OpenAI key is cooling"
    );
    assert!(
        !line("anthropic/claude-opus-5-5").would_queue,
        "the Anthropic key is free"
    );
}

#[tokio::test]
async fn a_host_listing_shows_in_the_host_models_only() {
    let fx = Fx::new().await;
    managed_local(&fx).await;
    host_listing(
        &fx,
        "claude",
        json!([
            model("claude-opus-6-0", "Opus 6.0"),
            model(OPUS, "Opus 5.5")
        ]),
        Some("claude-opus-6-0"),
    )
    .await;
    let o = options_of(&fx, 1).await;
    let claude = agent(&o, ThreadAgent::Claude);
    let host = claude.host.clone().unwrap();
    assert_eq!(host.unavailable, None);
    assert_eq!(host.models, ["claude-opus-6-0", OPUS]);
    assert_eq!(host.default_model, "claude-opus-6-0");
    assert_eq!(host.models_version.as_deref(), Some("9.9.9"));
    assert!(host.models_listed_at.is_some());
    assert!(
        host.model_options[0].plan_mode,
        "plan first is Claude Code's"
    );
    assert!(!claude.models.iter().any(|m| m == "claude-opus-6-0"));
    assert_eq!(claude.default_model, OPUS);
}

/// Review M3, both directions, and a model only one place lists.
#[tokio::test]
async fn create_checks_the_cli_and_the_models_of_the_place_it_resolves() {
    let fx = Fx::new().await;
    managed_local(&fx).await;
    host_failure(&fx, "claude", "cli_not_found").await;
    host_listing(
        &fx,
        "codex",
        json!([model("gpt-7-nova", "GPT-7 Nova"), model(SOL, "GPT-6.1-Sol")]),
        Some(SOL),
    )
    .await;
    // The instance default is the host runner; the project's default is the remote one.
    fx.set("threads.default_runner", json!(MANAGED)).await;
    sqlx::query(
        "INSERT INTO threads.project_setting (platform_project_id, default_runner) VALUES ($1, 'default')",
    )
    .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let cx = fx.cx(member(1));
    let remote = fx
        .service
        .create(&cx, input(json!({"goal": "x", "agent": "claude"})))
        .await
        .unwrap();
    assert_eq!(remote.summary.agent, ThreadAgent::Claude);
    let e = fx
        .service
        .create(
            &cx,
            input(json!({"goal": "x", "agent": "claude", "runner": MANAGED})),
        )
        .await
        .unwrap_err();
    let (pointer, code, message) = field(&e);
    assert_eq!(
        (pointer.as_str(), code.as_str()),
        ("/agent", "cli_not_found")
    );
    assert!(
        message.starts_with("Claude Code is not installed"),
        "{message}"
    );
    let defaulted = fx
        .service
        .create(&cx, input(json!({"goal": "x", "runner": MANAGED})))
        .await
        .unwrap();
    assert_eq!(defaulted.summary.agent, ThreadAgent::Codex);
    // A model only the host lists starts there, and nowhere else, with the efforts it lists.
    fx.service
        .create(
            &cx,
            input(json!({"goal": "x", "agent": "codex", "model": "gpt-7-nova", "runner": MANAGED})),
        )
        .await
        .unwrap();
    let e = fx
        .service
        .create(
            &cx,
            input(json!({"goal": "x", "agent": "codex", "model": "gpt-7-nova", "effort": "max", "runner": MANAGED})),
        )
        .await
        .unwrap_err();
    assert_eq!(field(&e).0, "/effort");
    let e = fx
        .service
        .create(
            &cx,
            input(
                json!({"goal": "x", "agent": "codex", "model": "gpt-7-nova", "runner": "default"}),
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(field(&e).0, "/model");
}

#[tokio::test]
async fn an_account_whose_sign_in_was_refused_refuses_the_thread_and_busy_ones_queue() {
    let fx = Fx::with_pool().await;
    let seat = account(
        &fx,
        "claude-seat-01",
        BucketProvider::Anthropic,
        BucketSharing::Personal,
        Some(1),
    )
    .await;
    status(&fx, &seat, "unhealthy").await;
    let e = fx
        .service
        .create(&fx.cx(member(1)), start_input("x"))
        .await
        .unwrap_err();
    assert_eq!(
        field(&e),
        (
            "/agent".to_owned(),
            "sign_in_expired".to_owned(),
            "Claude refused the account's sign-in. Ask an administrator to sign in again."
                .to_owned()
        )
    );
    assert_eq!(fx.thread_count().await, 0);
    // Cooling queues until it resets.
    status(&fx, &seat, "cooling").await;
    let t = fx.start("cooling").await;
    assert_eq!(t.summary.status, ThreadStatus::Queued);
    // A busy account queues too.
    status(&fx, &seat, "ok").await;
    let first = fx.start("takes the slot").await;
    assert_ne!(first.summary.status, ThreadStatus::Queued);
    let busy = fx.start("busy").await;
    assert_eq!(busy.summary.status, ThreadStatus::Queued);
}

/// Review M4: patch checks the catalog of the thread's place, never the caller's accounts.
#[tokio::test]
async fn an_administrator_without_the_owners_account_manages_the_owners_thread() {
    let fx = Fx::with_pool().await;
    let seat = account(
        &fx,
        "claude-seat-01",
        BucketProvider::Anthropic,
        BucketSharing::Personal,
        Some(1),
    )
    .await;
    let t = fx.start("owned").await;
    let patch = ThreadPatch {
        model: Some("claude-sonnet-5-5".to_owned()),
        effort: Some(Some(Effort::High)),
        ..ThreadPatch::default()
    };
    let r = fx
        .service
        .update(&fx.admin_cx(), &t.summary.key, patch, None)
        .await
        .unwrap();
    assert_eq!(r.model, "claude-sonnet-5-5");
    status(&fx, &seat, "draining").await;
    let r = fx
        .service
        .update(
            &fx.cx(member(1)),
            &t.summary.key,
            ThreadPatch {
                effort: Some(Some(Effort::Low)),
                ..ThreadPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.effort, Some(Effort::Low));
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

/// The `set_model` commands of thread `key`, in order.
async fn set_models(fx: &Fx, key: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT c.payload FROM threads.driver_command c JOIN threads.thread t ON t.id = c.thread_id
         WHERE c.kind = 'set_model' AND t.number = $1 ORDER BY c.seq",
    )
    .bind(number_of(key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

/// Review M1: Claude has no known default effort, so `effort: null` sends no effort, and only to
/// a machine whose driver clears it (`effort_default_v1`); Codex keeps sending its known default.
#[tokio::test]
async fn a_null_effort_needs_effort_default_v1_on_claude_and_codex_sends_its_default() {
    let fx = Fx::new().await;
    // Room for the second thread to start.
    fx.set("threads.loop_reserved", json!(0)).await;
    let key = live(&fx).await;
    announce(
        &fx,
        &key,
        &[
            CAPABILITY_MODEL_CONTROLS_V1,
            CAPABILITY_RELAY_MODEL_CONTROLS_V1,
        ],
    )
    .await;
    let cx = fx.cx(member(1));
    let effort = |e: Option<Effort>| ThreadPatch {
        effort: Some(e),
        ..ThreadPatch::default()
    };
    fx.service
        .update(&cx, &key, effort(Some(Effort::High)), None)
        .await
        .unwrap();
    let e = fx
        .service
        .update(&cx, &key, effort(None), None)
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::GuestOutdated);
    announce(
        &fx,
        &key,
        &[
            CAPABILITY_MODEL_CONTROLS_V1,
            CAPABILITY_RELAY_MODEL_CONTROLS_V1,
            CAPABILITY_EFFORT_DEFAULT_V1,
        ],
    )
    .await;
    let r = fx
        .service
        .update(&cx, &key, effort(None), None)
        .await
        .unwrap();
    assert_eq!(r.effort, None);
    let sent = set_models(&fx, &key).await;
    assert_eq!(sent.last().unwrap(), &json!({"model": OPUS, "fast": false}));

    // A Codex thread is told its model's known default.
    let codex = fx
        .service
        .create(
            &cx,
            input(json!({"goal": "c", "agent": "codex", "effort": "high"})),
        )
        .await
        .unwrap();
    let codex_key = codex.summary.key.clone();
    let sandbox_id = format!("th-{}", number_of(&codex_key));
    sandbox::report_steps(
        &fx.deps,
        &sandbox_id,
        &wrapt_threads_api::internal::StepReport {
            epoch: None,
            generation: 1,
            steps: vec![wrapt_threads_api::internal::StepItem {
                key: "start_agent".to_owned(),
                state: wrapt_threads_api::StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    announce(
        &fx,
        &codex_key,
        &[
            CAPABILITY_MODEL_CONTROLS_V1,
            CAPABILITY_RELAY_MODEL_CONTROLS_V1,
        ],
    )
    .await;
    fx.service
        .update(&cx, &codex_key, effort(None), None)
        .await
        .unwrap();
    let sent = set_models(&fx, &codex_key).await;
    assert_eq!(
        sent.last().unwrap(),
        &json!({"model": SOL, "effort": "low", "fast": false})
    );
}

/// The refused-setting report names a model the thread's catalog knows (ADR-0052, D6).
#[tokio::test]
async fn model_refused_accepts_only_known_models_with_their_settings() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    let refused = |data: Value| {
        let fx = &fx;
        async move {
            sandbox::ingest(&fx.deps, "th-1", &batch(1, vec![ev("system", data)]))
                .await
                .unwrap();
        }
    };
    refused(json!({"code": "model.refused", "text": "x", "model": "claude-haiku-5-5", "effort": "low", "fast": false})).await;
    let t = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(
        (t.model.as_str(), t.effort),
        ("claude-haiku-5-5", Some(Effort::Low))
    );
    refused(
        json!({"code": "model.refused", "text": "x", "model": "claude-unknown-9", "fast": false}),
    )
    .await;
    assert_eq!(
        fx.service.get(&fx.cx(member(1)), &key).await.unwrap().model,
        "claude-haiku-5-5"
    );
}
