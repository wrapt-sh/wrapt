//! Instance setup (OS6c plan C1 to C3): the step registry, step state, the presets with a fake
//! applier, and the admin endpoints (admin only, step-up, OpenAPI shapes).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use support::http::Api;
use support::{Fx, user};
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_shell::{
    EnvironmentProbe, EnvironmentView, InstanceSetup, PluginChange, PluginOutcome, Preset,
    PresetApplier, PresetReport, SetupError, SetupProbe, SetupRegistry, SetupStepSource,
    SetupStepState,
};
use wrapt_shell_api::ShellError;

/// The admin's user number; the fixture seeds users 1 to 10 as members, so the tests promote
/// this one where an active admin must exist.
const ADMIN: u128 = 8;

fn fresh_admin(fx: &Fx) -> Ctx {
    let p = Principal::new(user(ADMIN), Role::Admin, PrincipalKind::Session)
        .with_auth_time(fx.clock_now());
    support::ctx_of(p, &fx.clock)
}

trait Now {
    fn clock_now(&self) -> wrapt_core::time::Timestamp;
}
impl Now for Fx {
    fn clock_now(&self) -> wrapt_core::time::Timestamp {
        self.ctx(1).now()
    }
}

/// A source that answers from a cell.
#[derive(Clone)]
struct Cell(Arc<Mutex<Option<SetupProbe>>>);

impl Cell {
    fn new(probe: Option<SetupProbe>) -> Self {
        Self(Arc::new(Mutex::new(probe)))
    }
    fn set(&self, probe: Option<SetupProbe>) {
        *self.0.lock().unwrap() = probe;
    }
}

#[async_trait]
impl SetupStepSource for Cell {
    async fn probe(&self, _cx: &Ctx, _step_id: &str) -> Option<SetupProbe> {
        self.0.lock().unwrap().clone()
    }
}

fn probe(available: bool, done: bool, detail: Option<&str>) -> SetupProbe {
    SetupProbe {
        available,
        done,
        detail: detail.map(str::to_owned),
    }
}

/// A fake applier that records the presets it was asked for and answers a fixed report.
struct FakeApplier {
    seen: Mutex<Vec<&'static str>>,
    report: PresetReport,
}

#[async_trait]
impl PresetApplier for FakeApplier {
    async fn apply(&self, _cx: &Ctx, preset: &Preset) -> Result<PresetReport, ShellError> {
        self.seen.lock().unwrap().push(preset.id);
        Ok(self.report.clone())
    }
}

fn outcome(id: &str, outcome: PluginChange, reason: Option<&str>) -> PluginOutcome {
    PluginOutcome {
        id: id.to_owned(),
        outcome,
        reason: reason.map(str::to_owned),
    }
}

