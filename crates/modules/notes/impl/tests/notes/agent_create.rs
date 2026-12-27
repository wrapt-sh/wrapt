//! AG7 D10: an agent creates a page only when its own write policy applies and the destination's
//! effective agent policy is `direct`; `create_request` makes the service-level key idempotent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::agent::Confidence;
use wrapt_core::principal::PolicyMode;
use wrapt_notes_api::{AgentPolicy, CreateNote, NotePatch, NotesError, Space, SpacePatch};

use crate::support::pages::create;
use crate::support::{ADMIN, Fx};

const MAYA: u128 = 2;

async fn run_cx(fx: &Fx, subject: &str, mode: PolicyMode) -> Ctx {
    fx.agent_cx_resolved(ADMIN, subject, mode).await
}

async fn set_space_policy(fx: &Fx, space: &Space, policy: AgentPolicy) {
    let cx = fx.cx_of(ADMIN).await;
    fx.service
        .update_space(
            &cx,
            space.id,
            SpacePatch {
                default_agent_policy: Some(policy),
                ..SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
}

async fn set_page_policy(fx: &Fx, key: &str, policy: Option<AgentPolicy>) {
    let cx = fx.cx_of(ADMIN).await;
    fx.service
        .update(
            &cx,
            key,
            NotePatch {
                agent_policy: Some(policy),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
}

async fn pages(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM notes.note")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn child_jobs(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM jobs.job WHERE kind = 'notes.child_block'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_agent_with_a_direct_policy_creates_a_page_in_a_direct_space() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let cx = run_cx(&fx, "L-1/run-1", PolicyMode::Direct).await;
    let note = fx
        .service
        .create(&cx, create(&space, None, "Weekly work digest"))
        .await
        .unwrap();
    assert!(note.created_by_agent);
    assert_eq!(note.title, "Weekly work digest");
    match &note.created_by.via {
        Actor::Agent { agent, user_id } => {
            assert_eq!(agent.reference.to_string(), "L-1/run-1");
            assert_eq!(*user_id, note.created_by.user_id);
        }
        other => panic!("expected the agent actor, got {other:?}"),
    }
    assert_eq!(pages(&fx).await, 1);
}

#[tokio::test]
async fn a_parent_page_can_receive_an_agent_child_when_every_policy_is_direct() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let parent = fx.note(ADMIN, &space, "Reports").await;
    let cx = run_cx(&fx, "L-1/run-1", PolicyMode::Direct).await;
    let child = fx
        .service
        .create(&cx, create(&space, Some(&parent), "Week 1"))
        .await
        .unwrap();
    assert_eq!(child.parent.as_deref(), Some(parent.key.as_str()));
    assert_eq!(child_jobs(&fx).await, 1);
}

#[tokio::test]
async fn a_review_or_read_only_space_refuses_agent_creates_with_no_side_effect() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let parent = fx.note(ADMIN, &space, "Reports").await;
    let (pages_before, jobs_before) = (pages(&fx).await, child_jobs(&fx).await);
    let cx = run_cx(&fx, "L-1/run-1", PolicyMode::Direct).await;
    for policy in [AgentPolicy::Review, AgentPolicy::ReadOnly] {
        set_space_policy(&fx, &space, policy).await;
        for parent in [None, Some(&parent)] {
            let error = fx
                .service
                .create(&cx, create(&space, parent, "Agent page"))
                .await
                .unwrap_err();
            assert_eq!(error, NotesError::NotForAgents, "{policy:?}");
        }
    }
    assert_eq!(pages(&fx).await, pages_before);
    assert_eq!(child_jobs(&fx).await, jobs_before);
}

#[tokio::test]
async fn a_parent_page_policy_overrides_a_direct_space_and_is_inherited_by_descendants() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let top = fx.note(ADMIN, &space, "Locked").await;
    let middle = fx.child(ADMIN, &space, Some(&top), "Inherits").await;
    let (pages_before, jobs_before) = (pages(&fx).await, child_jobs(&fx).await);
    let cx = run_cx(&fx, "L-1/run-1", PolicyMode::Direct).await;
    for policy in [AgentPolicy::Review, AgentPolicy::ReadOnly] {
        set_page_policy(&fx, &top.key, Some(policy)).await;
        // The grandchild's parent inherits the nearest ancestor's policy.
        for parent in [&top, &middle] {
            let error = fx
                .service
                .create(&cx, create(&space, Some(parent), "Agent page"))
                .await
                .unwrap_err();
            assert_eq!(
                error,
                NotesError::NotForAgents,
                "{policy:?} under {}",
                parent.key
            );
        }
    }
    assert_eq!(pages(&fx).await, pages_before);
    assert_eq!(child_jobs(&fx).await, jobs_before);
    // A direct page inside a read-only space is a direct destination.
    set_page_policy(&fx, &top.key, Some(AgentPolicy::Direct)).await;
    set_space_policy(&fx, &space, AgentPolicy::ReadOnly).await;
    fx.service
        .create(&cx, create(&space, Some(&top), "Allowed"))
        .await
        .unwrap();
}

#[tokio::test]
async fn only_a_direct_caller_policy_may_create() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let (pages_before, jobs_before) = (pages(&fx).await, child_jobs(&fx).await);
    let modes = [
        PolicyMode::Review,
        PolicyMode::RecordOnly,
        PolicyMode::Deny,
        PolicyMode::DirectAbove {
            min_confidence: Confidence::from_thousandths(900).unwrap(),
        },
    ];
    for mode in modes {
        let cx = run_cx(&fx, "L-1/run-1", mode).await;
        let error = fx
            .service
            .create(&cx, create(&space, None, "Agent page"))
            .await
            .unwrap_err();
        assert_eq!(error, NotesError::NotForAgents, "{mode:?}");
    }
    assert_eq!(pages(&fx).await, pages_before);
    assert_eq!(child_jobs(&fx).await, jobs_before);
}

