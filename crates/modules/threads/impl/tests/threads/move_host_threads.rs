//! The move's worktree-runner check (OV4f plan D13): the open threads on a `host` runner profile
//! are listed with their owners' names, and the ones the administrator decided to end are ended.

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_threads::runner::{NewProfile, create_profile};
use wrapt_threads_api::{AllowedFor, ThreadStatus, ThreadsError};

use super::support::*;

fn host(name: &str) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "host".to_owned(),
        config: json!({"root": "/srv/wp-host"}),
        secret_refs: json!({}),
        capabilities: json!({"docker_in_thread": "none", "isolation": "process"}),
        backend_identity: Some("host:laptop.example".to_owned()),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

/// A single-member instance with an enabled host profile `hostp`.
async fn host_world() -> Fx {
    let fx = Fx::new().await;
    sqlx::query(
        "UPDATE identity.\"user\" SET status = 'suspended' WHERE id <> $1 AND NOT is_system",
    )
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let mut deps = fx.deps.clone();
    deps.host_runner_enabled = true;
    create_profile(&deps, &host("hostp")).await.unwrap();
    fx.live_as("hostp", "plane", Some("o1")).await;
    fx.live_as("default", "plane", Some("o1")).await;
    fx
}

async fn start(fx: &Fx, goal: &str, runner: Option<&str>) -> String {
    let value = match runner {
        Some(r) => json!({"goal": goal, "runner": r}),
        None => json!({"goal": goal}),
    };
    fx.service
        .create(&fx.cx(member(1)), input(value))
        .await
        .unwrap()
        .summary
        .key
}

async fn status(fx: &Fx, key: &str) -> String {
    sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
        .bind(number_of(key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_open_thread_on_a_host_profile_is_listed_and_one_elsewhere_or_over_is_not() {
    let fx = host_world().await;
    let on_host = start(&fx, "on the host", Some("hostp")).await;
    let on_docker = start(&fx, "in a container", None).await;
    let ended = start(&fx, "already over", Some("hostp")).await;
    fx.service
        .finish(
            &fx.cx(member(1)),
            &ended,
            wrapt_threads_api::FinishThread {
                result: None,
                force: true,
            },
            None,
        )
        .await
        .unwrap();

    let list = fx
        .service
        .host_threads_open(&fx.cx(admin(1)))
        .await
        .unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].key, on_host);
    assert_eq!(list[0].title, "on the host");
    assert_eq!(list[0].runner, "hostp");
    assert!(!list[0].owner_name.is_empty() && !list[0].owner_name.contains('-'));
    assert!(!list[0].status.is_terminal());
    assert!(list.iter().all(|t| t.key != on_docker && t.key != ended));

    // An administrator only; never a member.
    assert_eq!(
        fx.service
            .host_threads_open(&fx.cx(member(1)))
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
}

#[tokio::test]
async fn ending_for_a_move_finishes_the_named_threads_and_only_those() {
    let fx = host_world().await;
    let a = start(&fx, "one", Some("hostp")).await;
    let b = start(&fx, "two", Some("hostp")).await;
    let system = Ctx::system("relocation.freeze", fx.clock.clone());
    assert_eq!(
        fx.service
            .end_threads_for_move(&fx.cx(member(1)), std::slice::from_ref(&a))
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        fx.service
            .end_threads_for_move(&system, std::slice::from_ref(&a))
            .await
            .unwrap(),
        1
    );
    assert_eq!(status(&fx, &a).await, ThreadStatus::Done.as_str());
    assert_ne!(status(&fx, &b).await, "done");
    // Ending it again changes nothing; a malformed key is refused.
    assert_eq!(
        fx.service
            .end_threads_for_move(&system, std::slice::from_ref(&a))
            .await
            .unwrap(),
        0
    );
    assert!(matches!(
        fx.service
            .end_threads_for_move(&system, &["nonsense".to_owned()])
            .await,
        Err(ThreadsError::Invalid(_))
    ));
    // The ended thread is no longer listed.
    let list = fx.service.host_threads_open(&system).await.unwrap();
    assert_eq!(list.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), [b]);
}