async fn with_registry(registry: SetupRegistry) -> Fx {
    let mut fx = Fx::new().await;
    sqlx::query("UPDATE identity.\"user\" SET role = 'admin' WHERE id = $1")
        .bind(user(ADMIN).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO identity.auth_provider \
         (id, slug, kind, display_name, enabled, trusted_for_email, display_order, \
          credential_source, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'password', 'password', 'Password', true, false, 900, \
                 'config', now(), now())",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.deps.setup = Arc::new(registry);
    fx
}

fn ids(steps: &[wrapt_shell::SetupStepView]) -> Vec<&str> {
    steps.iter().map(|s| s.id.as_str()).collect()
}

fn state_of(steps: &[wrapt_shell::SetupStepView], id: &str) -> SetupStepState {
    steps.iter().find(|s| s.id == id).unwrap().state
}

// ------------------------------------------------------------------------ C1: the registry

#[tokio::test]
async fn without_a_source_only_the_core_steps_appear_in_order() {
    let fx = with_registry(SetupRegistry::new()).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let steps = svc.steps(&fx.admin_ctx()).await.unwrap();
    assert_eq!(ids(&steps), ["admin", "instance", "sign_in"]);
    assert_eq!(state_of(&steps, "admin"), SetupStepState::Done);
    assert_eq!(state_of(&steps, "instance"), SetupStepState::Todo);
    assert_eq!(state_of(&steps, "sign_in"), SetupStepState::Done);
    let required: Vec<_> = steps
        .iter()
        .filter(|s| s.required)
        .map(|s| &*s.id)
        .collect();
    assert_eq!(required, ["admin", "instance", "sign_in"]);
}

#[tokio::test]
async fn plugins_come_before_the_runner_in_the_registry_order() {
    let cell = Cell::new(Some(probe(true, false, None)));
    let fx = with_registry(
        SetupRegistry::new()
            .source("runner", Arc::new(cell.clone()))
            .source("plugins", Arc::new(cell)),
    )
    .await;
    let steps = InstanceSetup::new(fx.deps.clone())
        .steps(&fx.admin_ctx())
        .await
        .unwrap();
    assert_eq!(
        ids(&steps),
        ["admin", "instance", "sign_in", "plugins", "runner"]
    );
}

// ------------------------------------------------------------ first_thread readiness (OS6g B1)

#[tokio::test]
async fn first_thread_is_ready_only_with_an_enabled_default_runner_whatever_the_markers_say() {
    // No runner source at all: nothing can start a thread.
    let fx = with_registry(SetupRegistry::new()).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let view = svc.instance(&fx.admin_ctx(), None).await.unwrap();
    assert!(!view.first_thread.ready);
    assert_eq!(view.first_thread.missing, ["runner", "provider"]);

    // A runner step marked complete over a failing probe is still not ready.
    let cell = Cell::new(Some(probe(
        true,
        false,
        Some("No default runner is chosen."),
    )));
    let ai = Cell::new(Some(probe(true, true, None)));
    let fx = with_registry(
        SetupRegistry::new()
            .source("runner", Arc::new(cell.clone()))
            .source("ai", Arc::new(ai)),
    )
    .await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    svc.complete_step(&cx, "runner").await.unwrap();
    assert_eq!(
        state_of(&svc.steps(&cx).await.unwrap(), "runner"),
        SetupStepState::Todo
    );
    let view = svc.instance(&cx, None).await.unwrap();
    assert!(!view.first_thread.ready, "{view:?}");
    assert_eq!(view.first_thread.missing, ["runner"]);

    // A probe that says done is ready, and a dismissed marker does not change that.
    cell.set(Some(probe(true, true, None)));
    svc.dismiss_step(&cx, "runner").await.unwrap();
    let view = svc.instance(&cx, None).await.unwrap();
    assert!(view.first_thread.ready, "{view:?}");
    assert!(view.first_thread.missing.is_empty());

    // The runner subsystem going away is not ready either.
    cell.set(Some(probe(false, true, None)));
    let view = svc.instance(&cx, None).await.unwrap();
    assert_eq!(view.first_thread.missing, ["runner"]);
}

#[tokio::test]
async fn the_instance_endpoint_carries_first_thread() {
    let cell = Cell::new(Some(probe(true, false, None)));
    let fx = with_registry(SetupRegistry::new().source("runner", Arc::new(cell))).await;
    let api = api(&fx).await;
    let reply = api
        .call("admin-fresh", "GET", INSTANCE, INSTANCE, None)
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(
        reply.body["first_thread"],
        json!({"ready": false, "missing": ["runner", "provider"]})
    );
}

#[tokio::test]
async fn first_thread_names_the_provider_until_an_ai_account_is_usable() {
    let ai = Cell::new(Some(probe(true, false, None)));
    let runner = Cell::new(Some(probe(true, true, None)));
    let fx = with_registry(
        SetupRegistry::new()
            .source("runner", Arc::new(runner))
            .source("ai", Arc::new(ai.clone())),
    )
    .await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    let view = svc.instance(&cx, None).await.unwrap();
    assert!(!view.first_thread.ready, "{view:?}");
    assert_eq!(view.first_thread.missing, ["provider"]);

    // A done marker over a failing probe does not count.
    svc.complete_step(&cx, "ai").await.unwrap();
    assert_eq!(
        svc.instance(&cx, None).await.unwrap().first_thread.missing,
        ["provider"]
    );

    ai.set(Some(probe(true, true, None)));
    let view = svc.instance(&cx, None).await.unwrap();
    assert!(view.first_thread.ready, "{view:?}");
    assert!(view.first_thread.missing.is_empty());

    // Threads going away (the subsystem is absent) is not ready either.
    ai.set(Some(probe(false, true, None)));
    assert_eq!(
        svc.instance(&cx, None).await.unwrap().first_thread.missing,
        ["provider"]
    );
}

#[tokio::test]
async fn the_ai_step_sits_between_runner_and_mail_is_hidden_without_threads_and_can_be_dismissed() {
    let cell = Cell::new(Some(probe(true, false, None)));
    let fx = with_registry(
        SetupRegistry::new()
            .source("mail", Arc::new(cell.clone()))
            .source("ai", Arc::new(cell.clone()))
            .source("runner", Arc::new(cell.clone())),
    )
    .await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    let steps = svc.steps(&cx).await.unwrap();
    assert_eq!(
        ids(&steps),
        ["admin", "instance", "sign_in", "runner", "ai", "mail"]
    );
    let ai = steps.iter().find(|s| s.id == "ai").unwrap();
    assert_eq!(ai.title, "AI accounts");
    assert!(!ai.required);
    assert_eq!(ai.state, SetupStepState::Todo);

    svc.dismiss_step(&cx, "ai").await.unwrap();
    assert_eq!(
        state_of(&svc.steps(&cx).await.unwrap(), "ai"),
        SetupStepState::Dismissed
    );

    // Threads off: the source answers nothing and the step is gone.
    cell.set(None);
    assert!(!ids(&svc.steps(&cx).await.unwrap()).contains(&"ai"));
}

#[tokio::test]
async fn the_steps_of_later_packages_do_not_exist() {
    // A source registered under the id of a subsystem that has no step yet is ignored.
    let cell = Cell::new(Some(probe(true, false, None)));
    let registry = SetupRegistry::new()
        .source("providers", Arc::new(cell.clone()))
        .source("models", Arc::new(cell.clone()))
        .source("sign_up", Arc::new(cell.clone()))
        .source("sample_data", Arc::new(cell.clone()))
        .source("runner", Arc::new(cell.clone()))
        .source("plugins", Arc::new(cell));
    let fx = with_registry(registry).await;
    let steps = InstanceSetup::new(fx.deps.clone())
        .steps(&fx.admin_ctx())
        .await
        .unwrap();
    assert_eq!(
        ids(&steps),
        ["admin", "instance", "sign_in", "plugins", "runner"]
    );
}

#[tokio::test]
async fn a_source_makes_its_step_appear_and_unavailable_hides_it_again() {
    let cell = Cell::new(None);
    let fx = with_registry(SetupRegistry::new().source("runner", Arc::new(cell.clone()))).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fx.admin_ctx();
    assert!(!ids(&svc.steps(&cx).await.unwrap()).contains(&"runner"));
    cell.set(Some(probe(
        true,
        false,
        Some("No default runner is chosen."),
    )));
    let steps = svc.steps(&cx).await.unwrap();
    assert_eq!(ids(&steps), ["admin", "instance", "sign_in", "runner"]);
    let runner = steps.iter().find(|s| s.id == "runner").unwrap();
    assert_eq!(runner.state, SetupStepState::Todo);
    assert_eq!(
        runner.detail.as_deref(),
        Some("No default runner is chosen.")
    );
    cell.set(Some(probe(false, false, None)));
    assert!(!ids(&svc.steps(&cx).await.unwrap()).contains(&"runner"));
    // A hidden step cannot be changed either.
    let err = svc
        .complete_step(&fresh_admin(&fx), "runner")
        .await
        .unwrap_err();
    assert!(
        matches!(err, SetupError::Shell(ShellError::NotFound)),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_done_marker_never_hides_a_runner_or_ai_step_whose_source_says_todo() {
    let runner = Cell::new(Some(probe(true, false, Some("No runner is chosen yet."))));
    let ai = Cell::new(Some(probe(true, false, Some("No AI account works."))));
    let fx = with_registry(
        SetupRegistry::new()
            .source("runner", Arc::new(runner.clone()))
            .source("ai", Arc::new(ai)),
    )
    .await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    svc.complete_step(&cx, "runner").await.unwrap();
    svc.complete_step(&cx, "ai").await.unwrap();
    let steps = svc.steps(&cx).await.unwrap();
    assert_eq!(state_of(&steps, "runner"), SetupStepState::Todo);
    assert_eq!(state_of(&steps, "ai"), SetupStepState::Todo);
    let checklist = svc.checklist(&cx).await.unwrap();
    assert_eq!(ids(&checklist.items), ["instance", "runner", "ai"]);
    // The source turning done shows done; the marker is not needed.
    runner.set(Some(probe(true, true, None)));
    assert_eq!(
        state_of(&svc.steps(&cx).await.unwrap(), "runner"),
        SetupStepState::Done
    );
}

#[tokio::test]
async fn a_source_that_says_done_shows_done_and_dismissed_wins_over_it() {
    let cell = Cell::new(Some(probe(true, true, None)));
    let fx = with_registry(SetupRegistry::new().source("runner", Arc::new(cell.clone()))).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    assert_eq!(
        state_of(&svc.steps(&cx).await.unwrap(), "runner"),
        SetupStepState::Done
    );
    svc.dismiss_step(&cx, "runner").await.unwrap();
    assert_eq!(
        state_of(&svc.steps(&cx).await.unwrap(), "runner"),
        SetupStepState::Dismissed
    );
    // Reopening clears the marker: the source's own `done` shows again; with todo it is todo.
    let reopened = svc.reopen_step(&cx, "runner").await.unwrap();
    assert_eq!(reopened.state, SetupStepState::Done);
    cell.set(Some(probe(true, false, None)));
    assert_eq!(
        state_of(&svc.steps(&cx).await.unwrap(), "runner"),
        SetupStepState::Todo
    );
    // An explicit complete does not mark a runner done while the source says todo.
    svc.complete_step(&cx, "runner").await.unwrap();
    assert_eq!(
        state_of(&svc.steps(&cx).await.unwrap(), "runner"),
        SetupStepState::Todo
    );
}

#[tokio::test]
async fn a_required_step_cannot_be_dismissed_and_reopen_clears_a_marker() {
    let cell = Cell::new(Some(probe(true, false, None)));
    let fx = with_registry(SetupRegistry::new().source("runner", Arc::new(cell))).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    for id in ["admin", "instance", "sign_in"] {
        let err = svc.dismiss_step(&cx, id).await.unwrap_err();
        assert!(
            matches!(err, SetupError::Shell(ShellError::Conflict(_))),
            "{id}: {err:?}"
        );
    }
    // The probe says todo, so the marker does not make the runner done.
    let done = svc.complete_step(&cx, "runner").await.unwrap();
    assert_eq!(done.state, SetupStepState::Todo);
    let dismissed = svc.dismiss_step(&cx, "runner").await.unwrap();
    assert_eq!(dismissed.state, SetupStepState::Dismissed);
    let reopened = svc.reopen_step(&cx, "runner").await.unwrap();
    assert_eq!(reopened.state, SetupStepState::Todo);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.instance_step")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
    let err = svc.complete_step(&cx, "nope").await.unwrap_err();
    assert!(matches!(err, SetupError::Shell(ShellError::NotFound)));
}

#[tokio::test]
async fn the_checklist_lists_open_steps_with_counts_and_keeps_dismissed_ones_out() {
    let cell = Cell::new(Some(probe(true, false, None)));
    let fx = with_registry(
        SetupRegistry::new()
            .source("runner", Arc::new(cell.clone()))
            .source("plugins", Arc::new(cell)),
    )
    .await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    svc.dismiss_step(&cx, "plugins").await.unwrap();
    let list = svc.checklist(&cx).await.unwrap();
    assert_eq!(
        list.items.iter().map(|s| &*s.id).collect::<Vec<_>>(),
        ["instance", "runner"]
    );
    assert_eq!((list.todo, list.done, list.dismissed), (2, 2, 1));
}

#[tokio::test]
async fn a_step_change_writes_one_audit_event_without_personal_data() {
    let fx = with_registry(SetupRegistry::new()).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    svc.complete_step(&fresh_admin(&fx), "instance")
        .await
        .unwrap();
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT action, details FROM audit.entry WHERE action = 'shell.instance.step_changed'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, json!({"step": "instance", "to": "done"}));
}

#[tokio::test]
async fn only_an_admin_sees_or_changes_steps_and_changes_need_a_fresh_sign_in() {
    let fx = with_registry(SetupRegistry::new()).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let member = fx.ctx(1);
    assert!(matches!(
        svc.steps(&member).await.unwrap_err(),
        SetupError::Shell(ShellError::NotFound)
    ));
    assert!(matches!(
        svc.complete_step(&member, "instance").await.unwrap_err(),
        SetupError::Shell(ShellError::NotFound)
    ));
    // The admin's session without a recent sign-in, and a token of an admin.
    let stale = fx.admin_ctx();
    assert!(svc.steps(&stale).await.is_ok());
    let err = svc.complete_step(&stale, "instance").await.unwrap_err();
    assert!(
        matches!(err, SetupError::Identity(IdentityError::Authz(_))),
        "{err:?}"
    );
    let mut token = Principal::new(user(ADMIN), Role::Admin, PrincipalKind::Pat);
    token = token.with_auth_time(fx.clock_now());
    let err = svc
        .complete_step(&support::ctx_of(token, &fx.clock), "instance")
        .await
        .unwrap_err();
    assert!(
        matches!(err, SetupError::Identity(IdentityError::Authz(_))),
        "{err:?}"
    );
}

use wrapt_identity::IdentityError;

// ------------------------------------------------------------------------ C2: presets

#[tokio::test]
async fn the_three_presets_carry_their_plugins_sign_up_mode_and_runner_advice() {
    let fx = with_registry(SetupRegistry::new()).await;
    let presets = InstanceSetup::new(fx.deps.clone())
        .presets(&fx.admin_ctx())
        .unwrap();
    assert_eq!(presets.len(), 3);
    let ids: Vec<&str> = presets.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["local", "personal", "company"]);
    let titles: Vec<&str> = presets.iter().map(|p| p.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "Just me, on this computer",
            "Just me, on a server",
            "My team"
        ]
    );
    // Basic for everyone (ADR-0130 section 2): the plugins do not depend on the use.
    for preset in &presets {
        assert_eq!(
            preset.plugins,
            ["tasks", "notes", "boards"],
            "{}",
            preset.id
        );
        assert!(
            preset.description.ends_with("Tasks, Notes and Boards."),
            "{}",
            preset.description
        );
    }
    let local = &presets[0];
    assert_eq!(local.sign_up, "closed");
    assert!(local.host_worktree);
    assert_eq!(local.emphasis, ["runner", "ai"]);
    let personal = &presets[1];
    assert_eq!(personal.id, "personal");
    assert_eq!(personal.sign_up, "closed");
    assert!(personal.host_worktree);
    assert!(personal.runner_note.contains("host-worktree"));
    assert_eq!(personal.emphasis, ["runner"]);
    let company = &presets[2];
    assert_eq!(company.id, "company");
    assert_eq!(company.sign_up, "invite");
    assert!(!company.host_worktree);
}