#[tokio::test]
async fn an_agent_can_attach_at_create_under_direct_policies() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let target = fx.note(ADMIN, &space, "Fictional attachment").await;
    let cx = run_cx(&fx, "L-1/run-1", PolicyMode::Direct).await;
    let mut input = create(&space, None, "Agent page");
    input.attach_to = vec![target.key.clone()];
    let page = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(page.attached[0].reference, target.key);
    assert_eq!(pages(&fx).await, 2);
}

#[tokio::test]
async fn every_other_agent_mutation_stays_refused_even_with_direct_policies() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let note = fx.note(ADMIN, &space, "Page").await;
    let cx = run_cx(&fx, "L-1/run-1", PolicyMode::Direct).await;
    assert_eq!(
        fx.service.trash(&cx, &note.key).await.unwrap_err(),
        NotesError::NotForAgents
    );
    let patch = NotePatch {
        title: Some("Renamed".to_owned()),
        ..NotePatch::default()
    };
    assert_eq!(
        fx.service
            .update(&cx, &note.key, patch, Some(note.version))
            .await
            .unwrap_err(),
        NotesError::NotForAgents
    );
}

fn keyed(space: &Space, title: &str, key: &str) -> CreateNote {
    CreateNote {
        idempotency_key: Some(key.to_owned()),
        ..create(space, None, title)
    }
}

#[tokio::test]
async fn the_same_key_and_request_return_the_original_page() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let cx = fx.cx_of(MAYA).await;
    let first = fx
        .service
        .create(&cx, keyed(&space, "Once", "k-1"))
        .await
        .unwrap();
    let again = fx
        .service
        .create(&cx, keyed(&space, "Once", "k-1"))
        .await
        .unwrap();
    assert_eq!(first.id, again.id);
    assert_eq!(first.key, again.key);
    assert_eq!(pages(&fx).await, 1);
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.create_request")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, 1);
    // A request without a key is never deduplicated.
    fx.service
        .create(&cx, create(&space, None, "Once"))
        .await
        .unwrap();
    assert_eq!(pages(&fx).await, 2);
}

#[tokio::test]
async fn a_replay_after_the_callers_own_work_failed_still_returns_the_page() {
    // The create committed; whatever the caller did next failed. Asking again with the same key
    // finds the committed page, even though the caller's later work left no trace.
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let cx = run_cx(&fx, "L-1/run-1", PolicyMode::Direct).await;
    let first = fx
        .service
        .create(&cx, keyed(&space, "Digest", "effect-1"))
        .await
        .unwrap();
    fx.clock.advance(jiff::SignedDuration::from_secs(600));
    let retry = fx
        .service
        .create(&cx, keyed(&space, "Digest", "effect-1"))
        .await
        .unwrap();
    assert_eq!(first.key, retry.key);
    assert_eq!(pages(&fx).await, 1);
    assert_eq!(child_jobs(&fx).await, 0);
}

#[tokio::test]
async fn a_reused_key_with_another_request_is_refused() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let cx = fx.cx_of(MAYA).await;
    fx.service
        .create(&cx, keyed(&space, "One", "k-1"))
        .await
        .unwrap();
    let error = fx
        .service
        .create(&cx, keyed(&space, "Two", "k-1"))
        .await
        .unwrap_err();
    assert_eq!(error, NotesError::IdempotencyKeyReused);
    assert_eq!(
        wrapt_core::HasErrorCode::error_code(&error),
        wrapt_core::ErrorCode::IdempotencyKeyReused
    );
    assert_eq!(pages(&fx).await, 1);
}

#[tokio::test]
async fn keys_are_scoped_to_the_caller_and_to_the_agent_subject() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let maya = fx.cx_of(MAYA).await;
    let admin = fx.cx_of(ADMIN).await;
    let run1 = run_cx(&fx, "L-1/run-1", PolicyMode::Direct).await;
    let run2 = run_cx(&fx, "L-1/run-2", PolicyMode::Direct).await;
    let mut keys = Vec::new();
    for cx in [&maya, &admin, &run1, &run2] {
        let note = fx
            .service
            .create(cx, keyed(&space, "Same", "shared"))
            .await
            .unwrap();
        keys.push(note.key);
    }
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 4, "two callers never share a key");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_duplicates_create_one_page() {
    let fx = Fx::new().await;
    let space = fx.workspace("Digests").await;
    let cx = fx.cx_of(MAYA).await;
    let results = futures_util::future::join_all((0..4).map(|_| {
        let (service, cx, input) = (
            fx.service.clone(),
            cx.clone(),
            keyed(&space, "Race", "race-1"),
        );
        async move { service.create(&cx, input).await }
    }))
    .await;
    let mut keys: Vec<String> = results.into_iter().map(|r| r.unwrap().key).collect();
    keys.dedup();
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert_eq!(pages(&fx).await, 1);
}
