//! OV4e group C: the runner picker's data (plan D2, D3, D4, D10): which runners a viewer may
//! name, the defaults as the viewer sees them whatever their state, what the responses never
//! carry, and starting on a chosen runner.

use serde_json::{Value, json};
use wrapt_threads::LateThreads;
use wrapt_threads::runner::{NewProfile, create_profile};
use wrapt_threads_api::{
    AllowedFor, AllowedMode, QueueReason, RunnerOption, RunnerRef, RunnerState,
    SetProjectDefaultRunner, ThreadStatus, ThreadsError, ThreadsRunnerAdmin,
};

use crate::support::*;

fn admin_service(fx: &Fx) -> std::sync::Arc<dyn ThreadsRunnerAdmin> {
    let late = LateThreads::new();
    late.set(fx.deps.clone());
    late.runner_admin().unwrap()
}

fn agent_cx(fx: &Fx) -> wrapt_core::Ctx {
    let (actor, principal) = agent(1);
    wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

/// A profile named `name` for `mode` (and `users` in the `listed` mode) with a live lease.
async fn runner(fx: &Fx, name: &str, mode: AllowedMode, users: &[u128], caps: Value) {
    create_profile(
        &fx.deps,
        &NewProfile {
            name: name.to_owned(),
            kind: "k8s".to_owned(),
            config: json!({"namespace": name, "secret-ish": "never shown"}),
            secret_refs: json!({"token": "store:TOKEN"}),
            capabilities: caps,
            backend_identity: Some(format!("k8s:test/{name}")),
            allowed_for: AllowedFor {
                mode,
                users: users.iter().map(|n| user(*n).as_uuid()).collect(),
            },
            enabled: true,
            by: None,
        },
    )
    .await
    .unwrap();
    fx.live(name).await;
}

async fn everyone(fx: &Fx, name: &str) {
    runner(fx, name, AllowedMode::Everyone, &[], json!({})).await;
}

async fn options(fx: &Fx, p: wrapt_core::principal::Principal) -> wrapt_threads_api::ThreadOptions {
    fx.service.options(&fx.cx(p)).await.unwrap()
}

fn names(runners: &[RunnerOption]) -> Vec<&str> {
    let mut n: Vec<&str> = runners.iter().map(|r| r.name.as_str()).collect();
    n.sort_unstable();
    n
}

fn option<'a>(runners: &'a [RunnerOption], name: &str) -> &'a RunnerOption {
    runners.iter().find(|r| r.name == name).unwrap()
}

async fn start(
    fx: &Fx,
    goal: &str,
    runner: Option<&str>,
) -> Result<wrapt_threads_api::Thread, ThreadsError> {
    let mut body = json!({"goal": goal});
    if let Some(r) = runner {
        body["runner"] = json!(r);
    }
    fx.service.create(&fx.cx(member(1)), input(body)).await
}

async fn set_project_default(fx: &Fx, project: &str, name: Option<&str>) {
    admin_service(fx)
        .set_project_default_runner(
            &fx.admin_cx(),
            SetProjectDefaultRunner {
                project: project.into(),
                name: name.map(Into::into),
            },
        )
        .await
        .unwrap();
}