#[tokio::test]
async fn applying_a_preset_goes_through_the_applier_records_it_and_repeats_the_same() {
    let report = PresetReport {
        plugins: vec![
            outcome("tasks", PluginChange::Enabled, None),
            outcome("notes", PluginChange::Unchanged, None),
            outcome("crm", PluginChange::Disabled, None),
            outcome(
                "loops",
                PluginChange::Skipped,
                Some("a core plugin never changes"),
            ),
        ],
    };
    let applier = Arc::new(FakeApplier {
        seen: Mutex::new(Vec::new()),
        report: report.clone(),
    });
    let fx = with_registry(SetupRegistry::new().applier(applier.clone())).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    let first = svc.apply_preset(&cx, "personal").await.unwrap();
    let second = svc.apply_preset(&cx, "personal").await.unwrap();
    assert_eq!(first, second);
    assert_eq!(first.preset, "personal");
    assert_eq!(first.plugins, report.plugins);
    let skipped = first.plugins.iter().find(|p| p.id == "loops").unwrap();
    assert_eq!(skipped.outcome, PluginChange::Skipped);
    assert!(skipped.reason.is_some());
    assert_eq!(*applier.seen.lock().unwrap(), ["personal", "personal"]);
    let view = svc.instance(&cx, None).await.unwrap();
    assert_eq!(view.preset.as_deref(), Some("personal"));
    assert!(view.preset_applied);
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'shell.instance.preset_applied'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(events, 2);
    let err = svc.apply_preset(&cx, "enterprise").await.unwrap_err();
    assert!(matches!(err, SetupError::Shell(ShellError::NotFound)));
}

