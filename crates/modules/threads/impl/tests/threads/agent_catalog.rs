//! The model catalogs (OS5b-1, plan `2026-12-10-threads-model-picker-providers` D1, D2, D5, D6):
//! the host's listings in `threads.agent_catalog`, the image catalog from the pinned file, retired
//! models, the server's bounds, the refresh job and the options' nudge. Every model
//! and version is fictional.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Notify;
use wrapt_threads::agent_catalog::{self, AgentCatalogSource, CatalogOutcome};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CAPABILITY_EFFORT_DEFAULT_V1, CAPABILITY_MODEL_CONTROLS_V1, CAPABILITY_RELAY_MODEL_CONTROLS_V1,
};
use wrapt_threads_api::{AgentCheck, Effort, ThreadAgent, ThreadPatch, ThreadsError};

use super::agent_availability::{agent, field, managed_local};
use super::stream::{batch, ev, live};
use super::support::*;

const OLD: &str = "claude-opus-4-8";
const OPUS: &str = "claude-opus-5-5";

/// Holds the next listing of one agent: says that it started, then waits to be let go.
type Gate = (ThreadAgent, Arc<Notify>, Arc<Notify>);

/// A catalog source the tests steer; it records which agents were listed.
#[derive(Default)]
struct FakeSource {
    answers: Mutex<BTreeMap<ThreadAgent, CatalogOutcome>>,
    calls: Mutex<Vec<ThreadAgent>>,
    gate: Mutex<Option<Gate>>,
}

#[async_trait]
impl AgentCatalogSource for FakeSource {
    async fn list(&self, agent: ThreadAgent) -> CatalogOutcome {
        self.calls.lock().unwrap().push(agent);
        let gate = {
            let mut held = self.gate.lock().unwrap();
            held.take_if(|(gated, _, _)| *gated == agent)
        };
        if let Some((_, started, go)) = gate {
            started.notify_one();
            go.notified().await;
        }
        self.answers
            .lock()
            .unwrap()
            .get(&agent)
            .cloned()
            .unwrap_or(CatalogOutcome::Unavailable)
    }
}

fn entry(id: &str, label: &str) -> Value {
    json!({"id": id, "label": label, "efforts": ["low", "medium", "high", "xhigh", "max"], "default_effort": null, "fast": true})
}

fn listing(agent: &str, models: Vec<Value>, default_model: Option<&str>) -> CatalogOutcome {
    CatalogOutcome::Listed(json!({
        "v": 1, "agent": agent, "version": "2.1.400", "default_model": default_model,
        "models": Value::Array(models)
    }))
}

async fn apply(fx: &Fx, agent: ThreadAgent, outcome: CatalogOutcome) {
    agent_catalog::apply(&fx.deps, agent, outcome)
        .await
        .unwrap();
}

/// `(models, listed_at is set, error_code, error)` of the host row of `agent`.
async fn row(fx: &Fx, agent: &str) -> (Value, bool, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT models, listed_at IS NOT NULL, error_code, error FROM threads.agent_catalog
         WHERE place = 'host' AND agent = $1",
    )
    .bind(agent)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

fn ids(models: &Value, retired: bool) -> Vec<String> {
    models
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["retired_at"].is_string() == retired)
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn host_models(fx: &Fx) -> Vec<String> {
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    agent(&o, ThreadAgent::Claude).host.clone().unwrap().models
}

#[tokio::test]
async fn a_host_listing_never_changes_the_image_catalog() {
    let fx = Fx::new().await;
    managed_local(&fx).await;
    let before = fx.service.options(&fx.cx(member(1))).await.unwrap();
    apply(
        &fx,
        ThreadAgent::Claude,
        listing("claude", vec![entry("claude-opus-6-0", "Opus 6.0")], None),
    )
    .await;
    let after = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let (b, a) = (
        agent(&before, ThreadAgent::Claude),
        agent(&after, ThreadAgent::Claude),
    );
    assert_eq!(a.models, b.models);
    assert_eq!(a.model_options, b.model_options);
    assert_eq!(a.default_model, b.default_model);
    assert_eq!(a.models_version, b.models_version);
    let host = a.host.clone().unwrap();
    assert_eq!(host.models, ["claude-opus-6-0"]);
    assert_eq!(
        host.default_model, "claude-opus-6-0",
        "the first listed one"
    );
    assert_eq!(host.models_version.as_deref(), Some("2.1.400"));
}