async fn pinned(fx: &Fx, key: &str) -> Option<String> {
    sqlx::query_scalar("SELECT s.runner FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id WHERE t.number = $1")
        .bind(number_of(key))
        .fetch_optional(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_member_sees_exactly_the_runners_the_viewer_may_name() {
    let fx = Fx::new().await;
    everyone(&fx, "open").await;
    runner(&fx, "staff", AllowedMode::Admins, &[], json!({})).await;
    runner(&fx, "ann-only", AllowedMode::Listed, &[1], json!({})).await;
    let ann = options(&fx, member(1)).await.runners;
    assert_eq!(names(&ann), ["ann-only", "default", "open"]);
    let bob = options(&fx, member(2)).await.runners;
    assert_eq!(names(&bob), ["default", "open"], "listed is for the listed");
    let boss = options(&fx, admin(4)).await.runners;
    assert_eq!(names(&boss), ["ann-only", "default", "open", "staff"]);
}

#[tokio::test]
async fn each_option_carries_state_running_cap_and_last_seen() {
    let fx = Fx::new().await;
    runner(
        &fx,
        "lima",
        AllowedMode::Everyone,
        &[],
        json!({"max_running": 2}),
    )
    .await;
    start(&fx, "one", Some("lima")).await.unwrap();
    let o = options(&fx, member(1)).await.runners;
    let lima = option(&o, "lima");
    assert_eq!(lima.kind, "k8s");
    assert_eq!(lima.state, RunnerState::Online);
    assert_eq!((lima.running, lima.max_running), (1, Some(2)));
    assert!(lima.last_seen.is_some());
    start(&fx, "two", Some("lima")).await.unwrap();
    let o = options(&fx, member(1)).await.runners;
    assert_eq!(option(&o, "lima").state, RunnerState::Full);
    fx.expired("lima", 10).await;
    let o = options(&fx, member(1)).await.runners;
    assert_eq!(option(&o, "lima").state, RunnerState::Offline);
    fx.no_lease("lima").await;
    let o = options(&fx, member(1)).await.runners;
    let lima = option(&o, "lima");
    assert_eq!(lima.state, RunnerState::NeverSeen);
    assert_eq!(lima.last_seen, None);
}

#[tokio::test]
async fn disabled_and_retired_are_never_listed_and_draining_is_listed() {
    let fx = Fx::new().await;
    for name in ["off", "gone", "calm"] {
        everyone(&fx, name).await;
    }
    sqlx::query("UPDATE threads.runner_profile SET enabled = false WHERE name = 'off'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE threads.runner_profile SET enabled = false, retired_at = now() WHERE name = 'gone'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE threads.runner_profile SET draining_since = now() WHERE name = 'calm'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let o = options(&fx, member(1)).await.runners;
    assert_eq!(names(&o), ["calm", "default"]);
    assert_eq!(option(&o, "calm").state, RunnerState::Draining);
}

#[tokio::test]
async fn defaults_are_runner_refs_whatever_their_state_and_permission() {
    let fx = Fx::new().await;
    // No instance default at all: null.
    fx.set("threads.default_runner", json!("")).await;
    let none = options(&fx, member(1)).await;
    assert_eq!(none.default_runner, None);
    assert!(none.projects.iter().all(|p| p.default_runner.is_none()));

    everyone(&fx, "lab").await;
    runner(&fx, "private", AllowedMode::Listed, &[2], json!({})).await;
    fx.set("threads.default_runner", json!("lab")).await;
    let o = options(&fx, member(1)).await;
    let d = o.default_runner.unwrap();
    assert_eq!(
        (d.name.as_str(), d.state, d.allowed),
        ("lab", RunnerState::Online, true)
    );
    assert!(d.last_seen.is_some());

    // Not allowed for the viewer: still returned, with allowed false.
    fx.set("threads.default_runner", json!("private")).await;
    let d = options(&fx, member(1)).await.default_runner.unwrap();
    assert_eq!((d.state, d.allowed), (RunnerState::Online, false));
    assert!(
        options(&fx, member(2))
            .await
            .default_runner
            .unwrap()
            .allowed
    );

    // Draining, disabled, retired: returned with the state.
    for (set, want) in [
        ("draining_since = now()", RunnerState::Draining),
        (
            "draining_since = NULL, enabled = false",
            RunnerState::Disabled,
        ),
        ("retired_at = now()", RunnerState::Retired),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE threads.runner_profile SET {set} WHERE name = 'lab'"
        )))
        .execute(fx.test.admin())
        .await
        .unwrap();
        fx.set("threads.default_runner", json!("lab")).await;
        let d: RunnerRef = options(&fx, member(1)).await.default_runner.unwrap();
        assert_eq!(d.state, want);
        assert!(d.allowed);
    }
}