#[tokio::test]
async fn a_preset_is_refused_without_an_applier_and_after_setup_is_complete() {
    let fx = with_registry(SetupRegistry::new()).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    let err = svc.apply_preset(&cx, "personal").await.unwrap_err();
    assert!(
        matches!(err, SetupError::Shell(ShellError::Conflict(_))),
        "{err:?}"
    );

    let applier = Arc::new(FakeApplier {
        seen: Mutex::new(Vec::new()),
        report: PresetReport::default(),
    });
    let fx = with_registry(SetupRegistry::new().applier(applier.clone())).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    svc.complete_step(&cx, "instance").await.unwrap();
    let pending = svc.instance(&cx, None).await.unwrap();
    assert!(pending.completed_at.is_none() && pending.completed_by.is_none());
    let done = svc.complete_setup(&cx).await.unwrap();
    assert_eq!(done.setup_state, "complete");
    assert!(done.completed_at.is_some());
    // The view names who finished setup (the name only, no id).
    assert_eq!(
        done.completed_by.as_ref().map(|c| c.display_name.as_str()),
        Some("Fictional user 8")
    );
    let json = serde_json::to_value(&done).unwrap();
    assert_eq!(
        json["completed_by"],
        serde_json::json!({"display_name": "Fictional user 8"})
    );
    // A completer who is not recorded serialises without the key.
    sqlx::query("UPDATE identity.instance SET setup_completed_by = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let unknown = svc.instance(&cx, None).await.unwrap();
    assert!(unknown.completed_at.is_some() && unknown.completed_by.is_none());
    assert!(
        serde_json::to_value(&unknown)
            .unwrap()
            .get("completed_by")
            .is_none()
    );
    let err = svc.apply_preset(&cx, "personal").await.unwrap_err();
    assert!(
        matches!(err, SetupError::Shell(ShellError::NotFound)),
        "{err:?}"
    );
    assert!(applier.seen.lock().unwrap().is_empty());
    // Completing twice is a not found, like the rest of the wizard.
    let err = svc.complete_setup(&cx).await.unwrap_err();
    assert!(
        matches!(err, SetupError::Identity(IdentityError::NotFound)),
        "{err:?}"
    );
    // The checklist stays readable after completion.
    assert!(svc.checklist(&cx).await.is_ok());
}

/// An applier that, in the middle of the application, starts a completion on another task and
/// waits (bounded) until that completion is blocked on the database guard.
struct RacingApplier {
    svc: Mutex<Option<InstanceSetup>>,
    cx: Mutex<Option<Ctx>>,
    pool: sqlx::PgPool,
    completion:
        Mutex<Option<tokio::task::JoinHandle<Result<wrapt_shell::InstanceView, SetupError>>>>,
    blocked: Mutex<bool>,
}

#[async_trait]
impl PresetApplier for RacingApplier {
    async fn apply(&self, _cx: &Ctx, _preset: &Preset) -> Result<PresetReport, ShellError> {
        let svc = self.svc.lock().unwrap().clone().unwrap();
        let cx = self.cx.lock().unwrap().clone().unwrap();
        let handle = tokio::spawn(async move { svc.complete_setup(&cx).await });
        let mut blocked = false;
        for _ in 0..200 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            )
            .fetch_one(&self.pool)
            .await
            .unwrap();
            if waiting > 0 {
                blocked = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        *self.blocked.lock().unwrap() = blocked && !handle.is_finished();
        *self.completion.lock().unwrap() = Some(handle);
        Ok(PresetReport {
            plugins: vec![outcome("tasks", PluginChange::Enabled, None)],
        })
    }
}

#[tokio::test]
async fn a_completion_racing_a_preset_application_waits_until_the_application_has_finished() {
    let mut fx = with_registry(SetupRegistry::new()).await;
    let applier = Arc::new(RacingApplier {
        svc: Mutex::new(None),
        cx: Mutex::new(None),
        pool: fx.test.admin().clone(),
        completion: Mutex::new(None),
        blocked: Mutex::new(false),
    });
    fx.deps.setup = Arc::new(SetupRegistry::new().applier(applier.clone()));
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    svc.complete_step(&cx, "instance").await.unwrap();
    *applier.svc.lock().unwrap() = Some(svc.clone());
    *applier.cx.lock().unwrap() = Some(cx.clone());

    let applied = svc.apply_preset(&cx, "personal").await.unwrap();
    assert_eq!(applied.plugins.len(), 1);
    assert!(
        *applier.blocked.lock().unwrap(),
        "the completion must wait for the application, not run beside it"
    );
    // The application finished (and was recorded) before the completion ran.
    let handle = applier.completion.lock().unwrap().take().unwrap();
    let done = handle.await.unwrap().unwrap();
    assert_eq!(done.setup_state, "complete");
    assert_eq!(done.preset.as_deref(), Some("personal"));
}

// ------------------------------------------------------------------------ C3: endpoints

const INSTANCE: &str = "/api/v1/admin/instance";
const STEPS: &str = "/api/v1/admin/instance/steps";
const CHECKLIST: &str = "/api/v1/admin/instance/checklist";
const PRESETS: &str = "/api/v1/admin/instance/presets";
const COMPLETE_STEP: &str = "/api/v1/admin/instance/steps/{id}:complete";
const DISMISS_STEP: &str = "/api/v1/admin/instance/steps/{id}:dismiss";
const REOPEN_STEP: &str = "/api/v1/admin/instance/steps/{id}:reopen";
const PRESET_ACTION: &str = "/api/v1/admin/instance/presets/{id}:apply";
const COMPLETE: &str = "/api/v1/admin/instance/setup:complete";

async fn api(fx: &Fx) -> Api {
    let fresh = Principal::new(user(ADMIN), Role::Admin, PrincipalKind::Session)
        .with_auth_time(fx.clock_now());
    let stale = Principal::new(user(ADMIN), Role::Admin, PrincipalKind::Session);
    Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![("admin-fresh", fresh), ("admin-stale", stale)],
    )
}

