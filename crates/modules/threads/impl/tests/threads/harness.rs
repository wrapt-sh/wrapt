//! Plugin harness content in the binding (PL6 T7; ADR-0115 section 7; amendments A3, A4, A5,
//! A9): pins per thread, resume with the pinned version, the typed error after a purge, the
//! capability guard, the harness skill route and the step keys harness steps report under.

use base64::Engine;
use serde_json::json;
use uuid::Uuid;
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CAPABILITY_HARNESS_V1, CAPABILITY_SKILLS_V1, InternalErrorCode, MachineInfo, SkillQuery,
    StateReport, StepItem, StepReport, Transition,
};
use wrapt_threads_api::{SandboxState, StepState};

use crate::support::harness::{SKILL_BODY, bundle};
use crate::support::http::Api;
use crate::support::*;

async fn start(api: &Api, body: serde_json::Value) -> String {
    let r = api.create("tok-ann", &[], body).await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body["key"].as_str().unwrap().to_owned()
}

fn sandbox_of(key: &str) -> String {
    format!("th-{}", number_of(key))
}

async fn pins(api: &Api, key: &str) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT plugin_id, version, sha256 FROM threads.thread_harness
         WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1) ORDER BY plugin_id",
    )
    .bind(number_of(key))
    .fetch_all(api.fx.test.admin())
    .await
    .unwrap()
}

fn q(generation: u64) -> SkillQuery {
    SkillQuery {
        generation,
        plugin: None,
        plugin_version: None,
    }
}

async fn ready(api: &Api, sandbox_id: &str, capabilities: &[&str]) {
    let r = StateReport {
        epoch: None,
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
        runner_user: None,
    };
    sandbox::report_state(&api.fx.deps, sandbox_id, &r)
        .await
        .unwrap();
}

async fn status(api: &Api, key: &str) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, failure_detail FROM threads.thread WHERE number = $1")
        .bind(number_of(key))
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_thread_with_no_harness_content_has_a_byte_identical_binding_and_no_pins() {
    let api = Api::new().await;
    let key = start(&api, json!({"goal": "plain"})).await;
    let b = sandbox::binding(&api.fx.deps, &sandbox_of(&key))
        .await
        .unwrap();
    assert!(b.harnesses.is_empty());
    let value = serde_json::to_value(&b).unwrap();
    assert!(value.get("harnesses").is_none(), "the field is omitted");
    assert!(pins(&api, &key).await.is_empty());
}