#[tokio::test]
async fn a_failure_keeps_the_last_good_list_and_records_the_code() {
    let fx = Fx::new().await;
    apply(
        &fx,
        ThreadAgent::Claude,
        listing("claude", vec![entry(OPUS, "Opus 5.5")], Some(OPUS)),
    )
    .await;
    apply(
        &fx,
        ThreadAgent::Claude,
        CatalogOutcome::CliNotFound("claude is not installed on this computer".to_owned()),
    )
    .await;
    let (models, listed, code, error) = row(&fx, "claude").await;
    assert_eq!(ids(&models, false), [OPUS]);
    assert!(listed);
    assert_eq!(code.as_deref(), Some("cli_not_found"));
    assert_eq!(
        error.as_deref(),
        Some("claude is not installed on this computer")
    );
    // A long, multi-line message is cut to one line of at most 300 characters.
    apply(
        &fx,
        ThreadAgent::Claude,
        CatalogOutcome::Failed(format!("{}\nsecond line", "x".repeat(400))),
    )
    .await;
    let (models, _, code, error) = row(&fx, "claude").await;
    assert_eq!(ids(&models, false), [OPUS]);
    assert_eq!(code.as_deref(), Some("failed"));
    assert_eq!(error.unwrap(), "x".repeat(300));
    // A success clears the error.
    apply(
        &fx,
        ThreadAgent::Claude,
        listing("claude", vec![entry(OPUS, "Opus 5.5")], Some(OPUS)),
    )
    .await;
    let (_, _, code, error) = row(&fx, "claude").await;
    assert_eq!((code, error), (None, None));
    // An agent that never listed records its failure with no models.
    apply(
        &fx,
        ThreadAgent::Codex,
        CatalogOutcome::Failed("timed out".to_owned()),
    )
    .await;
    let (models, listed, code, _) = row(&fx, "codex").await;
    assert_eq!(models, json!([]));
    assert!(!listed);
    assert_eq!(code.as_deref(), Some("failed"));
}

#[tokio::test]
async fn a_listing_that_drops_a_model_retires_it_and_keeps_at_most_300() {
    let fx = Fx::new().await;
    managed_local(&fx).await;
    apply(
        &fx,
        ThreadAgent::Claude,
        listing(
            "claude",
            vec![entry(OLD, "Opus 4.8"), entry(OPUS, "Opus 5.5")],
            Some(OLD),
        ),
    )
    .await;
    fx.advance(60);
    apply(
        &fx,
        ThreadAgent::Claude,
        listing("claude", vec![entry(OPUS, "Opus 5.5")], Some(OPUS)),
    )
    .await;
    let (models, ..) = row(&fx, "claude").await;
    assert_eq!(ids(&models, false), [OPUS]);
    let retired = ids(&models, true);
    assert_eq!(retired[0], OLD, "the newest retired entry first");
    // The first listing retired the image models it did not carry: the host used them until then.
    assert!(
        retired.iter().any(|id| id == "claude-sonnet-5-5"),
        "{retired:?}"
    );
    assert_eq!(
        host_models(&fx).await,
        [OPUS],
        "a retired model is never offered"
    );
    // Listed again, it is no longer retired.
    apply(
        &fx,
        ThreadAgent::Claude,
        listing(
            "claude",
            vec![entry(OPUS, "Opus 5.5"), entry(OLD, "Opus 4.8")],
            Some(OPUS),
        ),
    )
    .await;
    let (models, ..) = row(&fx, "claude").await;
    assert_eq!(ids(&models, false), [OPUS, OLD]);
    assert!(!ids(&models, true).iter().any(|id| id == OLD));
    // Two full lists dropped one after the other: the 300 newest retired entries stay.
    let many = |prefix: &str| -> Vec<Value> {
        (0..300)
            .map(|i| entry(&format!("{prefix}-{i}"), &format!("Model {i}")))
            .collect()
    };
    fx.advance(60);
    apply(
        &fx,
        ThreadAgent::Claude,
        listing("claude", many("first"), None),
    )
    .await;
    fx.advance(60);
    apply(
        &fx,
        ThreadAgent::Claude,
        listing("claude", many("second"), None),
    )
    .await;
    fx.advance(60);
    apply(
        &fx,
        ThreadAgent::Claude,
        listing("claude", vec![entry(OPUS, "Opus 5.5")], None),
    )
    .await;
    let (models, ..) = row(&fx, "claude").await;
    let retired = ids(&models, true);
    assert_eq!(retired.len(), 300);
    assert!(
        retired.iter().all(|id| id.starts_with("second-")),
        "{retired:?}"
    );
}