#[tokio::test]
async fn the_admin_endpoints_answer_to_admins_only_and_match_the_openapi_document() {
    let applier = Arc::new(FakeApplier {
        seen: Mutex::new(Vec::new()),
        report: PresetReport {
            plugins: vec![outcome("tasks", PluginChange::Enabled, None)],
        },
    });
    let cell = Cell::new(Some(probe(
        true,
        false,
        Some("No default runner is chosen."),
    )));
    let fx = with_registry(
        SetupRegistry::new()
            .applier(applier)
            .source("runner", Arc::new(cell))
            .instance_name(|| "Acme Wrapt".to_owned()),
    )
    .await;
    let api = api(&fx).await;

    let reply = api
        .call("admin-fresh", "GET", INSTANCE, INSTANCE, None)
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["name"], "Acme Wrapt");
    assert_eq!(reply.body["setup_state"], "pending");
    assert_eq!(reply.body["public_origin"], "http://localhost:5173");
    // The test client sends `Origin: https://wrapt.example`.
    assert_eq!(reply.body["request_origin"], "https://wrapt.example");
    assert_eq!(reply.body["origin_matches"], false);
    assert_eq!(reply.body["local_mode"], false);

    let reply = api.call("admin-fresh", "GET", STEPS, STEPS, None).await;
    assert_eq!(reply.status, 200);
    let items: Vec<&str> = reply.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(items, ["admin", "instance", "sign_in", "runner"]);

    let reply = api
        .call("admin-fresh", "GET", CHECKLIST, CHECKLIST, None)
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body["todo"], 2);
    assert_eq!(
        reply.body["items"][1]["detail"],
        "No default runner is chosen."
    );

    let reply = api.call("admin-fresh", "GET", PRESETS, PRESETS, None).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body["items"][0]["id"], "local");
    assert_eq!(reply.body["items"].as_array().unwrap().len(), 3);

    for (verb, state, template) in [
        // The runner probe says todo, so a done marker does not show.
        ("complete", "todo", COMPLETE_STEP),
        ("dismiss", "dismissed", DISMISS_STEP),
        ("reopen", "todo", REOPEN_STEP),
    ] {
        let uri = format!("/api/v1/admin/instance/steps/runner:{verb}");
        let reply = api
            .call("admin-fresh", "POST", template, &uri, Some(json!({})))
            .await;
        assert_eq!(reply.status, 200, "{verb}: {}", reply.body);
        assert_eq!(reply.body["state"], state);
    }
    let reply = api
        .call(
            "admin-fresh",
            "POST",
            DISMISS_STEP,
            "/api/v1/admin/instance/steps/admin:dismiss",
            Some(json!({})),
        )
        .await;
    assert_eq!(reply.status, 409, "{}", reply.body);
    let reply = api
        .call(
            "admin-fresh",
            "POST",
            DISMISS_STEP,
            "/api/v1/admin/instance/steps/instance:dismiss",
            Some(json!({})),
        )
        .await;
    assert_eq!(reply.status, 409, "Instance is required: {}", reply.body);

    let reply = api
        .call(
            "admin-fresh",
            "POST",
            PRESET_ACTION,
            "/api/v1/admin/instance/presets/personal:apply",
            Some(json!({})),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["plugins"][0]["outcome"], "enabled");

    let reply = api
        .call("admin-fresh", "POST", COMPLETE, COMPLETE, Some(json!({})))
        .await;
    assert_eq!(
        reply.status, 409,
        "the instance step is still open: {}",
        reply.body
    );
    let reply = api
        .call(
            "admin-fresh",
            "POST",
            COMPLETE_STEP,
            "/api/v1/admin/instance/steps/instance:complete",
            Some(json!({})),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let reply = api
        .call("admin-fresh", "POST", COMPLETE, COMPLETE, Some(json!({})))
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["setup_state"], "complete");
    // Once complete, the preset route is gone.
    let reply = api
        .call(
            "admin-fresh",
            "POST",
            PRESET_ACTION,
            "/api/v1/admin/instance/presets/personal:apply",
            Some(json!({})),
        )
        .await;
    assert_eq!(reply.status, 404);
}