#[tokio::test]
async fn the_first_binding_pins_and_carries_the_enabled_harness_without_a_secret() {
    let api = Api::new().await;
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    let key = start(&api, json!({"goal": "with harness"})).await;
    let b = sandbox::binding(&api.fx.deps, &sandbox_of(&key))
        .await
        .unwrap();
    assert_eq!(b.harnesses.len(), 1);
    let h = &b.harnesses[0];
    assert_eq!(
        (h.plugin.as_str(), h.version.as_str()),
        ("acme-harness", "1.0.0")
    );
    assert_eq!(h.digest, "a".repeat(64));
    assert_eq!(h.skills.len(), 1);
    assert_eq!(h.skills[0].name, "triage-notes");
    assert_eq!(h.agent_config[0].name, "AGENTS.md");
    assert_eq!(h.agent_config[0].markdown, "# Rules 1.0.0\n");
    assert_eq!(h.settings, Some(json!({"env": {"ACME_MODE": "on"}})));
    assert_eq!(h.hooks[0].command, "acme-hook start");
    assert_eq!(h.mcp_servers[0].id, "acme-docs");
    assert_eq!(h.steps[0].id, "bootstrap");
    assert_eq!(h.steps[0].when_repository_key.as_deref(), Some("acme"));
    assert_eq!(h.repository[0].key, "acme");
    assert_eq!(h.egress, ["api.acme.example"]);
    // Skill files are never in the binding; the env value of an MCP server is a mapping.
    let text = serde_json::to_string(&b).unwrap();
    assert!(
        !text.contains("Triage notes."),
        "no skill content in the binding"
    );
    assert!(text.contains(r#""ACME_KEY":{"credential":"acme-key","field":"value"}"#));
    assert_eq!(
        pins(&api, &key).await,
        [("acme-harness".into(), "1.0.0".into(), "a".repeat(64))]
    );
    // A second binding of the same thread keeps the one pin row.
    sandbox::binding(&api.fx.deps, &sandbox_of(&key))
        .await
        .unwrap();
    assert_eq!(pins(&api, &key).await.len(), 1);
}

#[tokio::test]
async fn the_project_filter_decides_which_harnesses_a_thread_gets() {
    let api = Api::new().await;
    let project = api.fx.pproject("Halcyon", &[("acme/app", "main")]).await;
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    api.fx
        .harness
        .install(bundle("other-harness", "1.0.0", 'b'));
    api.fx.harness.exclude("other-harness", project);
    let with_project = start(&api, json!({"goal": "p", "project": "halcyon"})).await;
    let without = start(&api, json!({"goal": "n"})).await;
    let b = sandbox::binding(&api.fx.deps, &sandbox_of(&with_project))
        .await
        .unwrap();
    let names: Vec<_> = b.harnesses.iter().map(|h| h.plugin.as_str()).collect();
    assert_eq!(names, ["acme-harness"]);
    let b = sandbox::binding(&api.fx.deps, &sandbox_of(&without))
        .await
        .unwrap();
    assert_eq!(b.harnesses.len(), 2);
    assert!(api.fx.harness.asked().contains(&Some(project)));
}

#[tokio::test]
async fn resume_delivers_the_pinned_version_and_a_new_thread_gets_the_new_one() {
    let api = Api::new().await;
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    let first = start(&api, json!({"goal": "first"})).await;
    let b1 = sandbox::binding(&api.fx.deps, &sandbox_of(&first))
        .await
        .unwrap();
    assert_eq!(b1.harnesses[0].version, "1.0.0");
    // The plugin is upgraded; the thread resumes (a workspace exists now).
    api.fx.harness.install(bundle("acme-harness", "2.0.0", 'b'));
    sqlx::query("UPDATE threads.sandbox SET workspace_ref = 'ws-1' WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1)")
        .bind(number_of(&first))
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let resumed = sandbox::binding(&api.fx.deps, &sandbox_of(&first))
        .await
        .unwrap();
    assert!(resumed.resume);
    assert_eq!(resumed.harnesses.len(), 1);
    assert_eq!(resumed.harnesses[0].version, "1.0.0");
    assert_eq!(resumed.harnesses[0].digest, "a".repeat(64));
    assert_eq!(
        resumed.harnesses[0].agent_config[0].markdown,
        "# Rules 1.0.0\n"
    );
    // A new thread gets the new version.
    let second = start(&api, json!({"goal": "second"})).await;
    let b2 = sandbox::binding(&api.fx.deps, &sandbox_of(&second))
        .await
        .unwrap();
    assert_eq!(b2.harnesses[0].version, "2.0.0");
    // Disabling the plugin does not take a pinned thread's harness away.
    api.fx.harness.disable("acme-harness");
    let again = sandbox::binding(&api.fx.deps, &sandbox_of(&first))
        .await
        .unwrap();
    assert_eq!(again.harnesses[0].version, "1.0.0");
}

#[tokio::test]
async fn a_thread_bound_before_any_harness_existed_does_not_adopt_one_on_resume() {
    let api = Api::new().await;
    let key = start(&api, json!({"goal": "early"})).await;
    sandbox::binding(&api.fx.deps, &sandbox_of(&key))
        .await
        .unwrap();
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    sqlx::query("UPDATE threads.sandbox SET workspace_ref = 'ws-1' WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1)")
        .bind(number_of(&key))
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let resumed = sandbox::binding(&api.fx.deps, &sandbox_of(&key))
        .await
        .unwrap();
    assert!(resumed.resume);
    assert!(resumed.harnesses.is_empty());
    assert!(pins(&api, &key).await.is_empty());
}

#[tokio::test]
async fn a_purge_makes_the_binding_answer_harness_content_gone_and_other_threads_are_fine() {
    let api = Api::new().await;
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    let pinned = start(&api, json!({"goal": "pinned"})).await;
    sandbox::binding(&api.fx.deps, &sandbox_of(&pinned))
        .await
        .unwrap();
    api.fx.harness.purge("acme-harness");
    let e = sandbox::binding(&api.fx.deps, &sandbox_of(&pinned))
        .await
        .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::HarnessContentGone);
    assert_eq!(e.code.status(), 410);
    assert!(e.detail.as_deref().unwrap().contains("removed"), "{e:?}");
    // The commands listing does not fail for every thread because of one: the thread is skipped.
    let other = start(&api, json!({"goal": "other"})).await;
    let listed = sandbox::commands(
        &api.fx.deps,
        &wrapt_threads_api::internal::CommandsQuery::default(),
    )
    .await
    .unwrap()
    .expect("the other thread is pending");
    let keys: Vec<_> = listed.commands.iter().map(|c| c.thread.as_str()).collect();
    assert!(keys.contains(&other.as_str()), "{keys:?}");
    // The affected thread is settled failed; it is never offered a start again.
    assert!(
        listed
            .commands
            .iter()
            .filter(|c| c.thread == pinned)
            .all(|c| c.binding.is_none()),
        "{keys:?}"
    );
    assert_eq!(status(&api, &pinned).await.0, "failed");
}

fn big(plugin: &str, sha: char, kib: usize) -> wrapt_plugins_api::ContentBundle {
    let mut b = bundle(plugin, "1.0.0", sha);
    b.pieces.agent_config[0].markdown = "a".repeat(kib * 1024);
    b
}

#[tokio::test]
async fn a_binding_stays_under_the_guest_line_limit_and_too_much_content_fails_with_the_plugins_named()
 {
    // Each plugin is within the SDK cap (192 KiB), yet together they cannot travel in one
    // binding line: the guest refuses lines over 1 MiB, so the binding is refused up front.
    let api = Api::new().await;
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    let normal = start(&api, json!({"goal": "normal"})).await;
    let b = sandbox::binding(&api.fx.deps, &sandbox_of(&normal))
        .await
        .unwrap();
    assert!(serde_json::to_string(&b).unwrap().len() < 128 * 1024);

    let api = Api::new().await;
    for (plugin, sha) in [("acme-big-one", 'a'), ("acme-big-two", 'b')] {
        api.fx.harness.install(big(plugin, sha, 150));
    }
    let key = start(&api, json!({"goal": "too much"})).await;
    let e = sandbox::binding(&api.fx.deps, &sandbox_of(&key))
        .await
        .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::InvalidRequest);
    let detail = e.detail.as_deref().unwrap();
    assert!(
        detail.contains("acme-big-one") && detail.contains("acme-big-two"),
        "{e:?}"
    );
}