#[tokio::test]
async fn a_project_default_is_a_runner_ref_on_its_project() {
    let fx = Fx::new().await;
    everyone(&fx, "lab").await;
    fx.pproject("Alpha", &[]).await;
    set_project_default(&fx, "alpha", Some("lab")).await;
    sqlx::query("UPDATE threads.runner_profile SET draining_since = now() WHERE name = 'lab'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let o = options(&fx, member(1)).await;
    let alpha = o.projects.iter().find(|p| p.slug == "alpha").unwrap();
    let d = alpha.default_runner.clone().unwrap();
    assert_eq!(
        (d.name.as_str(), d.state, d.allowed),
        ("lab", RunnerState::Draining, true)
    );
    let default = o.projects.iter().find(|p| p.slug == "default").unwrap();
    assert_eq!(default.default_runner, None);
}

#[tokio::test]
async fn nothing_but_names_and_states_reaches_the_json() {
    let fx = Fx::new().await;
    runner(
        &fx,
        "lab",
        AllowedMode::Everyone,
        &[],
        json!({"max_running": 3}),
    )
    .await;
    fx.set("threads.default_runner", json!("lab")).await;
    set_project_default(&fx, "default", Some("lab")).await;
    let o = options(&fx, member(1)).await;
    let c = fx
        .service
        .runner_choices(&fx.cx(member(1)), Some("default"))
        .await
        .unwrap();
    let text = format!(
        "{}{}",
        serde_json::to_string(&o).unwrap(),
        serde_json::to_string(&c).unwrap()
    );
    for forbidden in [
        "config",
        "secret",
        "store:TOKEN",
        "namespace",
        "backend_identity",
        "k8s:test",
        "account",
        // The profile's capability document; `guest_capabilities` (TC3, E6) lists guest
        // capability names only.
        "\"capabilities\"",
    ] {
        assert!(!text.contains(forbidden), "{forbidden} leaked: {text}");
    }
    let v = serde_json::to_value(&o).unwrap();
    let lab = v["runners"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "lab")
        .unwrap();
    let mut keys: Vec<_> = lab.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    // `guest_capabilities` (capability names) and `local` (a flag) come with TC3.
    assert_eq!(
        keys,
        [
            "guest_capabilities",
            "kind",
            "last_seen",
            "local",
            "max_running",
            "name",
            "running",
            "state"
        ]
    );
}

#[tokio::test]
async fn guests_get_no_runners() {
    let fx = Fx::new().await;
    everyone(&fx, "lab").await;
    let o = options(&fx, guest(3)).await;
    assert!(o.runners.is_empty());
}

#[tokio::test]
async fn the_runners_route_answers_items_and_both_defaults() {
    let fx = Fx::new().await;
    everyone(&fx, "lab").await;
    runner(&fx, "staff", AllowedMode::Admins, &[], json!({})).await;
    fx.pproject("Alpha", &[]).await;
    fx.set("threads.default_runner", json!("lab")).await;
    set_project_default(&fx, "alpha", Some("staff")).await;
    let c = fx
        .service
        .runner_choices(&fx.cx(member(1)), Some("alpha"))
        .await
        .unwrap();
    assert_eq!(c.items, options(&fx, member(1)).await.runners);
    assert_eq!(c.instance_default.unwrap().name, "lab");
    let p = c.project_default.unwrap();
    assert_eq!((p.name.as_str(), p.allowed), ("staff", false));
    let admin_view = fx
        .service
        .runner_choices(&fx.cx(admin(4)), Some("alpha"))
        .await
        .unwrap();
    assert!(admin_view.project_default.unwrap().allowed);
    // No project asked for: no project default.
    let none = fx
        .service
        .runner_choices(&fx.cx(member(1)), None)
        .await
        .unwrap();
    assert_eq!(none.project_default, None);
}

#[tokio::test]
async fn the_runners_route_refuses_agents_and_unseen_projects() {
    let fx = Fx::new().await;
    assert_eq!(
        fx.service
            .runner_choices(&agent_cx(&fx), Some("default"))
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        fx.service
            .runner_choices(&fx.cx(member(1)), Some("nope"))
            .await
            .unwrap_err(),
        ThreadsError::NotFound
    );
    fx.pproject("Alpha", &[]).await;
    let scoped = FakeProjects::scoped(member(1), &[wrapt_projects_api::DEFAULT_PROJECT_ID]);
    assert_eq!(
        fx.service
            .runner_choices(&fx.cx(scoped), Some("alpha"))
            .await
            .unwrap_err(),
        ThreadsError::NotFound
    );
}

#[tokio::test]
async fn a_named_runner_is_pinned_and_never_swapped_for_the_default() {
    let fx = Fx::new().await;
    runner(
        &fx,
        "small",
        AllowedMode::Everyone,
        &[],
        json!({"max_running": 1}),
    )
    .await;
    // The default (`default`) has room; B is "small".
    let first = start(&fx, "takes small", Some("small")).await.unwrap();
    assert_eq!(
        pinned(&fx, &first.summary.key).await.as_deref(),
        Some("small")
    );
    let second = start(&fx, "waits for small", Some("small")).await.unwrap();
    assert_eq!(second.summary.status, ThreadStatus::Queued);
    assert_eq!(second.queue_reason, Some(QueueReason::RunnerBusy));
    assert_eq!(pinned(&fx, &second.summary.key).await, None);
    // The default still has room for a thread that names nothing.
    let third = start(&fx, "default", None).await.unwrap();
    assert_eq!(
        pinned(&fx, &third.summary.key).await.as_deref(),
        Some("default")
    );
}

#[tokio::test]
async fn a_retired_named_runner_is_409_and_a_draining_one_is_422_runner() {
    let fx = Fx::new().await;
    everyone(&fx, "lab").await;
    sqlx::query("UPDATE threads.runner_profile SET draining_since = now() WHERE name = 'lab'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    match start(&fx, "x", Some("lab")).await.unwrap_err() {
        ThreadsError::Invalid(f) => assert_eq!(f[0].pointer, "/runner"),
        other => panic!("{other:?}"),
    }
    sqlx::query("UPDATE threads.runner_profile SET enabled = false, retired_at = now(), draining_since = NULL WHERE name = 'lab'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let err = start(&fx, "x", Some("lab")).await.unwrap_err();
    assert_eq!(err, ThreadsError::RunnerRetired);
    assert_eq!(err.reason(), Some("runner_retired"));
}

#[tokio::test]
async fn a_project_default_pins_new_threads_and_clearing_it_falls_back() {
    let fx = Fx::new().await;
    everyone(&fx, "proj").await;
    everyone(&fx, "inst").await;
    fx.set("threads.default_runner", json!("inst")).await;
    set_project_default(&fx, "default", Some("proj")).await;
    let t = start(&fx, "project", None).await.unwrap();
    assert_eq!(pinned(&fx, &t.summary.key).await.as_deref(), Some("proj"));
    set_project_default(&fx, "default", None).await;
    let t = start(&fx, "instance", None).await.unwrap();
    assert_eq!(pinned(&fx, &t.summary.key).await.as_deref(), Some("inst"));
    // An explicit name still wins over both.
    set_project_default(&fx, "default", Some("proj")).await;
    let t = start(&fx, "named", Some("inst")).await.unwrap();
    assert_eq!(pinned(&fx, &t.summary.key).await.as_deref(), Some("inst"));
}
