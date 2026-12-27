//! OS4b G1: runner profiles in the core (ADR-0117 section 5): resolution order, the sticky pin,
//! announce and the backend-identity guard, `allowed_for`, the shared-profile acknowledgement
//! (B3), the requested runner (M1), the instance default (M3) and the privacy handling of the
//! person references (M4).

use serde_json::json;
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_threads::ThreadsPrivacy;
use wrapt_threads::runner::{
    self, NewProfile, create_profile, patch_profile_config, set_profile_enabled,
};
use wrapt_threads_api::{AllowedFor, AllowedMode, ThreadsError};

use super::support::*;

fn profile(name: &str) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "k8s".to_owned(),
        config: json!({"namespace": name}),
        secret_refs: json!({}),
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some(format!("k8s:test/{name}")),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

async fn runner_of(fx: &Fx, key: &str) -> String {
    sqlx::query_scalar(
        "SELECT s.runner FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.number = $1",
    )
    .bind(number_of(key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn start_on(fx: &Fx, goal: &str, runner: Option<&str>) -> Result<String, ThreadsError> {
    let mut body = json!({ "goal": goal });
    if let Some(r) = runner {
        body["runner"] = json!(r);
    }
    fx.service
        .create(&fx.cx(member(1)), input(body))
        .await
        .map(|t| t.summary.key)
}

fn project() -> uuid::Uuid {
    wrapt_projects_api::DEFAULT_PROJECT_ID
}

async fn with_profiles(fx: &Fx) {
    create_profile(&fx.deps, &profile("lima")).await.unwrap();
    create_profile(&fx.deps, &profile("cloud")).await.unwrap();
    fx.live("lima").await;
    fx.live("cloud").await;
}

#[tokio::test]
async fn resolution_runs_thread_then_project_then_instance() {
    let fx = Fx::new().await;
    with_profiles(&fx).await;

    // Nothing chosen: the enabled profile named `default` (the announced one).
    let a = start_on(&fx, "plain", None).await.unwrap();
    assert_eq!(runner_of(&fx, &a).await, "default");

    // The instance default.
    fx.set("threads.default_runner", json!("lima")).await;
    let b = start_on(&fx, "instance", None).await.unwrap();
    assert_eq!(runner_of(&fx, &b).await, "lima");

    // The project default beats the instance default.
    runner::set_project_default(&fx.deps, project(), Some("cloud"), None)
        .await
        .unwrap();
    let c = start_on(&fx, "project", None).await.unwrap();
    assert_eq!(runner_of(&fx, &c).await, "cloud");

    // The thread's own choice beats both.
    let d = start_on(&fx, "thread", Some("default")).await.unwrap();
    assert_eq!(runner_of(&fx, &d).await, "default");
}

#[tokio::test]
async fn nothing_configured_is_runner_unconfigured() {
    let fx = Fx::new().await;
    // No enabled `default`, no choice: refused with the typed error.
    sqlx::query("DELETE FROM threads.runner_profile")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let err = start_on(&fx, "nothing", None).await.unwrap_err();
    assert_eq!(err, ThreadsError::RunnerUnconfigured);
    assert_eq!(err.reason(), Some("runner_unconfigured"));
    assert_eq!(fx.thread_count().await, 0);

    // An explicit "none" wins over an enabled `default`.
    let fx = Fx::new().await;
    fx.set("threads.default_runner", json!("")).await;
    assert_eq!(
        start_on(&fx, "none", None).await.unwrap_err(),
        ThreadsError::RunnerUnconfigured
    );
    // A disabled default is no default.
    let fx = Fx::new().await;
    set_profile_enabled(&fx.deps, "default", false, None)
        .await
        .unwrap();
    assert_eq!(
        start_on(&fx, "off", None).await.unwrap_err(),
        ThreadsError::RunnerUnconfigured
    );
}

#[tokio::test]
async fn the_runner_is_fixed_per_sandbox() {
    let fx = Fx::new().await;
    with_profiles(&fx).await;
    let key = start_on(&fx, "sticky", None).await.unwrap();
    assert_eq!(runner_of(&fx, &key).await, "default");

    fx.set("threads.default_runner", json!("lima")).await;
    runner::set_project_default(&fx.deps, project(), Some("cloud"), None)
        .await
        .unwrap();
    // Suspend and resume: a second `set_desired`.
    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(runner_of(&fx, &key).await, "default");
    // A new thread follows the new defaults.
    let other = start_on(&fx, "new", None).await.unwrap();
    assert_eq!(runner_of(&fx, &other).await, "cloud");
}

#[tokio::test]
async fn disabling_a_profile_stops_new_starts_only() {
    let fx = Fx::new().await;
    let key = start_on(&fx, "pinned", None).await.unwrap();
    set_profile_enabled(&fx.deps, "default", false, None)
        .await
        .unwrap();
    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    // Resuming the pinned sandbox still works.
    fx.service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(runner_of(&fx, &key).await, "default");
    assert_eq!(
        start_on(&fx, "new", None).await.unwrap_err(),
        ThreadsError::RunnerUnconfigured
    );
}

#[tokio::test]
async fn announce_creates_the_implicit_default_and_guards_the_identity() {
    let fx = Fx::new().await;
    sqlx::query("DELETE FROM threads.runner_profile")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // A fresh instance with nothing announced has no profile.
    assert!(runner::list_profiles(&fx.deps).await.unwrap().is_empty());

    let v = fx
        .announce("default", "k8s", "k8s:fx/default", "unprivileged")
        .await;
    assert!(v.implicit && v.enabled);
    assert_eq!(v.backend_identity.as_deref(), Some("k8s:fx/default"));
    assert_eq!(v.cross_thread, "isolated");

    // A thread pins the profile; now another daemon behind the same name is refused.
    let key = start_on(&fx, "pinned", None).await.unwrap();
    assert_eq!(runner_of(&fx, &key).await, "default");
    let err = runner::announce(
        &fx.deps,
        "default",
        &wrapt_threads_api::internal::RunnerAnnounce {
            kind: "k8s".into(),
            capabilities: json!({}),
            backend_identity: "k8s:other/default".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code.as_str(), "runner_identity_changed");

    // An explicit profile of the same name: another identity is refused while referenced...
    let mut other = profile("default");
    other.backend_identity = Some("k8s:other/default".into());
    assert_eq!(
        create_profile(&fx.deps, &other).await.unwrap_err(),
        ThreadsError::RunnerIdentityChanged
    );
    // ...an equal identity replaces the implicit one.
    let mut same = profile("default");
    same.backend_identity = Some("k8s:fx/default".into());
    let v = create_profile(&fx.deps, &same).await.unwrap();
    assert!(!v.implicit);
    // An explicit profile cannot be replaced again.
    assert!(matches!(
        create_profile(&fx.deps, &same).await.unwrap_err(),
        ThreadsError::Conflict(_)
    ));
}

#[tokio::test]
async fn an_unreferenced_implicit_profile_follows_a_new_identity() {
    let fx = Fx::new().await;
    let v = fx
        .announce("default", "k8s", "k8s:fx/moved", "unprivileged")
        .await;
    assert_eq!(v.backend_identity.as_deref(), Some("k8s:fx/moved"));
}

#[tokio::test]
async fn config_that_decides_the_backend_cannot_move_while_referenced() {
    let fx = Fx::new().await;
    create_profile(&fx.deps, &profile("lima")).await.unwrap();
    fx.live("lima").await;
    // Unreferenced: free to move.
    patch_profile_config(&fx.deps, "lima", &json!({"namespace": "elsewhere"}), None)
        .await
        .unwrap();
    start_on(&fx, "pin", Some("lima")).await.unwrap();
    assert_eq!(
        patch_profile_config(&fx.deps, "lima", &json!({"namespace": "third"}), None)
            .await
            .unwrap_err(),
        ThreadsError::RunnerIdentityChanged
    );
    // A key that does not decide the backend may change.
    patch_profile_config(
        &fx.deps,
        "lima",
        &json!({"namespace": "elsewhere", "note": "x"}),
        None,
    )
    .await
    .unwrap();
}

/// OS4g review B1: the Docker runtime never changes once the profile exists (set, changed or
/// removed), whether or not sandboxes reference it. A new profile name carries a new runtime.
#[tokio::test]
async fn a_docker_runtime_never_changes_on_an_existing_profile() {
    let fx = Fx::new().await;
    let mut docker = profile("lima");
    docker.kind = "docker".to_owned();
    docker.config = json!({"host": "unix:///fx.sock"});
    docker.backend_identity = Some("docker:fx".to_owned());
    create_profile(&fx.deps, &docker).await.unwrap();
    // Unreferenced, none to sysbox: refused.
    assert_eq!(
        patch_profile_config(&fx.deps, "lima", &json!({"runtime": "sysbox"}), None)
            .await
            .unwrap_err(),
        ThreadsError::RunnerIdentityChanged
    );
    let mut boxed = profile("boxed");
    boxed.kind = "docker".to_owned();
    boxed.config = json!({"host": "unix:///fx.sock", "runtime": "sysbox"});
    boxed.backend_identity = Some("docker:fx".to_owned());
    create_profile(&fx.deps, &boxed).await.unwrap();
    // Unreferenced, sysbox removed: refused.
    assert_eq!(
        patch_profile_config(&fx.deps, "boxed", &json!({"runtime": null}), None)
            .await
            .unwrap_err(),
        ThreadsError::RunnerIdentityChanged
    );
    // Referenced: still refused.
    start_on(&fx, "pin", Some("boxed")).await.unwrap();
    assert_eq!(
        patch_profile_config(&fx.deps, "boxed", &json!({"runtime": null}), None)
            .await
            .unwrap_err(),
        ThreadsError::RunnerIdentityChanged
    );
    // The same runtime and other keys are fine.
    patch_profile_config(
        &fx.deps,
        "boxed",
        &json!({"host": "unix:///fx.sock", "runtime": "sysbox", "note": "x"}),
        None,
    )
    .await
    .unwrap();
}

async fn again(
    fx: &Fx,
    identity: &str,
) -> Result<
    wrapt_threads_api::internal::RunnerProfileView,
    wrapt_threads_api::internal::InternalErrorCode,
> {
    runner::announce(
        &fx.deps,
        "lima",
        &wrapt_threads_api::internal::RunnerAnnounce {
            kind: "k8s".into(),
            capabilities: json!({"docker_in_thread": "unprivileged"}),
            backend_identity: identity.to_owned(),
        },
    )
    .await
    .map_err(|e| e.code)
}

/// OS4b PR review M5: an accepted change of the backend settings on a profile nothing references
/// drops the recorded identity, so the next announce records the new backend; once sandboxes
/// reference the profile the guard is back.
#[tokio::test]
async fn an_unreferenced_profile_follows_its_new_backend_settings() {
    let fx = Fx::new().await;
    create_profile(&fx.deps, &profile("lima")).await.unwrap();
    fx.live("lima").await;
    again(&fx, "k8s:test/lima").await.unwrap();
    patch_profile_config(&fx.deps, "lima", &json!({"namespace": "elsewhere"}), None)
        .await
        .unwrap();
    // The control plane now reaches the new backend and says so.
    let v = again(&fx, "k8s:test/elsewhere").await.unwrap();
    assert_eq!(v.backend_identity.as_deref(), Some("k8s:test/elsewhere"));
    // Referenced again: another backend behind the name is refused.
    start_on(&fx, "pin", Some("lima")).await.unwrap();
    assert_eq!(
        again(&fx, "k8s:test/third").await.unwrap_err().as_str(),
        "runner_identity_changed"
    );
}

#[tokio::test]
async fn allowed_for_decides_who_may_name_a_profile() {
    let fx = Fx::new().await;
    for (name, mode, users) in [
        ("everyone", AllowedMode::Everyone, vec![]),
        ("admins", AllowedMode::Admins, vec![]),
        ("listed", AllowedMode::Listed, vec![user(2).as_uuid()]),
    ] {
        let mut p = profile(name);
        p.allowed_for = AllowedFor { mode, users };
        create_profile(&fx.deps, &p).await.unwrap();
    }
    let member1 = fx.cx(member(1));
    let member2 = fx.cx(member(2));
    let admin1 = fx.cx(admin(1));
    let create = |cx: &wrapt_core::Ctx, runner: &str| {
        let cx = cx.clone();
        let service = fx.service.clone();
        let body = input(json!({"goal": "g", "runner": runner}));
        async move { service.create(&cx, body).await }
    };
    assert!(create(&member1, "everyone").await.is_ok());
    assert_eq!(
        create(&member1, "admins").await.unwrap_err(),
        ThreadsError::RunnerNotAllowed
    );
    assert!(create(&admin1, "admins").await.is_ok());
    assert_eq!(
        create(&member1, "listed").await.unwrap_err(),
        ThreadsError::RunnerNotAllowed
    );
    assert!(create(&member2, "listed").await.is_ok());
    assert!(create(&admin1, "listed").await.is_ok());
    // An unknown or disabled profile is a validation error, not a leak of what exists.
    assert!(matches!(
        create(&member1, "missing").await.unwrap_err(),
        ThreadsError::Invalid(_)
    ));
}

#[tokio::test]
async fn a_requested_runner_survives_queueing_and_a_restart() {
    let fx = Fx::new().await;
    with_profiles(&fx).await;
    // No capacity: the thread queues with its choice recorded.
    fx.set("threads.max_running", json!(1)).await;
    fx.set("threads.loop_reserved", json!(0)).await;
    let _first = start_on(&fx, "fills the slot", None).await.unwrap();
    let queued = start_on(&fx, "waits", Some("lima")).await.unwrap();
    let plain = start_on(&fx, "waits too", None).await.unwrap();
    let requested: Option<String> =
        sqlx::query_scalar("SELECT requested_runner FROM threads.thread WHERE number = $1")
            .bind(number_of(&queued))
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(requested.as_deref(), Some("lima"));
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.number = ANY($1)",
    )
    .bind(vec![number_of(&queued), number_of(&plain)])
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 0, "queued threads have no sandbox yet");

    // The instance default changes while they wait: only the non-explicit thread follows it.
    fx.set("threads.default_runner", json!("cloud")).await;
    fx.set("threads.max_running", json!(60)).await;
    wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap();
    assert_eq!(runner_of(&fx, &queued).await, "lima");
    assert_eq!(runner_of(&fx, &plain).await, "cloud");
}

#[tokio::test]
async fn a_shared_profile_on_a_multi_person_instance_needs_an_acknowledgement() {
    let fx = Fx::new().await;
    sqlx::query("DELETE FROM threads.runner_profile")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // Nine fictional members: a shared Docker profile announced fresh is created disabled.
    let v = fx
        .announce("default", "docker", "docker:daemon-1", "privileged-vm")
        .await;
    assert_eq!(v.cross_thread, "shared");
    assert!(!v.enabled && !v.acknowledgement_missing);
    // Enabling without an acknowledgement is refused; with one it is recorded.
    assert!(matches!(
        set_profile_enabled(&fx.deps, "default", true, None)
            .await
            .unwrap_err(),
        ThreadsError::AcknowledgementRequired
    ));
    let v = set_profile_enabled(&fx.deps, "default", true, Some(user(1).as_uuid()))
        .await
        .unwrap();
    assert!(v.enabled);
    let by: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT acknowledged_by FROM threads.runner_profile WHERE name = 'default'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(by, Some(user(1).as_uuid()));

    // The explicit path: created disabled whatever the draft asks.
    let mut p = profile("lima");
    p.kind = "docker".into();
    p.capabilities = json!({"docker_in_thread": "privileged-vm"});
    let v = create_profile(&fx.deps, &p).await.unwrap();
    assert!(!v.enabled && v.cross_thread == "shared");
}

#[tokio::test]
async fn a_shared_default_with_sandboxes_is_grandfathered_and_flagged() {
    let fx = Fx::new().await;
    // An upgraded Docker installation: the sandbox exists, the profile row is re-announced.
    let key = start_on(&fx, "old", None).await.unwrap();
    sqlx::query("DELETE FROM threads.runner_profile")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let v = fx
        .announce("default", "docker", "docker:daemon-1", "privileged-vm")
        .await;
    assert!(v.enabled && v.acknowledgement_missing);
    // It keeps starting and resuming threads.
    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    let again = start_on(&fx, "new", None).await.unwrap();
    assert_eq!(runner_of(&fx, &again).await, "default");
    // The acknowledgement clears the flag.
    let v = set_profile_enabled(&fx.deps, "default", true, Some(user(1).as_uuid()))
        .await
        .unwrap();
    assert!(!v.acknowledgement_missing);
}

#[tokio::test]
async fn a_single_member_instance_needs_no_acknowledgement() {
    let fx = Fx::new().await;
    sqlx::query(
        "UPDATE identity.\"user\" SET status = 'suspended' WHERE id <> $1 AND NOT is_system",
    )
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM threads.runner_profile")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let v = fx
        .announce("default", "docker", "docker:daemon-1", "privileged-vm")
        .await;
    assert!(v.enabled);
}

#[tokio::test]
async fn erasing_a_person_removes_them_from_runner_profiles() {
    let fx = Fx::new().await;
    let mut p = profile("listed");
    p.allowed_for = AllowedFor {
        mode: AllowedMode::Listed,
        users: vec![user(2).as_uuid(), user(4).as_uuid()],
    };
    p.by = Some(user(2).as_uuid());
    create_profile(&fx.deps, &p).await.unwrap();
    sqlx::query("UPDATE threads.runner_profile SET acknowledged_by = $1 WHERE name = 'listed'")
        .bind(user(2).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();

    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(2).as_uuid()];
    let s = s.normalized();
    let handler = ThreadsPrivacy::new(fx.deps.clone());
    let cx = PrivacyCtx::system("threads", fx.clock.clone(), LegalHolds::empty(), None);
    let found = handler.find(&cx, &s).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "threads.runner_profile" && f.count == 1),
        "{found:?}"
    );
    handler
        .erase(&cx, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    let (users, by, updated): (serde_json::Value, Option<uuid::Uuid>, Option<uuid::Uuid>) =
        sqlx::query_as(
            "SELECT allowed_for->'users', acknowledged_by, updated_by
             FROM threads.runner_profile WHERE name = 'listed'",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(users, json!([user(4).as_uuid()]));
    assert_eq!((by, updated), (None, None));
    // The profile and its configuration stay.
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.runner_profile WHERE name = 'listed'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(kept, 1);
    assert!(
        handler
            .find(&cx, &s)
            .await
            .unwrap()
            .iter()
            .all(|f| f.store != "threads.runner_profile")
    );
}

/// OS4b PR review M6: the person who changed a project's default runner is found, exported and
/// erased; the runner profiles that name a person are exported as well as found and scrubbed.
#[tokio::test]
async fn project_defaults_and_profiles_are_found_exported_and_erased() {
    let fx = Fx::new().await;
    let mut p = profile("listed");
    p.allowed_for = AllowedFor {
        mode: AllowedMode::Listed,
        users: vec![user(2).as_uuid()],
    };
    p.by = Some(user(2).as_uuid());
    create_profile(&fx.deps, &p).await.unwrap();
    sqlx::query(
        "INSERT INTO threads.project_setting (platform_project_id, default_runner, updated_by)
         VALUES ($1, 'listed', $2)",
    )
    .bind(project())
    .bind(user(2).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();

    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(2).as_uuid()];
    let s = s.normalized();
    let handler = ThreadsPrivacy::new(fx.deps.clone());
    let cx = PrivacyCtx::system("threads", fx.clock.clone(), LegalHolds::empty(), None);

    let found = handler.find(&cx, &s).await.unwrap();
    for store in ["threads.runner_profile", "threads.project_setting"] {
        assert!(
            found.iter().any(|f| f.store == store && f.count == 1),
            "{store} not found: {found:?}"
        );
    }
    let bundle = handler.export(&cx, &s).await.unwrap();
    for store in ["threads.runner_profile", "threads.project_setting"] {
        assert!(
            bundle.sections.iter().any(|s| s.store == store),
            "{store} not exported"
        );
    }
    let exported =
        serde_json::to_string(&bundle.sections.iter().map(|s| &s.rows).collect::<Vec<_>>())
            .unwrap();
    assert!(
        !exported.contains("namespace"),
        "a profile's config is not personal data"
    );

    handler
        .erase(&cx, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    let updated_by: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT updated_by FROM threads.project_setting WHERE platform_project_id = $1",
    )
    .bind(project())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(updated_by, None);
    // The default itself stays.
    let default: Option<String> = sqlx::query_scalar(
        "SELECT default_runner FROM threads.project_setting WHERE platform_project_id = $1",
    )
    .bind(project())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(default.as_deref(), Some("listed"));
    assert!(
        handler.find(&cx, &s).await.unwrap().iter().all(|f| {
            f.store != "threads.runner_profile" && f.store != "threads.project_setting"
        })
    );
}