#[tokio::test]
async fn purged_pins_settle_their_threads_failed_and_never_starve_a_healthy_command() {
    let api = Api::new_relaxed().await;
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    api.fx.set("threads.loop_reserved", json!(0)).await;
    api.fx.set("threads.max_running", json!(200)).await;
    // A healthy command that sorts after every affected thread: a pending purge of a terminated
    // sandbox (it holds no slot, so 200 running threads still fit beside it).
    let healthy = start(&api, json!({"goal": "healthy"})).await;
    sqlx::query(
        "UPDATE threads.sandbox SET desired_state = 'purged', state = 'terminated',
                workspace_ref = 'ws-fictional', desired_changed_at = now() + interval '1 hour'
         WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1)",
    )
    .bind(number_of(&healthy))
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE threads.thread SET status = 'done' WHERE number = $1")
        .bind(number_of(&healthy))
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    // A full commands page (200) of threads whose pinned content is then purged.
    let mut affected = Vec::new();
    for i in 0..200 {
        let key = start(&api, json!({"goal": format!("pinned {i}")})).await;
        sandbox::binding(&api.fx.deps, &sandbox_of(&key))
            .await
            .unwrap_or_else(|e| panic!("{i}: {e:?}"));
        affected.push(key);
    }
    api.fx.harness.purge("acme-harness");
    let query = wrapt_threads_api::internal::CommandsQuery::default();
    // The poll settles the affected threads failed (their start is never offered again); what is
    // left for them is the teardown, without a binding.
    let listed = sandbox::commands(&api.fx.deps, &query)
        .await
        .unwrap()
        .expect("teardown commands are pending");
    assert!(listed.commands.iter().all(|c| c.binding.is_none()));
    for key in &affected {
        let (state, detail) = status(&api, key).await;
        assert_eq!(state, "failed", "{key}");
        assert!(detail.as_deref().unwrap().contains("purged"), "{detail:?}");
    }
    // The control plane confirms each teardown; the healthy command is then served: the affected
    // threads did not starve it.
    for c in &listed.commands {
        let r = StateReport {
            epoch: None,
            generation: c.generation,
            transition: Transition::Detach,
            attempt: 1,
            state: SandboxState::SuspendedHot,
            machine: None,
            workspace_ref: None,
            snapshot_ref: None,
            dirty: None,
            error: None,
            unsupported: None,
            runner_user: None,
        };
        sandbox::report_state(&api.fx.deps, &c.sandbox, &r)
            .await
            .unwrap();
    }
    let listed = sandbox::commands(&api.fx.deps, &query)
        .await
        .unwrap()
        .expect("the healthy command is pending");
    let keys: Vec<_> = listed.commands.iter().map(|c| c.thread.as_str()).collect();
    assert_eq!(keys, [healthy.as_str()]);
}