#[tokio::test]
async fn a_member_gets_404_and_a_token_or_a_stale_session_needs_a_step_up() {
    let fx = with_registry(SetupRegistry::new()).await;
    let api = api(&fx).await;
    let writes: [(&str, &str, &str); 5] = [
        (
            DISMISS_STEP,
            "/api/v1/admin/instance/steps/instance:dismiss",
            "POST",
        ),
        (
            COMPLETE_STEP,
            "/api/v1/admin/instance/steps/instance:complete",
            "POST",
        ),
        (
            REOPEN_STEP,
            "/api/v1/admin/instance/steps/instance:reopen",
            "POST",
        ),
        (
            PRESET_ACTION,
            "/api/v1/admin/instance/presets/personal:apply",
            "POST",
        ),
        (COMPLETE, COMPLETE, "POST"),
    ];
    for (template, uri, method) in writes {
        let body = Some(json!({}));
        let member = api
            .call("u1-session", method, template, uri, body.clone())
            .await;
        assert_eq!(member.status, 404, "{uri}: {}", member.body);
        let pat = api
            .call("u8-admin", method, template, uri, body.clone())
            .await;
        assert_eq!(pat.status, 403, "{uri}: {}", pat.body);
        assert_eq!(pat.code(), "step_up_required", "{uri}");
        let stale = api.call("admin-stale", method, template, uri, body).await;
        assert_eq!(stale.status, 403, "{uri}: {}", stale.body);
        assert_eq!(stale.code(), "step_up_required", "{uri}");
    }
    for (template, uri) in [
        (INSTANCE, INSTANCE),
        (STEPS, STEPS),
        (CHECKLIST, CHECKLIST),
        (PRESETS, PRESETS),
    ] {
        let reply = api.call("u1-session", "GET", template, uri, None).await;
        assert_eq!(reply.status, 404, "{uri}");
    }
}

