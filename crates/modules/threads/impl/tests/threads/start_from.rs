//! The start branch (threads-composer TC3, E6): `CreateThread.base_branch` becomes
//! `RepoSpec.start_from` in the binding, with its validation and the `start_from_v1` gate.

use super::support::*;
use serde_json::{Value, json};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CAPABILITY_START_FROM_V1, CommandsQuery, MachineInfo, RepoSpec, StateReport, Transition,
};
use wrapt_threads_api::{SandboxState, ThreadsError};

use crate::support::http::Api;

fn pointers(e: &ThreadsError) -> Vec<String> {
    match e {
        ThreadsError::Invalid(errors) => errors.iter().map(|f| f.pointer.clone()).collect(),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

async fn create(fx: &Fx, body: Value) -> Result<wrapt_threads_api::Thread, ThreadsError> {
    fx.service.create(&fx.cx(member(1)), input(body)).await
}

/// A project of two repositories with different bases.
async fn two_repos(fx: &Fx) -> uuid::Uuid {
    fx.pproject("App", &[("acme/app", "main"), ("acme/docs", "trunk")])
        .await
}

async fn ready(fx: &Fx, sandbox_id: &str, capabilities: &[&str]) {
    report(
        fx,
        sandbox_id,
        Transition::Attach,
        SandboxState::Ready,
        capabilities,
    )
    .await;
}

async fn report(
    fx: &Fx,
    sandbox_id: &str,
    transition: Transition,
    state: SandboxState,
    capabilities: &[&str],
) {
    let r = StateReport {
        epoch: None,
        runner_user: None,
        generation: 1,
        transition,
        attempt: 1,
        state,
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
    sandbox::report_state(&fx.deps, sandbox_id, &r)
        .await
        .unwrap();
}

async fn status(fx: &Fx, number: i64) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT status, failure_class, failure_detail FROM threads.thread WHERE number = $1",
    )
    .bind(number)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

fn by_repo(repos: &[RepoSpec]) -> Vec<(String, String, Option<String>)> {
    repos
        .iter()
        .map(|r| (r.repo.clone(), r.base_branch.clone(), r.start_from.clone()))
        .collect()
}

#[tokio::test]
async fn the_start_branch_reaches_each_repo_of_the_binding_and_the_command() {
    let fx = Fx::new().await;
    let project = two_repos(&fx).await;
    create(
        &fx,
        json!({"goal": "from a branch", "project": project, "base_branch": "release-2"}),
    )
    .await
    .unwrap();
    create(&fx, json!({"goal": "plain", "project": project}))
        .await
        .unwrap();

    let expected = |start: Option<&str>| {
        vec![
            (
                "acme/app".to_owned(),
                "main".to_owned(),
                start.map(str::to_owned),
            ),
            (
                "acme/docs".to_owned(),
                "trunk".to_owned(),
                start.map(str::to_owned),
            ),
        ]
    };
    // The binding.
    let with = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert_eq!(by_repo(&with.repos), expected(Some("release-2")));
    let without = sandbox::binding(&fx.deps, "th-2").await.unwrap();
    assert_eq!(by_repo(&without.repos), expected(None));
    let wire = serde_json::to_value(&without.repos).unwrap();
    assert!(
        wire.as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("start_from").is_none()),
        "absent, not null: {wire}"
    );
    // The command feed.
    let feed = sandbox::commands(&fx.deps, &CommandsQuery::default())
        .await
        .unwrap()
        .expect("commands");
    let repos_of = |sb: &str| {
        by_repo(
            &feed
                .commands
                .iter()
                .find(|c| c.sandbox == sb)
                .unwrap()
                .repos,
        )
    };
    assert_eq!(repos_of("th-1"), expected(Some("release-2")));
    assert_eq!(repos_of("th-2"), expected(None));
}

#[tokio::test]
async fn a_start_branch_with_a_work_branch_is_a_422_at_base_branch() {
    let fx = Fx::new().await;
    let project = two_repos(&fx).await;
    let e = create(
        &fx,
        json!({"goal": "x", "project": project, "branch": "th-1/x", "base_branch": "main"}),
    )
    .await
    .unwrap_err();
    assert_eq!(pointers(&e), ["/base_branch"]);
    assert_eq!(fx.thread_count().await, 0);
}

#[tokio::test]
async fn malformed_start_branch_names_are_a_422_at_base_branch() {
    let fx = Fx::new().await;
    let project = two_repos(&fx).await;
    for bad in ["-x", "a..b", "a/.b", "x.lock", "a b", ""] {
        let e = create(
            &fx,
            json!({"goal": "x", "project": project, "base_branch": bad}),
        )
        .await
        .unwrap_err();
        assert_eq!(pointers(&e), ["/base_branch"], "{bad:?}");
    }
    assert_eq!(fx.thread_count().await, 0);
}

#[tokio::test]
async fn a_runner_whose_newest_guest_lacks_start_from_v1_refuses_a_start_branch() {
    let fx = Fx::new().await;
    let project = two_repos(&fx).await;
    fx.announce("lima", "k8s", "k8s:fx/lima", "unprivileged")
        .await;
    fx.announce("fresh", "k8s", "k8s:fx/fresh", "unprivileged")
        .await;
    // A host runner: the server's own code, so it has every capability whatever was reported.
    sqlx::query(
        "UPDATE identity.\"user\" SET status = 'suspended' WHERE id <> $1 AND NOT is_system",
    )
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let mut enabled = fx.deps.clone();
    enabled.host_runner_enabled = true;
    wrapt_threads::runner::create_profile(
        &enabled,
        &wrapt_threads::runner::NewProfile {
            name: "hostp".to_owned(),
            kind: "host".to_owned(),
            config: json!({"root": "/srv/wp-host"}),
            secret_refs: json!({}),
            capabilities: json!({"docker_in_thread": "none", "isolation": "process"}),
            backend_identity: Some("host:laptop.example".to_owned()),
            allowed_for: wrapt_threads_api::AllowedFor::default(),
            enabled: true,
            by: None,
        },
    )
    .await
    .unwrap();
    fx.live("hostp").await;
    // A thread on lima whose older guest announced capabilities, but not start_from_v1. A
    // machine with no list at all says nothing about the runner (the start guard catches it).
    create(&fx, json!({"goal": "old", "runner": "lima"}))
        .await
        .unwrap();
    ready(&fx, "th-1", &["skills_v1"]).await;
    let branch = |runner: &str| json!({"goal": "x", "project": project, "runner": runner, "base_branch": "release-2"});
    let e = create(&fx, branch("lima")).await.unwrap_err();
    assert_eq!(pointers(&e), ["/base_branch"]);
    // A runner no guest reported on, and a host runner, accept.
    create(&fx, branch("fresh")).await.unwrap();
    create(&fx, branch("hostp")).await.unwrap();
    // Once its newest guest announces the capability, lima accepts too.
    fx.advance(10);
    create(&fx, json!({"goal": "new", "runner": "lima"}))
        .await
        .unwrap();
    ready(&fx, "th-4", &[CAPABILITY_START_FROM_V1]).await;
    create(&fx, branch("lima")).await.unwrap();
}

#[tokio::test]
async fn the_runner_option_lists_what_its_newest_guest_announced() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.announce("lima", "k8s", "k8s:fx/lima", "unprivileged")
        .await;
    fx.announce("fresh", "k8s", "k8s:fx/fresh", "unprivileged")
        .await;
    for name in ["lima", "fresh"] {
        sqlx::query("UPDATE threads.runner_profile SET enabled = true WHERE name = $1")
            .bind(name)
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
    let caps = |body: &Value, name: &str| -> Vec<String> {
        body["runners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("{name} listed: {body}"))["guest_capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap().to_owned())
            .collect()
    };
    let options = || async {
        let r = api
            .call(
                "tok-ann",
                "GET",
                "/api/v1/threads/options",
                "/api/v1/threads/options",
                &[],
                None,
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
        r.body
    };
    // Nothing reported on `fresh`: every capability this server knows.
    assert!(caps(&options().await, "fresh").contains(&CAPABILITY_START_FROM_V1.to_owned()));
    // An old guest on lima.
    create(fx, json!({"goal": "old", "runner": "lima"}))
        .await
        .unwrap();
    ready(fx, "th-1", &["skills_v1"]).await;
    assert_eq!(caps(&options().await, "lima"), ["skills_v1"]);
    // A newer guest on lima announces more.
    fx.advance(10);
    create(fx, json!({"goal": "new", "runner": "lima"}))
        .await
        .unwrap();
    ready(fx, "th-2", &["skills_v1", CAPABILITY_START_FROM_V1]).await;
    assert_eq!(
        caps(&options().await, "lima"),
        ["skills_v1", CAPABILITY_START_FROM_V1]
    );
}

/// The capabilities `/threads/options` lists for the runner `name`.
async fn listed_capabilities(api: &Api, name: &str) -> Vec<String> {
    let r = api
        .call(
            "tok-ann",
            "GET",
            "/api/v1/threads/options",
            "/api/v1/threads/options",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.body["runners"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["name"] == name)
        .unwrap_or_else(|| panic!("{name} listed: {}", r.body))["guest_capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_newer_machine_whose_guest_announced_nothing_yet_keeps_the_runners_capabilities() {
    let api = Api::new().await;
    let fx = &api.fx;
    let project = two_repos(fx).await;
    fx.announce("lima", "k8s", "k8s:fx/lima", "unprivileged")
        .await;
    sqlx::query("UPDATE threads.runner_profile SET enabled = true WHERE name = 'lima'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    create(fx, json!({"goal": "first", "runner": "lima"}))
        .await
        .unwrap();
    ready(fx, "th-1", &[CAPABILITY_START_FROM_V1]).await;
    // A newer sandbox on lima is claimed: the control plane reports its machine before the
    // guest announces anything (claim and attach send no capabilities).
    fx.advance(10);
    create(fx, json!({"goal": "second", "runner": "lima"}))
        .await
        .unwrap();
    report(fx, "th-2", Transition::Claim, SandboxState::Attaching, &[]).await;
    assert!(
        listed_capabilities(&api, "lima")
            .await
            .contains(&CAPABILITY_START_FROM_V1.to_owned())
    );
    create(
        fx,
        json!({"goal": "x", "project": project, "runner": "lima", "base_branch": "release-2"}),
    )
    .await
    .unwrap();
}

const GAP: &str = "this machine image cannot start from a branch; rebuild the thread image (it needs the start_from_v1 capability)";

#[tokio::test]
async fn a_start_branch_on_a_machine_without_the_capability_fails_the_start() {
    let fx = Fx::new().await;
    let project = two_repos(&fx).await;
    create(
        &fx,
        json!({"goal": "a", "project": project, "base_branch": "release-2"}),
    )
    .await
    .unwrap();
    create(&fx, json!({"goal": "plain", "project": project}))
        .await
        .unwrap();
    ready(&fx, "th-1", &["skills_v1", "harness_v1"]).await;
    let (state, class, detail) = status(&fx, 1).await;
    assert_eq!(state, "failed");
    // Not `repo_access`: no grant in Admin, Integrations helps an old image.
    assert_eq!(class.as_deref(), Some("driver_failed"));
    assert_eq!(detail.as_deref(), Some(GAP));
    let step: (String, Option<String>) = sqlx::query_as(
        "SELECT state, detail FROM threads.provision_step WHERE key = 'fetch_repos'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(step, ("failed".to_owned(), Some(GAP.to_owned())));
    // Without a start branch the same machine is fine.
    ready(&fx, "th-2", &["skills_v1", "harness_v1"]).await;
    assert_eq!(status(&fx, 2).await.0, "provisioning");
}

#[tokio::test]
async fn a_start_branch_on_a_machine_with_the_capability_proceeds() {
    let fx = Fx::new().await;
    let project = two_repos(&fx).await;
    create(
        &fx,
        json!({"goal": "a", "project": project, "base_branch": "release-2"}),
    )
    .await
    .unwrap();
    ready(&fx, "th-1", &[CAPABILITY_START_FROM_V1]).await;
    assert_eq!(status(&fx, 1).await.0, "provisioning");
}