#[tokio::test]
async fn a_guest_without_harness_v1_fails_the_start_and_one_with_it_starts() {
    let api = Api::new().await;
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    let old = start(&api, json!({"goal": "old image"})).await;
    let new = start(&api, json!({"goal": "new image"})).await;
    for key in [&old, &new] {
        sandbox::binding(&api.fx.deps, &sandbox_of(key))
            .await
            .unwrap();
    }
    // skills_v1 alone is not enough.
    ready(&api, &sandbox_of(&old), &[CAPABILITY_SKILLS_V1]).await;
    let (st, detail) = status(&api, &old).await;
    assert_eq!(st, "failed");
    assert!(
        detail
            .as_deref()
            .unwrap()
            .contains("rebuild the thread image"),
        "{detail:?}"
    );
    assert!(detail.as_deref().unwrap().contains("harness"), "{detail:?}");
    let step: (String, Option<String>) = sqlx::query_as(
        "SELECT state, detail FROM threads.provision_step WHERE key = 'start_agent'
         AND thread_id = (SELECT id FROM threads.thread WHERE number = $1)",
    )
    .bind(number_of(&old))
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(step.0, "failed");
    ready(&api, &sandbox_of(&new), &[CAPABILITY_HARNESS_V1]).await;
    assert_eq!(status(&api, &new).await.0, "provisioning");
}

#[tokio::test]
async fn an_old_guest_is_fine_for_a_thread_without_harness_content() {
    let api = Api::new().await;
    let key = start(&api, json!({"goal": "plain"})).await;
    sandbox::binding(&api.fx.deps, &sandbox_of(&key))
        .await
        .unwrap();
    ready(&api, &sandbox_of(&key), &[]).await;
    assert_eq!(status(&api, &key).await.0, "provisioning");
}