#[tokio::test]
async fn completing_setup_waits_for_the_required_steps() {
    // No admin and no sign-in method: both required steps are open, so setup cannot complete.
    let mut fx = Fx::new().await;
    fx.deps.setup = Arc::new(SetupRegistry::new());
    let svc = InstanceSetup::new(fx.deps.clone());
    let err = svc.complete_setup(&fresh_admin(&fx)).await.unwrap_err();
    match err {
        SetupError::Incomplete(missing) => assert_eq!(missing, ["admin", "instance", "sign_in"]),
        other => panic!("{other:?}"),
    }
    let steps = svc.steps(&fresh_admin(&fx)).await.unwrap();
    let sign_in = steps.iter().find(|s| s.id == "sign_in").unwrap();
    assert_eq!(sign_in.state, SetupStepState::Todo);
    assert!(sign_in.detail.is_some());
}

// ------------------------------------------------------------------ OV1 A3: the environment check

const ENVIRONMENT: &str = "/api/v1/admin/instance/environment";

/// A probe that records every call (with the origin it was given) and answers a fixed view.
#[derive(Default)]
struct FakeEnvironment {
    calls: Mutex<Vec<Option<String>>>,
    /// Answer with an identity failure instead of a view.
    fail: bool,
}

#[async_trait]
impl EnvironmentProbe for FakeEnvironment {
    async fn environment(
        &self,
        _cx: &Ctx,
        request_origin: Option<&str>,
    ) -> Result<EnvironmentView, IdentityError> {
        self.calls
            .lock()
            .unwrap()
            .push(request_origin.map(str::to_owned));
        if self.fail {
            return Err(IdentityError::ServiceUnavailable("people"));
        }
        Ok(EnvironmentView {
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            members: 3,
            ..EnvironmentView::default()
        })
    }
}

#[tokio::test]
async fn the_environment_check_is_for_admins_and_nothing_is_probed_for_anyone_else() {
    let fake = Arc::new(FakeEnvironment::default());
    let fx = with_registry(SetupRegistry::new().environment(fake.clone())).await;
    let api = api(&fx).await;

    // `u1` is a member, `u9` the guest.
    for token in ["u1-session", "u1", "u9"] {
        let reply = api.call(token, "GET", ENVIRONMENT, ENVIRONMENT, None).await;
        assert_eq!(reply.status, 404, "{token}: {}", reply.body);
    }
    assert!(fake.calls.lock().unwrap().is_empty(), "nothing was probed");

    let reply = api
        .call("admin-fresh", "GET", ENVIRONMENT, ENVIRONMENT, None)
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["os"], "linux");
    assert_eq!(reply.body["members"], 3);
    assert!(reply.body["in_container"].is_null());
    assert_eq!(reply.body["sandbox_listener"], "none");
    assert_eq!(reply.body["console"], "unavailable");
    assert!(reply.body["local_runner"].is_null());
    // The test client sends `Origin: https://wrapt.example`; the origin wins over `Host`.
    assert_eq!(
        *fake.calls.lock().unwrap(),
        [Some("https://wrapt.example".to_owned())]
    );
}

#[tokio::test]
async fn a_probe_that_cannot_count_the_people_makes_the_check_an_error() {
    let fake = Arc::new(FakeEnvironment {
        fail: true,
        ..FakeEnvironment::default()
    });
    let fx = with_registry(SetupRegistry::new().environment(fake)).await;
    let api = api(&fx).await;
    let reply = api
        .call("admin-fresh", "GET", ENVIRONMENT, ENVIRONMENT, None)
        .await;
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert!(reply.body.get("members").is_none(), "{}", reply.body);
}