#[tokio::test]
async fn a_malformed_or_oversized_listing_is_refused_by_the_server() {
    let fx = Fx::new().await;
    apply(
        &fx,
        ThreadAgent::Claude,
        listing("claude", vec![entry(OPUS, "Opus 5.5")], Some(OPUS)),
    )
    .await;
    let too_many: Vec<Value> = (0..301).map(|i| entry(&format!("m-{i}"), "M")).collect();
    let mut bad_effort = entry("claude-x", "X");
    bad_effort["efforts"] = json!(["low", "ultra"]);
    for (case, outcome) in [
        ("301 models", listing("claude", too_many, None)),
        (
            "an id with a space",
            listing("claude", vec![entry("claude x", "X")], None),
        ),
        (
            "an empty label",
            listing("claude", vec![entry("claude-x", "")], None),
        ),
        (
            "a label of 81 characters",
            listing("claude", vec![entry("claude-x", &"L".repeat(81))], None),
        ),
        (
            "an effort outside Wrapt's",
            listing("claude", vec![bad_effort], None),
        ),
        (
            "a default that is not listed",
            listing("claude", vec![entry("claude-x", "X")], Some("claude-y")),
        ),
        (
            "a duplicate id",
            listing(
                "claude",
                vec![entry("claude-x", "X"), entry("claude-x", "X")],
                None,
            ),
        ),
        (
            "another agent's listing",
            listing("codex", vec![entry("gpt-x", "X")], None),
        ),
        (
            "no models array",
            CatalogOutcome::Listed(json!({"v": 1, "agent": "claude"})),
        ),
    ] {
        apply(&fx, ThreadAgent::Claude, outcome).await;
        let (models, listed, code, error) = row(&fx, "claude").await;
        assert_eq!(code.as_deref(), Some("failed"), "{case}");
        assert!(error.is_some_and(|e| !e.is_empty()), "{case}");
        assert_eq!(
            ids(&models, false),
            [OPUS],
            "{case}: the last good list stays"
        );
        assert!(listed, "{case}");
    }
}

/// The deps of a server whose computer has a catalog source, with a service over them.
fn with_source(fx: &mut Fx, source: &Arc<FakeSource>) {
    fx.deps.agent_catalog = source.clone();
    fx.service = wrapt_threads::service(fx.deps.clone());
}