#[tokio::test]
async fn the_harness_skill_route_serves_only_pinned_plugin_versions() {
    let api = Api::new().await;
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    let pinned = start(&api, json!({"goal": "pinned"})).await;
    let plain = start(&api, json!({"goal": "plain-thread"})).await;
    let (psb, nsb) = (sandbox_of(&pinned), sandbox_of(&plain));
    sandbox::binding(&api.fx.deps, &psb).await.unwrap();
    // The plain thread was bound before the harness existed: it holds no pin.
    api.fx.harness.disable("acme-harness");
    sandbox::binding(&api.fx.deps, &nsb).await.unwrap();
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    let d = &api.fx.deps;

    let got = sandbox::harness_skill(d, &psb, "acme-harness", "1.0.0", "triage-notes", &q(1))
        .await
        .unwrap();
    assert_eq!(got.plugin, "acme-harness");
    assert_eq!(got.plugin_version, "1.0.0");
    assert_eq!(got.name, "triage-notes");
    assert_eq!(got.digest.len(), 64);
    assert_eq!(got.files[0].path, "SKILL.md");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&got.files[0].content_b64)
        .unwrap();
    assert_eq!(bytes, format!("{SKILL_BODY}version 1.0.0\n").as_bytes());

    // Refused: not pinned (another thread, another version, another plugin), an unknown skill,
    // an unknown sandbox. All look like "not found"; nothing says why.
    for (sb, plugin, version, name) in [
        (nsb.as_str(), "acme-harness", "1.0.0", "triage-notes"),
        (psb.as_str(), "acme-harness", "2.0.0", "triage-notes"),
        (psb.as_str(), "unknown-plugin", "1.0.0", "triage-notes"),
        (psb.as_str(), "acme-harness", "1.0.0", "nope"),
        ("th-99", "acme-harness", "1.0.0", "triage-notes"),
    ] {
        let e = sandbox::harness_skill(d, sb, plugin, version, name, &q(1))
            .await
            .unwrap_err();
        assert_eq!(
            e.code,
            InternalErrorCode::NotFound,
            "{sb} {plugin} {version} {name}"
        );
    }
    // A stale generation changes nothing and says so.
    let e = sandbox::harness_skill(d, &psb, "acme-harness", "1.0.0", "triage-notes", &q(2))
        .await
        .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::StaleGeneration);
    // A query that names another plugin is a validation error.
    let mismatch = SkillQuery {
        generation: 1,
        plugin: Some("other".into()),
        plugin_version: None,
    };
    let e = sandbox::harness_skill(d, &psb, "acme-harness", "1.0.0", "triage-notes", &mismatch)
        .await
        .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::InvalidRequest);
    // The library route refuses a plugin query rather than serving a library skill.
    let library = SkillQuery {
        generation: 1,
        plugin: Some("acme-harness".into()),
        plugin_version: Some("1.0.0".into()),
    };
    let e = sandbox::skill(d, &psb, "triage-notes", 1, &library)
        .await
        .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::InvalidRequest);
    // After a purge the pinned thread gets the typed error, not a 404.
    api.fx.harness.purge("acme-harness");
    let e = sandbox::harness_skill(d, &psb, "acme-harness", "1.0.0", "triage-notes", &q(1))
        .await
        .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::HarnessContentGone);
}

fn step(key: &str, api: &Api) -> StepItem {
    StepItem {
        key: key.to_owned(),
        state: StepState::Done,
        started_at: Some(api.fx.now()),
        finished_at: Some(api.fx.now()),
        detail: None,
    }
}

#[tokio::test]
async fn step_reports_accept_core_keys_and_pinned_harness_step_keys_only() {
    let api = Api::new().await;
    api.fx.harness.install(bundle("acme-harness", "1.0.0", 'a'));
    let key = start(&api, json!({"goal": "steps"})).await;
    let sb = sandbox_of(&key);
    sandbox::binding(&api.fx.deps, &sb).await.unwrap();
    let report = |generation: u64, keys: &[&str]| StepReport {
        epoch: None,
        generation,
        steps: keys.iter().map(|k| step(k, &api)).collect(),
    };
    let d = &api.fx.deps;
    // Core keys and the pinned harness step.
    let ack = sandbox::report_steps(
        d,
        &sb,
        &report(1, &["fetch_repos", "acme-harness.bootstrap"]),
    )
    .await
    .unwrap();
    assert_eq!(ack.recorded, 2);
    let stored: Vec<(String,)> =
        sqlx::query_as("SELECT key FROM threads.provision_step WHERE key LIKE '%.%'")
            .fetch_all(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, [("acme-harness.bootstrap".to_owned(),)]);
    // Refused: an undeclared step of the pinned plugin, an unpinned plugin, a dotted key that
    // names no plugin, reserve_capacity, and the whole report with it (nothing is recorded).
    for bad in [
        "acme-harness.nope",
        "other-harness.bootstrap",
        "bootstrap",
        ".bootstrap",
        "acme-harness.",
        "reserve_capacity",
    ] {
        let e = sandbox::report_steps(d, &sb, &report(1, &["fetch_repos", bad]))
            .await
            .unwrap_err();
        assert_eq!(e.code, InternalErrorCode::InvalidRequest, "{bad}");
    }
    // A stale generation is refused even for a declared key.
    let e = sandbox::report_steps(d, &sb, &report(2, &["acme-harness.bootstrap"]))
        .await
        .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::StaleGeneration);
    // A thread with no pins cannot report a dotted key.
    let plain = {
        api.fx.harness.disable("acme-harness");
        start(&api, json!({"goal": "no harness"})).await
    };
    let e = sandbox::report_steps(
        d,
        &sandbox_of(&plain),
        &report(1, &["acme-harness.bootstrap"]),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::InvalidRequest);
    let _ = Uuid::nil();
}