#[tokio::test]
async fn the_environment_check_falls_back_to_the_host_header_and_is_hidden_without_a_probe() {
    let fake = Arc::new(FakeEnvironment::default());
    let fx = with_registry(SetupRegistry::new().environment(fake.clone())).await;
    let service = InstanceSetup::new(fx.deps.clone());
    let view = service
        .environment(&fx.admin_ctx(), Some("localhost:8080"))
        .await
        .unwrap();
    assert_eq!(view.members, 3);
    assert_eq!(
        *fake.calls.lock().unwrap(),
        [Some("localhost:8080".to_owned())]
    );

    let fx = with_registry(SetupRegistry::new()).await;
    let service = InstanceSetup::new(fx.deps.clone());
    assert!(matches!(
        service.environment(&fx.admin_ctx(), None).await,
        Err(SetupError::Shell(ShellError::NotFound))
    ));
}

// ------------------------------------------------------------------------ OV1b A3: local mode

/// An instance whose only active person is the local owner (the admin), with no sign-in method
/// enabled: what `POST /auth/setup/owner` leaves behind.
async fn local_fx() -> Fx {
    let mut fx = Fx::new().await;
    fx.deps.setup = Arc::new(SetupRegistry::new());
    sqlx::query("UPDATE identity.\"user\" SET role = 'admin' WHERE id = $1")
        .bind(user(ADMIN).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE identity.\"user\" SET status = 'deactivated' WHERE id <> $1 AND NOT is_system",
    )
    .bind(user(ADMIN).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE identity.instance SET local_owner_id = $1")
        .bind(user(ADMIN).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx
}

#[tokio::test]
async fn the_sign_in_step_is_done_in_local_mode_without_a_method() {
    let fx = local_fx().await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let steps = svc.steps(&fresh_admin(&fx)).await.unwrap();
    let sign_in = steps.iter().find(|s| s.id == "sign_in").unwrap();
    assert_eq!(sign_in.state, SetupStepState::Done);
    assert!(sign_in.detail.is_none());

    // Local mode ends (the owner is no longer set): no method, so the step is open again.
    sqlx::query("UPDATE identity.instance SET local_owner_id = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let steps = svc.steps(&fresh_admin(&fx)).await.unwrap();
    assert_eq!(state_of(&steps, "sign_in"), SetupStepState::Todo);
}

#[tokio::test]
async fn setup_completes_for_the_local_owner_with_a_fresh_session() {
    let fx = local_fx().await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let cx = fresh_admin(&fx);
    svc.complete_step(&cx, "instance").await.unwrap();
    let done = svc.complete_setup(&cx).await.unwrap();
    assert_eq!(done.setup_state, "complete");
}

#[tokio::test]
async fn the_instance_view_reports_local_mode() {
    let fx = local_fx().await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let view = svc.instance(&fresh_admin(&fx), None).await.unwrap();
    assert!(view.local_mode);
    sqlx::query("UPDATE identity.\"user\" SET status = 'active' WHERE id <> $1 AND NOT is_system")
        .bind(user(ADMIN).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let view = svc.instance(&fresh_admin(&fx), None).await.unwrap();
    assert!(!view.local_mode, "a second active person ends local mode");

    let api = api(&fx).await;
    let reply = api
        .call("admin-fresh", "GET", INSTANCE, INSTANCE, None)
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["local_mode"], false);
}

// ------------------------------------------- admin-menu-groups S6 and S7: single-user mode

async fn set_preset(fx: &Fx, preset: Option<&str>) {
    sqlx::query("UPDATE identity.instance SET preset = $1")
        .bind(preset)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_instance_view_reports_single_user() {
    // The local owner alone, with the preset "Just me, on this computer", on a loopback origin.
    let fx = local_fx().await;
    set_preset(&fx, Some("local")).await;
    let svc = InstanceSetup::new(fx.deps.clone());
    let view = svc.instance(&fresh_admin(&fx), None).await.unwrap();
    assert!(view.single_user);
    assert!(view.local_mode);

    // The account is created (local mode ends): still single-user, until the move.
    sqlx::query("UPDATE identity.instance SET local_owner_id = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let view = svc.instance(&fresh_admin(&fx), None).await.unwrap();
    assert!(
        view.single_user,
        "creating the account keeps single-user mode"
    );
    assert!(!view.local_mode);
    let api = api(&fx).await;
    let reply = api
        .call("admin-fresh", "GET", INSTANCE, INSTANCE, None)
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["single_user"], true);
    assert_eq!(reply.body["local_mode"], false);

    // A team preset on the same computer is not single-user.
    for preset in [Some("company"), Some("personal"), None] {
        set_preset(&fx, preset).await;
        let view = svc.instance(&fresh_admin(&fx), None).await.unwrap();
        assert!(!view.single_user, "{preset:?}");
    }

    // A second active person ends it.
    set_preset(&fx, Some("local")).await;
    sqlx::query("UPDATE identity.\"user\" SET status = 'active' WHERE id <> $1 AND NOT is_system")
        .bind(user(ADMIN).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let view = svc.instance(&fresh_admin(&fx), None).await.unwrap();
    assert!(
        !view.single_user,
        "a second active person ends single-user mode"
    );
    let reply = api
        .call("admin-fresh", "GET", INSTANCE, INSTANCE, None)
        .await;
    assert_eq!(reply.body["single_user"], false);
}
