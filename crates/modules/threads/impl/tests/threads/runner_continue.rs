//! OV4e group D: "Continue on another runner" (plan D7): moving a thread that has not started,
//! continuing a pinned one from its work branch with a summary, and every refusal.

use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_threads::sandbox;
use wrapt_threads_api::{
    AddContext, AddMember, BucketSharing, ContinueOnRunner, ContinueOutcome, LinkPr, MemberRole,
    QueueReason, Thread, ThreadStatus, ThreadsError,
};

use crate::support::*;

async fn runner(fx: &Fx, name: &str, max: Option<u32>, live: bool) {
    let caps = match max {
        Some(m) => json!({"max_running": m}),
        None => json!({}),
    };
    fx.announce_with(name, "k8s", &format!("k8s:test/{name}"), caps)
        .await;
    if live {
        fx.live(name).await;
    }
}

async fn seat(fx: &Fx) {
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        6,
        pooling::TOKEN_A,
    )
    .await;
}

async fn on(fx: &Fx, body: Value) -> Thread {
    fx.service
        .create(&fx.cx(member(1)), input(body))
        .await
        .unwrap()
}

fn cont(runner: &str) -> ContinueOnRunner {
    ContinueOnRunner {
        runner: runner.to_owned(),
        expected_version: None,
    }
}

async fn go(
    fx: &Fx,
    cx: &Ctx,
    key: &str,
    runner: &str,
) -> Result<wrapt_threads_api::ContinueOnRunnerResult, ThreadsError> {
    fx.service
        .continue_on_runner(cx, key, cont(runner), None)
        .await
}

fn pointer_is(err: ThreadsError, pointer: &str) {
    match err {
        ThreadsError::Invalid(fields) => assert_eq!(fields[0].pointer, pointer),
        other => panic!("expected 422 {pointer}, got {other:?}"),
    }
}

async fn audit(fx: &Fx, action: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = $1 ORDER BY occurred_at")
        .bind(action)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

async fn system_lines(fx: &Fx, key: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT e.payload ->> 'text' FROM threads.event e JOIN threads.thread t ON t.id = e.thread_id
         WHERE t.number = $1 AND e.kind = 'system' ORDER BY e.seq",
    )
    .bind(number_of(key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn sandbox_runner(fx: &Fx, key: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT s.runner FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.number = $1",
    )
    .bind(number_of(key))
    .fetch_optional(fx.test.admin())
    .await
    .unwrap()
}

async fn project_of(fx: &Fx, key: &str) -> Option<uuid::Uuid> {
    sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE number = $1")
        .bind(number_of(key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

fn agent_cx(fx: &Fx) -> Ctx {
    let (actor, principal) = agent(1);
    Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

/// A thread of Ann's pinned to `lima` (it ran there) and waiting for it: `lima` is full.
async fn pinned_waiting(fx: &Fx, body: Value) -> Thread {
    let t = on(fx, body).await;
    assert_eq!(
        sandbox_runner(fx, &t.summary.key).await.as_deref(),
        Some("lima")
    );
    fx.report_sandbox(&t.summary.key, "suspended_hot").await;
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        &t.summary.key,
    )
    .await;
    on(fx, json!({"goal": "takes lima", "runner": "lima"})).await;
    let resumed = fx
        .service
        .resume(&fx.cx(member(1)), &t.summary.key, None)
        .await
        .unwrap();
    assert_eq!(resumed.queue_reason, Some(QueueReason::RunnerBusy));
    resumed
}

#[tokio::test]
async fn a_thread_that_never_started_is_moved_to_the_picked_runner() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "lab-docker", None, false).await;
    runner(&fx, "k8s-prod", None, true).await;
    let t = on(&fx, json!({"goal": "waits", "runner": "lab-docker"})).await;
    assert_eq!(t.queue_reason, Some(QueueReason::RunnerOffline));
    assert_eq!(sandbox_runner(&fx, &t.summary.key).await, None);

    let got = go(&fx, &fx.cx(member(1)), &t.summary.key, "k8s-prod")
        .await
        .unwrap();
    assert_eq!(got.outcome, ContinueOutcome::Moved);
    assert_eq!(got.thread.key, t.summary.key, "the same thread");
    assert!(got.thread.version > t.summary.version);
    assert_ne!(got.thread.status, ThreadStatus::Queued, "admitted at once");
    assert_eq!(fx.thread_count().await, 1);
    let requested: Option<String> = fx
        .scalar(
            "SELECT requested_runner FROM threads.thread WHERE number = $1::bigint",
            &number_of(&t.summary.key).to_string(),
        )
        .await;
    assert_eq!(requested.as_deref(), Some("k8s-prod"));
    assert_eq!(
        sandbox_runner(&fx, &t.summary.key).await.as_deref(),
        Some("k8s-prod"),
        "pinned to the picked runner"
    );
    let rows = audit(&fx, "threads.thread_runner_moved").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0],
        json!({"thread": t.summary.key, "from": "lab-docker", "to": "k8s-prod"})
    );
    assert_eq!(
        system_lines(&fx, &t.summary.key).await,
        vec!["Moved from lab-docker to k8s-prod by Fictional person. It had not started."]
    );
}

#[tokio::test]
async fn a_moved_thread_waits_on_the_picked_runner_when_it_has_no_room() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "lab-docker", None, false).await;
    runner(&fx, "k8s-prod", None, false).await;
    let t = on(&fx, json!({"goal": "waits", "runner": "lab-docker"})).await;
    let got = go(&fx, &fx.cx(member(1)), &t.summary.key, "k8s-prod")
        .await
        .unwrap();
    assert_eq!(got.outcome, ContinueOutcome::Moved);
    assert_eq!(got.thread.status, ThreadStatus::Queued);
    let detail = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    assert_eq!(detail.queue_runner.unwrap().name, "k8s-prod");
}