struct FakeRegistry(Vec<wrapt_plugins_api::ContentBundle>);

#[async_trait::async_trait]
impl wrapt_plugins_api::ContentRegistry for FakeRegistry {
    async fn bundles(
        &self,
        _cx: &wrapt_core::Ctx,
        filter: &wrapt_plugins_api::ContentFilter,
    ) -> Result<Vec<wrapt_plugins_api::ContentBundle>, wrapt_plugins_api::PluginsError> {
        Ok(self
            .0
            .iter()
            .filter(|b| filter.include_shadowed || !b.shadowed)
            .cloned()
            .collect())
    }
    async fn bundle(
        &self,
        _cx: &wrapt_core::Ctx,
        id: &str,
    ) -> Result<Option<wrapt_plugins_api::ContentBundle>, wrapt_plugins_api::PluginsError> {
        Ok(self.0.iter().find(|b| b.plugin_id == id).cloned())
    }
    async fn bundle_at(
        &self,
        _cx: &wrapt_core::Ctx,
        id: &str,
        version: &str,
    ) -> Result<Option<wrapt_plugins_api::ContentBundle>, wrapt_plugins_api::PluginsError> {
        Ok(self
            .0
            .iter()
            .find(|b| b.plugin_id == id && b.version == version)
            .cloned())
    }
}

#[tokio::test]
async fn the_registry_adapter_leaves_out_shadowed_and_non_delivered_content_and_filters_by_project()
{
    use wrapt_threads::{HarnessSource, RegistryHarness};
    let mut shadowed = bundle("beta-harness", "1.0.0", 'c');
    shadowed.shadowed = true;
    let mut skin = bundle("acme-skin", "1.0.0", 'd');
    skin.kind = "skin".into();
    let mut pack = bundle("acme-pack", "1.0.0", 'e');
    pack.kind = "skill-pack".into();
    let registry = std::sync::Arc::new(FakeRegistry(vec![
        bundle("acme-harness", "1.0.0", 'a'),
        bundle("other-harness", "1.0.0", 'b'),
        shadowed,
        skin,
        pack,
    ]));
    let cx = wrapt_core::Ctx::system("threads.tests", wrapt_testkit::manual_clock());
    let source = RegistryHarness::new(registry.clone());
    let names = |v: Vec<wrapt_plugins_api::ContentBundle>| {
        v.into_iter().map(|b| b.plugin_id).collect::<Vec<_>>()
    };
    assert_eq!(
        names(source.applicable(&cx, None).await.unwrap()),
        ["acme-harness", "other-harness", "acme-pack"]
    );
    let project = Uuid::now_v7();
    let narrowed = RegistryHarness::new(registry).with_project_filter(std::sync::Arc::new(
        move |plugin, p| !(plugin == "other-harness" && p == Some(project)),
    ));
    assert_eq!(
        names(narrowed.applicable(&cx, Some(project)).await.unwrap()),
        ["acme-harness", "acme-pack"]
    );
    assert_eq!(
        names(narrowed.applicable(&cx, None).await.unwrap()).len(),
        3
    );
    // A pinned version is looked up by plugin and version, whatever the kind.
    assert!(
        source
            .pinned(&cx, "acme-skin", "1.0.0")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        source
            .pinned(&cx, "acme-skin", "2.0.0")
            .await
            .unwrap()
            .is_none()
    );
}

fn resume_marker(api: &Api, key: &str) -> impl std::future::Future<Output = ()> {
    let pool = api.fx.test.admin().clone();
    let n = number_of(key);
    async move {
        sqlx::query("UPDATE threads.sandbox SET workspace_ref = 'ws-1' WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1)")
            .bind(n)
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn without_an_installed_harness_the_binding_carries_none() {
    let api = Api::new().await;
    let key = start(&api, json!({"goal": "fresh"})).await;
    let b = sandbox::binding(&api.fx.deps, &sandbox_of(&key))
        .await
        .unwrap();
    assert!(b.harnesses.is_empty());
    assert!(serde_json::to_value(&b).unwrap().get("harnesses").is_none());
    resume_marker(&api, &key).await;
    let resumed = sandbox::binding(&api.fx.deps, &sandbox_of(&key))
        .await
        .unwrap();
    assert!(resumed.resume && resumed.harnesses.is_empty());
}