async fn refresh_jobs(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM jobs.job WHERE kind = $1")
        .bind(agent_catalog::REFRESH_KIND)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn clear_jobs(fx: &Fx) {
    sqlx::query("DELETE FROM jobs.job WHERE kind = $1")
        .bind(agent_catalog::REFRESH_KIND)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

fn answer_all(source: &FakeSource) {
    let mut answers = source.answers.lock().unwrap();
    answers.insert(
        ThreadAgent::Claude,
        listing("claude", vec![entry(OPUS, "Opus 5.5")], Some(OPUS)),
    );
    answers.insert(
        ThreadAgent::Codex,
        listing("codex", vec![entry("gpt-6.1-sol", "GPT-6.1-Sol")], None),
    );
    answers.insert(
        ThreadAgent::Opencode,
        CatalogOutcome::CliNotFound("opencode is not installed on this computer".to_owned()),
    );
}

#[tokio::test]
async fn the_refresh_job_lists_every_agent_through_the_source() {
    let mut fx = Fx::new().await;
    let source = Arc::new(FakeSource::default());
    with_source(&mut fx, &source);
    answer_all(&source);
    assert_eq!(agent_catalog::refresh(&fx.deps).await.unwrap(), 3);
    assert_eq!(
        *source.calls.lock().unwrap(),
        [
            ThreadAgent::Claude,
            ThreadAgent::Codex,
            ThreadAgent::Opencode
        ]
    );
    assert_eq!(ids(&row(&fx, "claude").await.0, false), [OPUS]);
    assert_eq!(ids(&row(&fx, "codex").await.0, false), ["gpt-6.1-sol"]);
    assert_eq!(
        row(&fx, "opencode").await.2.as_deref(),
        Some("cli_not_found")
    );
}

#[tokio::test]
async fn the_options_nudge_the_refresh_when_a_listing_is_missing_stale_or_failed_and_never_wait() {
    let mut fx = Fx::new().await;
    let source = Arc::new(FakeSource::default());
    with_source(&mut fx, &source);
    fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(refresh_jobs(&fx).await, 1, "no listing yet");
    fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(refresh_jobs(&fx).await, 1, "at most one waits");
    assert!(
        source.calls.lock().unwrap().is_empty(),
        "the options never list"
    );
    // Fresh listings: nothing to do.
    answer_all(&source);
    agent_catalog::refresh(&fx.deps).await.unwrap();
    clear_jobs(&fx).await;
    fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(
        refresh_jobs(&fx).await,
        0,
        "OpenCode's CLI was missing a moment ago"
    );
    // A failed attempt is tried again a minute later.
    fx.advance(61);
    fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(refresh_jobs(&fx).await, 1);
    // A successful listing is tried again after six hours.
    source.answers.lock().unwrap().insert(
        ThreadAgent::Opencode,
        listing(
            "opencode",
            vec![entry("anthropic/claude-opus-5-5", "Claude Opus 5.5")],
            None,
        ),
    );
    agent_catalog::refresh(&fx.deps).await.unwrap();
    clear_jobs(&fx).await;
    fx.advance(6 * 3600 - 10);
    fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(refresh_jobs(&fx).await, 0);
    fx.advance(20);
    fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(refresh_jobs(&fx).await, 1);
}

/// What the options say about the last check of OpenCode on this computer (OS5d-1 D2).
async fn check_of(fx: &Fx) -> (AgentCheck, Vec<String>) {
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let host = agent(&o, ThreadAgent::Opencode).host.clone().unwrap();
    (host.check, host.models)
}

async fn check(fx: &Fx, n: u128) {
    fx.service
        .check_agent(&fx.cx(member(n)), ThreadAgent::Opencode)
        .await
        .unwrap();
}

const CLOUD: &str = "anthropic/claude-opus-5-5";
const LOCAL: &str = "ollama/qwen3.8:27b";

fn opencode_lists(source: &FakeSource, models: &[&str]) {
    let models = models.iter().map(|id| entry(id, id)).collect();
    source
        .answers
        .lock()
        .unwrap()
        .insert(ThreadAgent::Opencode, listing("opencode", models, None));
}

/// A computer with a host runner whose three agents were just listed.
async fn listed() -> (Fx, Arc<FakeSource>) {
    let mut fx = Fx::new().await;
    let source = Arc::new(FakeSource::default());
    with_source(&mut fx, &source);
    managed_local(&fx).await;
    answer_all(&source);
    opencode_lists(&source, &[CLOUD]);
    agent_catalog::refresh(&fx.deps).await.unwrap();
    clear_jobs(&fx).await;
    source.calls.lock().unwrap().clear();
    (fx, source)
}

#[tokio::test]
async fn opening_the_menu_checks_opencode_once_and_shows_a_model_pulled_since() {
    let (fx, source) = listed().await;
    assert_eq!(check_of(&fx).await, (AgentCheck::Done, vec![CLOUD.into()]));
    // Listed a moment ago: no new check.
    check(&fx, 1).await;
    assert_eq!(refresh_jobs(&fx).await, 0);
    // Ten people open the menu: one check, and the last list is still shown.
    fx.advance(11);
    for n in 1..=8 {
        check(&fx, n).await;
    }
    check(&fx, 1).await;
    check(&fx, 2).await;
    assert_eq!(refresh_jobs(&fx).await, 1);
    assert_eq!(
        check_of(&fx).await,
        (AgentCheck::Running, vec![CLOUD.into()])
    );
    opencode_lists(&source, &[CLOUD, LOCAL]);
    agent_catalog::check(&fx.deps, ThreadAgent::Opencode)
        .await
        .unwrap();
    assert_eq!(*source.calls.lock().unwrap(), [ThreadAgent::Opencode]);
    assert_eq!(
        check_of(&fx).await,
        (AgentCheck::Done, vec![CLOUD.into(), LOCAL.into()])
    );
    // The model server stopped: its models go, the others stay.
    opencode_lists(&source, &[CLOUD]);
    agent_catalog::check(&fx.deps, ThreadAgent::Opencode)
        .await
        .unwrap();
    assert_eq!(check_of(&fx).await, (AgentCheck::Done, vec![CLOUD.into()]));
}

#[tokio::test]
async fn a_failed_check_keeps_the_list_and_starts_no_other_at_once() {
    let (fx, source) = listed().await;
    fx.advance(11);
    check(&fx, 1).await;
    source.answers.lock().unwrap().insert(
        ThreadAgent::Opencode,
        CatalogOutcome::Failed("opencode timed out listing its models".to_owned()),
    );
    agent_catalog::check(&fx.deps, ThreadAgent::Opencode)
        .await
        .unwrap();
    clear_jobs(&fx).await;
    assert_eq!(
        check_of(&fx).await,
        (AgentCheck::Failed, vec![CLOUD.into()])
    );
    // The ten seconds count from the attempt, not from the last good list.
    check(&fx, 1).await;
    assert_eq!(refresh_jobs(&fx).await, 0);
    fx.advance(11);
    check(&fx, 1).await;
    assert_eq!(refresh_jobs(&fx).await, 1);
    assert_eq!(check_of(&fx).await.0, AgentCheck::Running);
}

#[tokio::test]
async fn a_lost_check_ends_as_failed_and_can_be_started_again() {
    let (fx, _source) = listed().await;
    fx.advance(11);
    check(&fx, 1).await;
    clear_jobs(&fx).await;
    fx.advance(74);
    assert_eq!(check_of(&fx).await.0, AgentCheck::Running);
    check(&fx, 1).await;
    assert_eq!(refresh_jobs(&fx).await, 0, "it may still end");
    fx.advance(2);
    assert_eq!(
        check_of(&fx).await,
        (AgentCheck::Failed, vec![CLOUD.into()])
    );
    check(&fx, 1).await;
    assert_eq!(refresh_jobs(&fx).await, 1);
    assert_eq!(check_of(&fx).await.0, AgentCheck::Running);
}

/// The refresh of every agent leaves an agent alone while a check of it runs: one listing at a
/// time, and the check ends with its own.
#[tokio::test]
async fn the_background_refresh_leaves_a_running_check_to_end_by_itself() {
    let (fx, source) = listed().await;
    fx.advance(11);
    check(&fx, 1).await;
    opencode_lists(&source, &[CLOUD, LOCAL]);
    agent_catalog::refresh(&fx.deps).await.unwrap();
    assert_eq!(
        *source.calls.lock().unwrap(),
        [ThreadAgent::Claude, ThreadAgent::Codex]
    );
    assert_eq!(
        check_of(&fx).await,
        (AgentCheck::Running, vec![CLOUD.into()])
    );
    agent_catalog::check(&fx.deps, ThreadAgent::Opencode)
        .await
        .unwrap();
    assert_eq!(
        check_of(&fx).await,
        (AgentCheck::Done, vec![CLOUD.into(), LOCAL.into()])
    );
    // And no check is started while the refresh lists the agent.
    fx.advance(agent_catalog::STALE_AFTER_SECONDS + 1);
    clear_jobs(&fx).await;
    let (started, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *source.gate.lock().unwrap() = Some((ThreadAgent::Opencode, started.clone(), go.clone()));
    let refresh = agent_catalog::refresh(&fx.deps);
    let meanwhile = async {
        started.notified().await;
        check(&fx, 1).await;
        assert_eq!(refresh_jobs(&fx).await, 0, "the refresh is the check");
        go.notify_one();
    };
    let (stored, ()) = tokio::join!(refresh, meanwhile);
    assert_eq!(stored.unwrap(), 3);
    assert_eq!(check_of(&fx).await.0, AgentCheck::Done);
}

/// A check that outlived its mark stores nothing: a newer one is under way, and an older listing
/// never replaces a newer one.
#[tokio::test]
async fn a_check_whose_mark_was_taken_over_stores_nothing() {
    let (fx, source) = listed().await;
    fx.advance(11);
    check(&fx, 1).await;
    opencode_lists(&source, &[CLOUD, LOCAL]);
    let (started, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *source.gate.lock().unwrap() = Some((ThreadAgent::Opencode, started.clone(), go.clone()));
    let late = agent_catalog::check(&fx.deps, ThreadAgent::Opencode);
    let meanwhile = async {
        started.notified().await;
        fx.advance(76);
        clear_jobs(&fx).await;
        check(&fx, 2).await;
        go.notify_one();
    };
    let (stored, ()) = tokio::join!(late, meanwhile);
    stored.unwrap();
    assert_eq!(
        check_of(&fx).await,
        (AgentCheck::Running, vec![CLOUD.into()]),
        "the newer check answers"
    );
}

#[tokio::test]
async fn only_opencode_is_checked_and_only_where_this_computer_can_list() {
    let (fx, _source) = listed().await;
    fx.advance(11);
    for agent in [ThreadAgent::Claude, ThreadAgent::Codex] {
        let e = fx
            .service
            .check_agent(&fx.cx(member(1)), agent)
            .await
            .unwrap_err();
        assert_eq!(field(&e).0, "/check");
    }
    assert_eq!(refresh_jobs(&fx).await, 0);
    // A container server has no source: nothing is written and nothing waits.
    let fx = Fx::new().await;
    check(&fx, 1).await;
    assert_eq!(refresh_jobs(&fx).await, 0);
}

#[tokio::test]
async fn without_a_source_nothing_is_enqueued_or_written() {
    let fx = Fx::new().await;
    managed_local(&fx).await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(refresh_jobs(&fx).await, 0);
    assert_eq!(agent_catalog::refresh(&fx.deps).await.unwrap(), 0);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.agent_catalog")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
    assert!(o.agents.iter().all(|a| a.host.is_none()));
}

async fn announce(fx: &Fx, key: &str) {
    fx.exec(
        &format!(
            "UPDATE threads.sandbox SET machine = '{}'::jsonb WHERE thread_id = $1",
            json!({"capabilities": [
                CAPABILITY_MODEL_CONTROLS_V1,
                CAPABILITY_RELAY_MODEL_CONTROLS_V1,
                CAPABILITY_EFFORT_DEFAULT_V1,
            ]})
        ),
        key,
    )
    .await;
}

fn sentence(e: &ThreadsError) -> (String, String) {
    let (pointer, _, message) = field(e);
    (pointer, message)
}

/// Review M2: a thread on a model a later listing retired keeps running with limited controls,
/// may switch to a listed model, and a refused switch brings it back to the retired model.
#[tokio::test]
async fn a_thread_on_a_retired_model_keeps_its_limited_controls_and_model_refused_restores_it() {
    let fx = Fx::new().await;
    managed_local(&fx).await;
    apply(
        &fx,
        ThreadAgent::Claude,
        listing(
            "claude",
            vec![entry(OLD, "Opus 4.8"), entry(OPUS, "Opus 5.5")],
            Some(OLD),
        ),
    )
    .await;
    let key = live(&fx).await;
    fx.exec(
        "UPDATE threads.sandbox SET runner = 'managed-local' WHERE thread_id = $1",
        &key,
    )
    .await;
    fx.exec(
        &format!("UPDATE threads.thread SET model = '{OLD}', effort = 'high' WHERE id = $1"),
        &key,
    )
    .await;
    announce(&fx, &key).await;
    fx.advance(60);
    apply(
        &fx,
        ThreadAgent::Claude,
        listing("claude", vec![entry(OPUS, "Opus 5.5")], Some(OPUS)),
    )
    .await;
    let cx = fx.cx(member(1));
    let patch = |p: ThreadPatch| {
        let (fx, cx, key) = (&fx, cx.clone(), key.clone());
        async move { fx.service.update(&cx, &key, p, None).await }
    };
    let retired = "Opus 4.8 is no longer listed by Claude Code; pick another model.".to_owned();
    let e = patch(ThreadPatch {
        effort: Some(Some(Effort::Max)),
        ..ThreadPatch::default()
    })
    .await
    .unwrap_err();
    assert_eq!(sentence(&e), ("/effort".to_owned(), retired.clone()));
    let e = patch(ThreadPatch {
        fast: Some(true),
        ..ThreadPatch::default()
    })
    .await
    .unwrap_err();
    assert_eq!(sentence(&e), ("/fast".to_owned(), retired.clone()));
    let e = patch(ThreadPatch {
        model: Some(OLD.to_owned()),
        ..ThreadPatch::default()
    })
    .await
    .unwrap_err();
    assert_eq!(field(&e).0, "/model", "never a new choice");
    let t = patch(ThreadPatch {
        effort: Some(None),
        fast: Some(false),
        ..ThreadPatch::default()
    })
    .await
    .unwrap();
    assert_eq!((t.model.as_str(), t.effort), (OLD, None));
    let t = patch(ThreadPatch {
        model: Some(OPUS.to_owned()),
        effort: Some(Some(Effort::Low)),
        ..ThreadPatch::default()
    })
    .await
    .unwrap();
    assert_eq!((t.model.as_str(), t.effort), (OPUS, Some(Effort::Low)));
    // The agent refuses the switch: the thread goes back to the retired model with its settings.
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "system",
                json!({"code": "model.refused", "text": "x", "model": OLD, "effort": "high", "fast": true}),
            )],
        ),
    )
    .await
    .unwrap();
    let t = fx.service.get(&cx, &key).await.unwrap();
    assert_eq!(
        (t.model.as_str(), t.effort, t.fast),
        (OLD, Some(Effort::High), true)
    );
    // A retired model is never a new thread's.
    let e = fx
        .service
        .create(
            &cx,
            input(json!({"goal": "x", "model": OLD, "runner": "managed-local"})),
        )
        .await
        .unwrap_err();
    assert_eq!(field(&e).0, "/model");
}