#[tokio::test]
async fn a_pinned_thread_is_continued_in_a_new_thread_from_its_branch_with_a_summary() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "lima", Some(1), true).await;
    runner(&fx, "cloud", None, true).await;
    fx.entity("T", 205, "Fix the login redirect", "org", &[], None)
        .await;
    fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    fx.pproject("Acme", &[("acme/app", "main"), ("acme/docs", "develop")])
        .await;
    let old = pinned_waiting(
        &fx,
        json!({"goal": "Make the redirect keep the query string", "task": "T-205",
               "project": "acme", "runner": "lima", "private": true,
               "include_builtins": false, "autonomy": "ask", "image_channel": "stable"}),
    )
    .await;
    let ann = fx.cx(member(1));
    fx.service
        .add_context(
            &ann,
            &old.summary.key,
            AddContext {
                reference: "N-9".into(),
                note: Some("read first".into()),
            },
        )
        .await
        .unwrap();
    // A pull request on one repository only; the other was never pushed.
    fx.service
        .link_pr(
            &ann,
            &old.summary.key,
            LinkPr {
                repo: "acme/app".into(),
                number: 7,
                url: "https://github.example/acme/app/pull/7".into(),
                head_branch: None,
            },
        )
        .await
        .unwrap();
    // The agent's last reply.
    let id: uuid::Uuid = fx
        .scalar(
            "UPDATE threads.thread SET last_seq = last_seq + 1 WHERE number = $1::bigint RETURNING id",
            &number_of(&old.summary.key).to_string(),
        )
        .await;
    sqlx::query(
        "INSERT INTO threads.event (thread_id, seq, at, generation, origin, kind, payload, event_id)
         SELECT id, last_seq, now(), 0, 'chat', 'message.agent',
                '{\"msg_id\":\"m1\",\"text\":\"I changed the redirect and the tests pass.\"}'::jsonb,
                gen_random_uuid() FROM threads.thread WHERE id = $1",
    )
    .bind(id)
    .execute(fx.test.admin())
    .await
    .unwrap();

    let old_branches: Vec<(String, String)> = sqlx::query_as(
        "SELECT repo, branch FROM threads.thread_repo r JOIN threads.thread t ON t.id = r.thread_id
         WHERE t.number = $1 ORDER BY repo",
    )
    .bind(number_of(&old.summary.key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(old_branches.len(), 2);
    let branch = old_branches[0].1.clone();

    let got = go(&fx, &ann, &old.summary.key, "cloud").await.unwrap();
    assert_eq!(got.outcome, ContinueOutcome::Continued);
    let new_key = got.thread.key.clone();
    assert_ne!(new_key, old.summary.key);
    assert_eq!(got.thread.owner_id, user(1));
    assert_eq!(got.thread.title, old.summary.title);
    assert_ne!(got.thread.status, ThreadStatus::Queued);
    assert_eq!(
        sandbox_runner(&fx, &new_key).await.as_deref(),
        Some("cloud")
    );

    // Copied fields.
    let new = fx.service.get(&ann, &new_key).await.unwrap();
    assert_eq!(
        new.summary.task.as_ref().unwrap().reference.clone(),
        "T-205"
    );
    let n = number_of(&new_key).to_string();
    let (goal, agent_name, autonomy, private, builtins, size): (String, String, String, bool, bool, String) =
        sqlx::query_as(
            "SELECT goal, agent, autonomy, private, skills_builtins, size FROM threads.thread WHERE number = $1::bigint",
        )
        .bind(number_of(&new_key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let (ogoal, oagent, oauto, oprivate, obuiltins, osize): (String, String, String, bool, bool, String) =
        sqlx::query_as(
            "SELECT goal, agent, autonomy, private, skills_builtins, size FROM threads.thread WHERE number = $1::bigint",
        )
        .bind(number_of(&old.summary.key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        (goal, agent_name, autonomy, private, builtins, size),
        (ogoal, oagent, oauto, oprivate, obuiltins, osize)
    );
    assert!(private && !builtins);
    assert_eq!(
        project_of(&fx, &new_key).await,
        project_of(&fx, &old.summary.key).await
    );

    // Every repository on the old work branch, none created, pull request or not.
    let repos: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT repo, branch, created_branch FROM threads.thread_repo r
         JOIN threads.thread t ON t.id = r.thread_id WHERE t.number = $1 ORDER BY repo",
    )
    .bind(number_of(&new_key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        repos,
        vec![
            ("acme/app".to_owned(), branch.clone(), false),
            ("acme/docs".to_owned(), branch.clone(), false)
        ]
    );
    let _ = n;

    // The context: the task's neighbours, the old context ref with its note, and the old key
    // with the summary.
    let notes: Vec<(String, String)> = sqlx::query_as(
        "SELECT ref, note FROM threads.context_ref c JOIN threads.thread t ON t.id = c.thread_id
         WHERE t.number = $1 AND c.removed_at IS NULL ORDER BY ref",
    )
    .bind(number_of(&new_key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let summary = notes
        .iter()
        .find(|(r, _)| *r == old.summary.key)
        .unwrap_or_else(|| panic!("no ref to the old thread in {notes:?}"))
        .1
        .clone();
    assert!(summary.chars().count() <= 1000, "{}", summary.len());
    for part in [
        old.summary.title.as_str(),
        "Make the redirect keep the query string",
        branch.as_str(),
        "acme/app#7",
        "I changed the redirect and the tests pass.",
    ] {
        assert!(summary.contains(part), "{part:?} missing from {summary:?}");
    }
    assert!(
        notes
            .iter()
            .any(|(r, note)| r == "N-9" && note == "read first"),
        "{notes:?}"
    );
    let binding = sandbox::binding(&fx.deps, &format!("th-{}", number_of(&new_key)))
        .await
        .unwrap();
    assert!(
        binding.context_md.contains(&summary),
        "{}",
        binding.context_md
    );

    // Each thread names the other; the old one is still queued; one audit row.
    let on_new = system_lines(&fx, &new_key).await.join("\n");
    assert!(
        on_new.contains(&old.summary.key) && on_new.contains("cloud"),
        "{on_new}"
    );
    assert!(
        on_new.contains(&format!(
            "from branch `{branch}` where it was pushed, else from the base branch"
        )),
        "{on_new}"
    );
    let on_old = system_lines(&fx, &old.summary.key).await.join("\n");
    assert!(
        on_old.contains(&new_key) && on_old.contains("cloud"),
        "{on_old}"
    );
    let after = fx.service.get(&ann, &old.summary.key).await.unwrap();
    assert_eq!(after.summary.status, ThreadStatus::Queued);
    assert_eq!(
        after.summary.version,
        old.summary.version.max(after.summary.version)
    );
    assert_eq!(
        audit(&fx, "threads.thread_continued").await,
        vec![json!({"from": old.summary.key, "to": new_key, "runner": "cloud"})]
    );
    fx.close().await;
}

async fn library_skill(fx: &Fx, name: &str) -> wrapt_threads_api::Skill {
    let text = format!("---\nname: {name}\ndescription: Skill {name}.\n---\n\n# {name}\n");
    wrapt_threads::skills_service(fx.deps.clone())
        .create(
            &fx.cx(admin(9)),
            wrapt_threads_api::CreateSkill {
                name: name.to_owned(),
                files: vec![wrapt_threads_api::SkillFile {
                    path: "SKILL.md".into(),
                    content: text,
                    executable: false,
                }],
                change_note: None,
            },
        )
        .await
        .unwrap()
}

async fn pinned_skills(fx: &Fx, key: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT s.name FROM threads.thread_skill s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.number = $1 ORDER BY s.position",
    )
    .bind(number_of(key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_continued_thread_carries_the_pinned_skills_that_are_still_live_and_the_builtins_choice()
{
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "lima", Some(1), true).await;
    runner(&fx, "cloud", None, true).await;
    library_skill(&fx, "beta-notes").await;
    library_skill(&fx, "alpha-notes").await;
    let gone = library_skill(&fx, "gone-notes").await;
    let old = pinned_waiting(
        &fx,
        json!({"goal": "use the skills", "runner": "lima", "include_builtins": false,
               "skills": ["beta-notes", "alpha-notes", "gone-notes"]}),
    )
    .await;
    assert_eq!(
        pinned_skills(&fx, &old.summary.key).await,
        ["beta-notes", "alpha-notes", "gone-notes"]
    );
    // One of them leaves the library before the thread is continued.
    wrapt_threads::skills_service(fx.deps.clone())
        .delete(&fx.cx(admin(9)), gone.id, None)
        .await
        .unwrap();

    let got = go(&fx, &fx.cx(member(1)), &old.summary.key, "cloud")
        .await
        .unwrap();
    assert_eq!(got.outcome, ContinueOutcome::Continued);
    let new_key = got.thread.key;
    assert_eq!(
        pinned_skills(&fx, &new_key).await,
        ["beta-notes", "alpha-notes"]
    );
    let builtins: bool =
        sqlx::query_scalar("SELECT skills_builtins FROM threads.thread WHERE number = $1")
            .bind(number_of(&new_key))
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(!builtins, "the built-in skills choice carries over");
}

#[tokio::test]
async fn only_the_owner_a_person_and_a_waiting_thread_may_continue() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "lab-docker", None, false).await;
    runner(&fx, "k8s-prod", None, true).await;
    let t = on(&fx, json!({"goal": "waits", "runner": "lab-docker"})).await;
    let key = t.summary.key.clone();
    fx.service
        .add_member(
            &fx.cx(member(1)),
            &key,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        go(&fx, &fx.admin_cx(), &key, "k8s-prod").await.unwrap_err(),
        ThreadsError::Forbidden,
        "an administrator is not the owner"
    );
    assert_eq!(
        go(&fx, &fx.cx(member(2)), &key, "k8s-prod")
            .await
            .unwrap_err(),
        ThreadsError::Forbidden,
        "a collaborator is not the owner"
    );
    assert_eq!(
        go(&fx, &agent_cx(&fx), &key, "k8s-prod").await.unwrap_err(),
        ThreadsError::Forbidden,
        "agents never (ADR-0057)"
    );
    // Nothing changed.
    assert_eq!(sandbox_runner(&fx, &key).await, None);
    assert_eq!(fx.thread_count().await, 1);

    // A running thread is not waiting for a runner.
    let running = on(&fx, json!({"goal": "runs", "runner": "k8s-prod"})).await;
    assert_ne!(running.summary.status, ThreadStatus::Queued);
    let err = go(&fx, &fx.cx(member(1)), &running.summary.key, "lab-docker")
        .await
        .unwrap_err();
    assert_eq!(err, ThreadsError::NotWaitingForRunner);
    assert_eq!(err.reason(), Some("not_waiting_for_runner"));
}

#[tokio::test]
async fn a_thread_queued_for_capacity_or_a_seat_is_not_waiting_for_a_runner() {
    let fx = Fx::with_pool().await;
    runner(&fx, "k8s-prod", None, true).await;
    runner(&fx, "other", None, true).await;
    // No free seat (the only account cools; with none at all the thread is refused, OS5b-1):
    // the thread waits for a seat, not for its runner.
    seat(&fx).await;
    sqlx::query("UPDATE threads.capacity_bucket SET status = 'cooling', cooling_until = $1")
        .bind(plus(fx.now(), 3600))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let t = on(&fx, json!({"goal": "no seat", "runner": "k8s-prod"})).await;
    assert_eq!(t.summary.status, ThreadStatus::Queued);
    assert_ne!(t.queue_reason, Some(QueueReason::RunnerOffline));
    assert_eq!(
        go(&fx, &fx.cx(member(1)), &t.summary.key, "other")
            .await
            .unwrap_err(),
        ThreadsError::NotWaitingForRunner
    );
    // The instance cap.
    sqlx::query("UPDATE threads.capacity_bucket SET status = 'ok', cooling_until = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.set("threads.max_running", json!(1)).await;
    on(&fx, json!({"goal": "runs", "runner": "k8s-prod"})).await;
    let capped = on(&fx, json!({"goal": "capped", "runner": "k8s-prod"})).await;
    assert_eq!(capped.queue_reason, Some(QueueReason::Capacity));
    assert_eq!(
        go(&fx, &fx.cx(member(1)), &capped.summary.key, "other")
            .await
            .unwrap_err(),
        ThreadsError::NotWaitingForRunner
    );
}

#[tokio::test]
async fn the_picked_runner_must_be_open_permitted_and_different() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "lab-docker", None, false).await;
    runner(&fx, "draining", None, true).await;
    runner(&fx, "off", None, true).await;
    runner(&fx, "private", None, true).await;
    runner(&fx, "old", None, true).await;
    sqlx::query("UPDATE threads.runner_profile SET draining_since = now() WHERE name = 'draining'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE threads.runner_profile SET enabled = false WHERE name = 'off'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE threads.runner_profile SET enabled = false, retired_at = now() WHERE name = 'old'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE threads.runner_profile SET allowed_for = '{\"mode\":\"admins\"}'::jsonb WHERE name = 'private'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let t = on(&fx, json!({"goal": "waits", "runner": "lab-docker"})).await;
    let ann = fx.cx(member(1));
    for picked in ["lab-docker", "draining", "off", "private", "nobody"] {
        let err = go(&fx, &ann, &t.summary.key, picked).await.unwrap_err();
        pointer_is(err, "/runner");
    }
    let err = go(&fx, &ann, &t.summary.key, "old").await.unwrap_err();
    assert_eq!(err, ThreadsError::RunnerRetired);
    assert_eq!(err.reason(), Some("runner_retired"));
    assert_eq!(fx.thread_count().await, 1);
    assert_eq!(audit(&fx, "threads.thread_runner_moved").await.len(), 0);
}

#[tokio::test]
async fn a_stale_expected_version_is_refused() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "lab-docker", None, false).await;
    runner(&fx, "k8s-prod", None, true).await;
    let t = on(&fx, json!({"goal": "waits", "runner": "lab-docker"})).await;
    let stale = ContinueOnRunner {
        runner: "k8s-prod".into(),
        expected_version: Some(t.summary.version.next().unwrap().next().unwrap()),
    };
    let err = fx
        .service
        .continue_on_runner(&fx.cx(member(1)), &t.summary.key, stale, None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ThreadsError::VersionConflict { .. }),
        "{err:?}"
    );
    // The header's version works the same way.
    let err = fx
        .service
        .continue_on_runner(
            &fx.cx(member(1)),
            &t.summary.key,
            cont("k8s-prod"),
            Some(t.summary.version.next().unwrap()),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ThreadsError::VersionConflict { .. }),
        "{err:?}"
    );
    assert_eq!(sandbox_runner(&fx, &t.summary.key).await, None);
    let ok = fx
        .service
        .continue_on_runner(
            &fx.cx(member(1)),
            &t.summary.key,
            cont("k8s-prod"),
            Some(t.summary.version),
        )
        .await
        .unwrap();
    assert_eq!(ok.outcome, ContinueOutcome::Moved);
}
