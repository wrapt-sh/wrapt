//! Start, queue, admission and the lifecycle commands (plan D2, D3, D11, G4).

use serde_json::json;
use sqlx::Row;
use wrapt_threads_api::{
    AddContext, AddMember, Autonomy, FinishThread, ImageChannel, ListThreads, MemberRole,
    SandboxSize, ThreadAgent, ThreadGroup, ThreadPatch, ThreadPill, ThreadStatus, ThreadsError,
};

use crate::support::*;

fn invalid_pointers(e: &ThreadsError) -> Vec<String> {
    match e {
        ThreadsError::Invalid(errors) => errors.iter().map(|f| f.pointer.clone()).collect(),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[tokio::test]
async fn a_thread_starts_from_scratch_and_is_admitted() {
    let fx = Fx::new().await;
    let t = fx.start("Fix the login redirect.\nIt loops.").await;
    assert_eq!(t.summary.key, "TH-1");
    assert_eq!(t.summary.title, "Fix the login redirect.");
    assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    assert_eq!(t.summary.pill, ThreadPill::Starting);
    assert_eq!(t.summary.owner_id, user(1));
    assert_eq!(t.size, SandboxSize::S4x16);
    assert_eq!(t.image_channel, ImageChannel::Stable);
    assert_eq!(t.model, "claude-opus-5-5");
    assert_eq!(t.summary.agent, ThreadAgent::Claude);
    assert!(!t.private && t.classes.is_empty());
    assert_eq!(t.members.len(), 1);
    assert_eq!(t.members[0].role, MemberRole::Owner);
    let sandbox = t.sandbox.expect("a sandbox record");
    assert_eq!(sandbox.id, "th-1");
    assert_eq!(sandbox.desired_state.as_str(), "running");
    assert_eq!(sandbox.generation, 1);
    assert_eq!(sandbox.state.as_str(), "pending");
    // The checklist starts with the core's own step done.
    assert_eq!(t.steps[0].key, "reserve_capacity");
    assert_eq!(t.steps[0].state.as_str(), "done");
    assert!(
        t.steps
            .iter()
            .skip(1)
            .all(|s| s.state.as_str() == "pending")
    );
    assert_eq!(fx.leases.acquired.lock().unwrap().as_slice(), &[1]);
    // Reads back the same.
    let again = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    assert_eq!(again.summary.version, t.summary.version);
}

#[tokio::test]
async fn a_thread_may_start_without_a_goal_or_a_task() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let t = fx.service.create(&cx, input(json!({}))).await.unwrap();
    assert_eq!(t.summary.title, "New thread");
    assert_eq!(t.goal, "");
    let untitled: bool = sqlx::query_scalar("SELECT untitled FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(untitled);
    let sends: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.driver_command")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(sends, 0, "nothing is sent as a first message");
    // A blank goal is the same as none.
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "   "})))
        .await
        .unwrap();
    assert_eq!(t.summary.title, "New thread");
    // A thread with a goal is titled from it and is not untitled.
    fx.start("Fix it").await;
    let flags: Vec<bool> =
        sqlx::query_scalar("SELECT untitled FROM threads.thread ORDER BY number")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(flags, [true, true, false]);
}

#[tokio::test]
async fn an_absent_agent_uses_the_default_agent() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x"})))
        .await
        .unwrap();
    assert_eq!(t.summary.agent, ThreadAgent::Claude);
    fx.set("threads.default_agent", json!("codex")).await;
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x"})))
        .await
        .unwrap();
    assert_eq!(t.summary.agent, ThreadAgent::Codex);
    assert_eq!(t.model, "gpt-6.1-sol");
    // An explicit agent still wins.
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x", "agent": "claude"})))
        .await
        .unwrap();
    assert_eq!(t.summary.agent, ThreadAgent::Claude);
}

#[tokio::test]
async fn a_codex_default_with_codex_off_means_claude_but_an_explicit_codex_is_refused() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.set("threads.default_agent", json!("codex")).await;
    fx.set("threads.codex_enabled", json!(false)).await;
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x"})))
        .await
        .unwrap();
    assert_eq!(t.summary.agent, ThreadAgent::Claude);
    let e = fx
        .service
        .create(&cx, input(json!({"goal": "x", "agent": "codex"})))
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::AgentUnavailable);
}

#[tokio::test]
async fn an_absent_size_uses_the_default_size() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.set("threads.default_size", json!("8x32")).await;
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x"})))
        .await
        .unwrap();
    assert_eq!(t.size, SandboxSize::S8x32);
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x", "size": "2x8"})))
        .await
        .unwrap();
    assert_eq!(t.size, SandboxSize::S2x8);
}

#[test]
fn the_default_settings_refuse_unusable_values() {
    let specs = wrapt_threads::settings();
    let check = |key: &str, value: serde_json::Value| {
        specs
            .iter()
            .find(|s| s.key() == key)
            .unwrap_or_else(|| panic!("{key} is not registered"))
            .decode(&value)
            .map(|_| ())
    };
    assert!(check("threads.default_size", json!("8x32")).is_ok());
    assert!(check("threads.default_size", json!("16x64")).is_err());
    assert!(check("threads.default_size", json!("3x7")).is_err());
    assert!(check("threads.default_agent", json!("codex")).is_ok());
    assert!(check("threads.default_agent", json!("gemini")).is_err());
}

#[tokio::test]
async fn a_thread_starts_from_a_task_with_its_direct_links() {
    let fx = Fx::new().await;
    let task = fx
        .entity("T", 205, "Fix login redirect", "org", &[], None)
        .await;
    let meeting = fx.entity("M", 40, "Roadmap call", "org", &[], None).await;
    let note = fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    fx.link(task, meeting, "relates_to").await;
    fx.link(note, task, "relates_to").await;
    let cx = fx.cx(member(1));
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    let t = fx
        .service
        .create(&cx, input(json!({"task": "T-205", "project": project})))
        .await
        .unwrap();
    // The title and goal default to the task title.
    assert_eq!(t.summary.title, "Fix login redirect");
    assert_eq!(t.goal, "Fix login redirect");
    let task_chip = t.summary.task.as_ref().expect("task chip");
    assert_eq!(task_chip.reference, "T-205");
    let mut refs: Vec<_> = t
        .context
        .iter()
        .map(|c| c.entity.reference.clone())
        .collect();
    refs.sort();
    assert_eq!(refs, ["M-40", "N-9", "T-205"]);
    // `works_on` to the task, `attached` to the other refs.
    let links: Vec<(String, String)> = sqlx::query_as(
        "SELECT l.kind, e.prefix || '-' || e.number FROM graph.link l
         JOIN graph.entity e ON e.id = l.to_id
         JOIN threads.thread t ON t.id = l.from_id WHERE t.number = 1 ORDER BY 1, 2",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        links,
        [
            ("attached".to_owned(), "M-40".to_owned()),
            ("attached".to_owned(), "N-9".to_owned()),
            ("works_on".to_owned(), "T-205".to_owned())
        ]
    );
    // The branch is `<task key lowercase>/<slug>`, created by the thread.
    assert_eq!(t.repos.len(), 1);
    assert_eq!(t.repos[0].branch, "t-205/fix-login-redirect");
    assert_eq!(t.repos[0].base_branch, "main");
    assert!(t.repos[0].created_branch);
}

#[tokio::test]
async fn a_task_the_caller_cannot_read_is_a_validation_error() {
    let fx = Fx::new().await;
    fx.entity("T", 7, "Private task", "restricted", &[user(2)], None)
        .await;
    let e = fx
        .service
        .create(&fx.cx(member(1)), input(json!({"task": "T-7"})))
        .await
        .unwrap_err();
    assert_eq!(invalid_pointers(&e), ["/task"]);
    let e = fx
        .service
        .create(&fx.cx(member(1)), input(json!({"task": "T-999"})))
        .await
        .unwrap_err();
    assert_eq!(invalid_pointers(&e), ["/task"]);
}

#[tokio::test]
async fn without_a_task_the_branch_is_th_number_and_slug() {
    let fx = Fx::new().await;
    let project = fx
        .pproject("Both", &[("acme/app", "main"), ("acme/docs", "trunk")])
        .await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "Add Retry & Backoff to the HTTP client!!", "project": project})),
        )
        .await
        .unwrap();
    assert_eq!(t.repos.len(), 2);
    for r in &t.repos {
        assert_eq!(r.branch, "th-1/add-retry-backoff-to-the-http-client");
        assert!(r.created_branch);
    }
    // The project's per-repo base branch is copied.
    assert_eq!(
        (t.repos[0].repo.as_str(), t.repos[0].base_branch.as_str()),
        ("acme/app", "main")
    );
    assert_eq!(
        (t.repos[1].repo.as_str(), t.repos[1].base_branch.as_str()),
        ("acme/docs", "trunk")
    );
}

#[tokio::test]
async fn validation_names_the_field() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    for (body, pointer) in [
        (json!({"goal": "x", "size": "16x64"}), "/size"),
        (json!({"goal": "x", "model": "gpt-9"}), "/model"),
        (
            json!({"goal": "x", "project": project, "branch": "-bad"}),
            "/branch",
        ),
        (
            json!({"goal": "x", "keep_awake_hours": 9}),
            "/keep_awake_hours",
        ),
        (json!({"goal": "x", "context": ["M-1"]}), "/context/0"),
        (json!({"goal": "x", "title": ""}), "/title"),
    ] {
        let e = fx
            .service
            .create(&cx, input(body.clone()))
            .await
            .unwrap_err();
        assert_eq!(invalid_pointers(&e), [pointer], "{body}");
    }
    assert_eq!(fx.thread_count().await, 0, "nothing was written");
    // Administrators may choose the largest size.
    let t = fx
        .service
        .create(
            &fx.cx(admin(4)),
            input(json!({"goal": "x", "size": "16x64"})),
        )
        .await
        .unwrap();
    assert_eq!(t.size, SandboxSize::S16x64);
}

#[tokio::test]
async fn codex_is_refused_until_it_is_enabled() {
    let fx = Fx::new().await;
    fx.set("threads.codex_enabled", json!(false)).await;
    let cx = fx.cx(member(1));
    let e = fx
        .service
        .create(&cx, input(json!({"goal": "x", "agent": "codex"})))
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::AgentUnavailable);
    fx.set("threads.codex_enabled", json!(true)).await;
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x", "agent": "codex"})))
        .await
        .unwrap();
    assert_eq!(t.model, "gpt-6.1-sol");
    assert_eq!(t.summary.agent, ThreadAgent::Codex);
}

#[tokio::test]
async fn guests_start_threads_without_company_data() {
    let fx = Fx::new().await;
    let cx = fx.cx(guest(3));
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x"})))
        .await
        .unwrap();
    assert!(t.classes.is_empty(), "a guest holds no class");
    // The guest sees their own thread (they are in the ACL), an outsider guest does not.
    assert!(fx.service.get(&cx, "TH-1").await.is_ok());
    assert_eq!(
        fx.service.get(&fx.cx(guest(3)), "TH-2").await.unwrap_err(),
        ThreadsError::NotFound
    );
}

#[tokio::test]
async fn without_a_free_seat_the_thread_queues_with_a_position() {
    let fx = Fx::new().await;
    fx.leases.set_seat(false);
    let t1 = fx.start("first").await;
    let t2 = fx.start("second").await;
    assert_eq!(t1.summary.status, ThreadStatus::Queued);
    assert_eq!(t1.summary.pill, ThreadPill::Queued);
    assert_eq!(t1.summary.queue_position, Some(1));
    assert_eq!(t2.summary.queue_position, Some(2));
    assert!(t1.sandbox.is_none());
    assert_eq!(t1.summary.queue_estimate, None);
    let estimate = plus(fx.now(), 3600);
    *fx.leases.estimate.lock().unwrap() = Some(estimate);
    let t1 = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    assert_eq!(t1.summary.queue_estimate, Some(estimate));
    assert_eq!(fx.events("threads.thread.queued").await.len(), 2);
}

#[tokio::test]
async fn the_vm_cap_counts_idle_threads_and_frees_when_suspended() {
    let fx = Fx::new().await;
    fx.set("threads.max_running", json!(2)).await;
    fx.set("threads.loop_reserved", json!(0)).await;
    let a = fx.start("a").await;
    let b = fx.start("b").await;
    // An idle thread still holds its VM.
    fx.exec(
        "UPDATE threads.thread SET status = 'idle' WHERE id = $1",
        &a.summary.key,
    )
    .await;
    fx.exec(
        "UPDATE threads.thread SET status = 'running' WHERE id = $1",
        &b.summary.key,
    )
    .await;
    let c = fx.start("c").await;
    assert_eq!(c.summary.status, ThreadStatus::Queued);
    // Suspending only frees the slot once the sandbox reports it detached.
    fx.service
        .suspend(&fx.cx(member(1)), &a.summary.key, None)
        .await
        .unwrap();
    let d = fx.start("d").await;
    assert_eq!(d.summary.status, ThreadStatus::Queued, "not reported yet");
    fx.report_sandbox(&a.summary.key, "suspended_hot").await;
    let e = fx.start("e").await;
    assert_eq!(e.summary.status, ThreadStatus::Provisioning);
}

#[tokio::test]
async fn interactive_threads_leave_the_loop_reserve_and_it_is_never_negative() {
    let fx = Fx::new().await;
    fx.set("threads.max_running", json!(3)).await;
    fx.set("threads.loop_reserved", json!(2)).await;
    let a = fx.start("a").await;
    let b = fx.start("b").await;
    assert_eq!(a.summary.status, ThreadStatus::Provisioning);
    assert_eq!(
        b.summary.status,
        ThreadStatus::Queued,
        "two of three are reserved"
    );
    // A reserve larger than the cap leaves nothing to interactive threads, never a negative cap.
    fx.set("threads.loop_reserved", json!(10)).await;
    let c = fx.start("c").await;
    assert_eq!(c.summary.status, ThreadStatus::Queued);
    let options = fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(
        options.capacity_note.as_deref(),
        Some("Capacity is reserved for loop runs")
    );
}

#[tokio::test]
async fn suspend_releases_the_seat_and_revokes_through_the_hook() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let cx = fx.cx(member(1));
    let s = fx.service.suspend(&cx, &t.summary.key, None).await.unwrap();
    assert_eq!(s.summary.status, ThreadStatus::Suspended);
    assert_eq!(s.summary.pill, ThreadPill::Suspended);
    let sandbox = s.sandbox.unwrap();
    assert_eq!(sandbox.desired_state.as_str(), "suspended");
    assert_eq!(sandbox.generation, 2);
    assert_eq!(fx.leases.released.lock().unwrap().len(), 1);
    assert!(s.summary.version > t.summary.version);
    // Idempotent: nothing changes the second time.
    let again = fx.service.suspend(&cx, &t.summary.key, None).await.unwrap();
    assert_eq!(again.summary.version, s.summary.version);
    assert_eq!(fx.leases.released.lock().unwrap().len(), 1);
    assert_eq!(fx.events("threads.thread.suspended").await.len(), 1);
}

#[tokio::test]
async fn resume_goes_to_resuming_or_queues_without_capacity() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, &t.summary.key, None).await.unwrap();
    fx.report_sandbox(&t.summary.key, "suspended_hot").await;
    let r = fx.service.resume(&cx, &t.summary.key, None).await.unwrap();
    assert_eq!(r.summary.status, ThreadStatus::Resuming);
    assert_eq!(r.summary.pill, ThreadPill::Starting);
    assert_eq!(
        r.sandbox.as_ref().unwrap().desired_state.as_str(),
        "running"
    );
    assert_eq!(r.sandbox.unwrap().generation, 3);
    assert_eq!(fx.events("threads.thread.resumed").await.len(), 1);
    // Suspended again, with no seat: the resume queues and the dispatcher resumes it later.
    fx.service.suspend(&cx, &t.summary.key, None).await.unwrap();
    fx.report_sandbox(&t.summary.key, "suspended_hot").await;
    fx.leases.set_seat(false);
    let q = fx.service.resume(&cx, &t.summary.key, None).await.unwrap();
    assert_eq!(q.summary.status, ThreadStatus::Queued);
    assert_eq!(q.summary.queue_position, Some(1));
}

#[tokio::test]
async fn a_resuming_machine_holds_its_slot_before_the_control_plane_reports() {
    let fx = Fx::new().await;
    fx.set("threads.max_running", json!(1)).await;
    fx.set("threads.loop_reserved", json!(0)).await;
    let cx = fx.cx(member(1));
    let a = fx.start("a").await;
    fx.service.suspend(&cx, &a.summary.key, None).await.unwrap();
    fx.report_sandbox(&a.summary.key, "suspended_hot").await;
    let b = fx.start("b").await;
    fx.service.suspend(&cx, &b.summary.key, None).await.unwrap();
    fx.report_sandbox(&b.summary.key, "suspended_hot").await;
    // Two resumes in a row, no control-plane report in between: only one slot exists.
    let ra = fx.service.resume(&cx, &a.summary.key, None).await.unwrap();
    assert_eq!(ra.summary.status, ThreadStatus::Resuming);
    let rb = fx.service.resume(&cx, &b.summary.key, None).await.unwrap();
    assert_eq!(rb.summary.status, ThreadStatus::Queued);
}

#[tokio::test]
async fn finishing_warns_about_uncommitted_changes() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let cx = fx.cx(member(1));
    fx.exec(
        "UPDATE threads.sandbox SET dirty = true WHERE thread_id = $1",
        &t.summary.key,
    )
    .await;
    let e = fx
        .service
        .finish(&cx, &t.summary.key, FinishThread::default(), None)
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::UncommittedChanges);
    let done = fx
        .service
        .finish(
            &cx,
            &t.summary.key,
            FinishThread {
                result: Some("PR #418 merged".into()),
                force: true,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(done.summary.status, ThreadStatus::Done);
    assert_eq!(done.summary.result.as_deref(), Some("PR #418 merged"));
    assert!(done.summary.finished_at.is_some());
    assert_eq!(done.sandbox.unwrap().desired_state.as_str(), "finished");
    assert_eq!(fx.leases.released.lock().unwrap().len(), 1);
    let finished = fx.events("threads.thread.finished").await;
    assert_eq!(finished.len(), 1);
    // The result text is not copied into the event.
    assert!(
        !finished[0]
            .get::<serde_json::Value, _>("payload")
            .to_string()
            .contains("PR #418")
    );
    // Finishing again does nothing.
    let again = fx
        .service
        .finish(&cx, &t.summary.key, FinishThread::default(), None)
        .await
        .unwrap();
    assert_eq!(again.summary.version, done.summary.version);
}

#[tokio::test]
async fn a_queued_thread_can_be_finished_without_a_sandbox() {
    let fx = Fx::new().await;
    fx.leases.set_seat(false);
    let t = fx.start("work").await;
    let done = fx
        .service
        .finish(
            &fx.cx(member(1)),
            &t.summary.key,
            FinishThread::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(done.summary.status, ThreadStatus::Done);
    assert!(done.sandbox.is_none());
}

#[tokio::test]
async fn retry_keeps_the_key_and_starts_a_new_attempt() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let cx = fx.cx(member(1));
    assert!(matches!(
        fx.service
            .retry(&cx, &t.summary.key, None)
            .await
            .unwrap_err(),
        ThreadsError::Conflict(_)
    ));
    fx.exec(
        "UPDATE threads.thread SET status = 'failed', failure_class = 'boot', failure_detail = 'VM did not boot' WHERE id = $1",
        &t.summary.key,
    )
    .await;
    fx.exec(
        "UPDATE threads.sandbox SET state = 'failed' WHERE thread_id = $1",
        &t.summary.key,
    )
    .await;
    let failed = fx.service.get(&cx, &t.summary.key).await.unwrap();
    assert_eq!(
        failed.summary.failure.as_ref().unwrap().class.as_str(),
        "boot"
    );
    let r = fx.service.retry(&cx, &t.summary.key, None).await.unwrap();
    assert_eq!(r.summary.key, t.summary.key);
    assert_eq!(r.summary.status, ThreadStatus::Provisioning);
    assert!(r.summary.failure.is_none());
    let sandbox = r.sandbox.unwrap();
    assert_eq!((sandbox.generation, sandbox.attempt), (2, 1));
    assert_eq!(sandbox.state.as_str(), "pending");
}

#[tokio::test]
async fn stop_is_for_the_owner_or_an_administrator() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    fx.service
        .add_member(
            &fx.cx(member(1)),
            &t.summary.key,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .stop(&fx.cx(member(2)), &t.summary.key, None)
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    let stopped = fx
        .service
        .stop(&fx.cx(admin(4)), &t.summary.key, None)
        .await
        .unwrap();
    assert_eq!(stopped.summary.status, ThreadStatus::Suspended);
    let n: i64 = fx
        .scalar(
            "SELECT count(*) FROM audit.entry WHERE action = 'threads.stopped' AND subject_ref = $1",
            "TH-1",
        )
        .await;
    assert_eq!(n, 1, "the stop is audited");
}

#[tokio::test]
async fn roles_decide_who_may_do_what() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let key = t.summary.key.clone();
    let owner = fx.cx(member(1));
    for (u, role) in [(2, MemberRole::Collaborator), (5, MemberRole::Viewer)] {
        fx.service
            .add_member(
                &owner,
                &key,
                AddMember {
                    user_id: user(u),
                    role,
                },
            )
            .await
            .unwrap();
    }
    let collab = fx.cx(member(2));
    let viewer = fx.cx(member(5));
    let other = fx.cx(member(6));
    // Viewers read only.
    assert_eq!(
        fx.service.suspend(&viewer, &key, None).await.unwrap_err(),
        ThreadsError::Forbidden
    );
    // Collaborators suspend and resume, but do not finish, retry, stop or change members.
    fx.service.suspend(&collab, &key, None).await.unwrap();
    assert_eq!(
        fx.service
            .finish(&collab, &key, FinishThread::default(), None)
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        fx.service
            .update(
                &collab,
                &key,
                ThreadPatch {
                    title: Some("x".into()),
                    ..Default::default()
                },
                None
            )
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        fx.service
            .add_member(
                &collab,
                &key,
                AddMember {
                    user_id: user(7),
                    role: MemberRole::Viewer
                }
            )
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    // A member of the organisation outside the thread can read an open thread and nothing more.
    assert!(fx.service.get(&other, &key).await.is_ok());
    assert_eq!(
        fx.service.suspend(&other, &key, None).await.unwrap_err(),
        ThreadsError::Forbidden
    );
}

#[tokio::test]
async fn members_and_context_are_managed_by_the_owner_and_collaborators() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let key = t.summary.key.clone();
    let owner = fx.cx(member(1));
    let members = fx
        .service
        .add_member(
            &owner,
            &key,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    assert_eq!(members.len(), 2);
    // The owner cannot be added or removed this way; unknown users are a validation error.
    assert!(
        fx.service
            .add_member(
                &owner,
                &key,
                AddMember {
                    user_id: user(1),
                    role: MemberRole::Viewer
                }
            )
            .await
            .is_err()
    );
    assert!(
        fx.service
            .add_member(
                &owner,
                &key,
                AddMember {
                    user_id: user(1),
                    role: MemberRole::Owner
                }
            )
            .await
            .is_err()
    );
    assert!(
        fx.service
            .add_member(
                &owner,
                &key,
                AddMember {
                    user_id: user(99),
                    role: MemberRole::Viewer
                }
            )
            .await
            .is_err()
    );
    let note = fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    let _ = note;
    let added = fx
        .service
        .add_context(
            &fx.cx(member(2)),
            &key,
            AddContext {
                reference: "N-9".into(),
                note: Some("read first".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(added.entity.reference, "N-9");
    assert_eq!(added.note, "read first");
    assert_eq!(fx.service.context(&owner, &key).await.unwrap().len(), 1);
    // Adding twice keeps one row.
    let again = fx
        .service
        .add_context(
            &owner,
            &key,
            AddContext {
                reference: "N-9".into(),
                note: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(again.id, added.id);
    assert_eq!(fx.service.context(&owner, &key).await.unwrap().len(), 1);
    fx.service
        .remove_context(&owner, &key, added.id)
        .await
        .unwrap();
    assert!(fx.service.context(&owner, &key).await.unwrap().is_empty());
    fx.service
        .remove_member(&owner, &key, user(2))
        .await
        .unwrap();
    assert_eq!(fx.service.members(&owner, &key).await.unwrap().len(), 1);
    assert_eq!(
        fx.service
            .remove_member(&owner, &key, user(1))
            .await
            .unwrap_err(),
        ThreadsError::Conflict("The owner cannot be removed; hand the thread over first.".into())
    );
}

#[tokio::test]
async fn patch_changes_the_editable_fields_with_a_version_check() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let cx = fx.cx(member(1));
    let p = fx
        .service
        .update(
            &cx,
            &t.summary.key,
            ThreadPatch {
                title: Some("Better title".into()),
                autonomy: Some(wrapt_threads_api::Autonomy::Ask),
                keep_awake_hours: Some(2),
                ..Default::default()
            },
            Some(t.summary.version),
        )
        .await
        .unwrap();
    assert_eq!(p.summary.title, "Better title");
    assert_eq!(p.autonomy.as_str(), "ask");
    let until = p.keep_awake_until.unwrap();
    assert_eq!(until, plus(fx.now(), 7200));
    // The graph entity follows the title.
    let title: String =
        sqlx::query_scalar("SELECT title FROM graph.entity WHERE prefix = 'TH' AND number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(title, "Better title");
    // A stale version is a conflict that names the current one.
    let e = fx
        .service
        .update(
            &cx,
            &t.summary.key,
            ThreadPatch {
                title: Some("x".into()),
                ..Default::default()
            },
            Some(t.summary.version),
        )
        .await
        .unwrap_err();
    assert_eq!(
        e,
        ThreadsError::VersionConflict {
            current: p.summary.version
        }
    );
    // Clearing keep-awake.
    let cleared = fx
        .service
        .update(
            &cx,
            &t.summary.key,
            ThreadPatch {
                keep_awake_hours: Some(0),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(cleared.keep_awake_until.is_none());
}

#[tokio::test]
async fn the_list_filters_and_pages() {
    let fx = Fx::new().await;
    let a = fx.start("alpha").await;
    let _b = fx.start("beta").await;
    let c = fx.start("gamma").await;
    let cx = fx.cx(member(1));
    fx.service
        .finish(
            &cx,
            &a.summary.key,
            FinishThread {
                force: true,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let all = fx.service.list(&cx, ListThreads::default()).await.unwrap();
    let keys: Vec<_> = all.items.iter().map(|t| t.key.as_str()).collect();
    assert_eq!(keys, ["TH-3", "TH-2", "TH-1"], "newest first");
    let open = fx
        .service
        .list(
            &cx,
            ListThreads {
                group: Some(ThreadGroup::Open),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(open.items.len(), 2);
    let finished = fx
        .service
        .list(
            &cx,
            ListThreads {
                group: Some(ThreadGroup::Finished),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(finished.items[0].key, "TH-1");
    let mine = fx
        .service
        .list(
            &cx,
            ListThreads {
                owner: Some(user(2)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(mine.items.is_empty());
    let q = fx
        .service
        .list(
            &cx,
            ListThreads {
                q: Some("amm".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(q.items[0].key, c.summary.key);
    // Pages.
    let p1 = fx
        .service
        .list(
            &cx,
            ListThreads {
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(p1.items.len(), 2);
    let cursor = p1.next_cursor.expect("a next page");
    let p2 = fx
        .service
        .list(
            &cx,
            ListThreads {
                limit: Some(2),
                cursor: Some(cursor),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(p2.items.len(), 1);
    assert!(p2.next_cursor.is_none());
    assert_eq!(p2.items[0].key, "TH-1");
}

#[tokio::test]
async fn the_task_filter_finds_threads_working_on_a_task() {
    let fx = Fx::new().await;
    fx.entity("T", 205, "Fix login redirect", "org", &[], None)
        .await;
    let cx = fx.cx(member(1));
    fx.service
        .create(&cx, input(json!({"task": "T-205"})))
        .await
        .unwrap();
    fx.start("other").await;
    let page = fx
        .service
        .list(
            &cx,
            ListThreads {
                task: Some("T-205".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].key, "TH-1");
}

#[tokio::test]
async fn events_carry_the_acl_snapshot_and_activity_lines_exist() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let created = fx.events("threads.thread.created").await;
    assert_eq!(created.len(), 1);
    let acl: serde_json::Value = created[0].get("acl");
    assert_eq!(acl["visibility"], "org");
    assert!(acl["data_class"].is_null());
    let subject: String = created[0].get("subject_ref");
    assert_eq!(subject, t.summary.key);
    let status = fx.events("threads.thread.status_changed").await;
    assert_eq!(status.len(), 1, "queued to provisioning");
}

#[tokio::test]
async fn the_graph_chip_follows_the_status() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let chip = |fx: &Fx| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT chip_state FROM graph.entity WHERE prefix = 'TH' AND number = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(chip(&fx).await, "provisioning");
    fx.service
        .suspend(&fx.cx(member(1)), &t.summary.key, None)
        .await
        .unwrap();
    assert_eq!(chip(&fx).await, "suspended");
}

#[tokio::test]
async fn the_kill_switch_turns_every_operation_off() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    fx.gate(false).await;
    let cx = fx.cx(member(1));
    assert_eq!(
        fx.service.get(&cx, &t.summary.key).await.unwrap_err(),
        ThreadsError::Disabled
    );
    assert_eq!(
        fx.service.create(&cx, start_input("x")).await.unwrap_err(),
        ThreadsError::Disabled
    );
    assert_eq!(
        fx.service
            .list(&cx, ListThreads::default())
            .await
            .unwrap_err(),
        ThreadsError::Disabled
    );
    assert_eq!(
        fx.service.options(&cx).await.unwrap_err(),
        ThreadsError::Disabled
    );
}

#[tokio::test]
async fn agents_cannot_start_threads() {
    let fx = Fx::new().await;
    let (actor, principal) = agent(1);
    let cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service.create(&cx, start_input("x")).await.unwrap_err(),
        ThreadsError::Forbidden
    );
}

#[tokio::test]
async fn frozen_people_cannot_start_threads() {
    let fx = Fx::new().await;
    sqlx::query("INSERT INTO threads.user_freeze (user_id, frozen_by) VALUES ($1, $2)")
        .bind(user(1).as_uuid())
        .bind(user(4).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .create(&fx.cx(member(1)), start_input("x"))
            .await
            .unwrap_err(),
        ThreadsError::AgentsFrozen
    );
}

#[tokio::test]
async fn options_describe_the_dialog() {
    let fx = Fx::new().await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let codex = o
        .agents
        .iter()
        .find(|a| a.agent == ThreadAgent::Codex)
        .unwrap();
    assert!(codex.disabled_reason.is_none());
    let claude = o
        .agents
        .iter()
        .find(|a| a.agent == ThreadAgent::Claude)
        .unwrap();
    assert_eq!(claude.default_model, "claude-opus-5-5");
    assert_eq!(
        claude.autonomy,
        vec![Autonomy::Autonomous, Autonomy::Ask, Autonomy::Auto]
    );
    assert_eq!(
        codex.autonomy,
        vec![Autonomy::Autonomous],
        "Codex hides ask and Approve for me"
    );
    let largest = o
        .sizes
        .iter()
        .find(|s| s.size == SandboxSize::S16x64)
        .unwrap();
    assert!(largest.disabled_reason.is_some());
    assert!(o.sizes.iter().find(|s| s.default).unwrap().size == SandboxSize::S4x16);
    assert_eq!(o.default_agent, ThreadAgent::Claude);
    fx.set("threads.default_size", json!("2x8")).await;
    fx.set("threads.default_agent", json!("codex")).await;
    let o2 = fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(o2.default_agent, ThreadAgent::Codex);
    assert_eq!(
        o2.sizes
            .iter()
            .filter(|s| s.default)
            .map(|s| s.size)
            .collect::<Vec<_>>(),
        [SandboxSize::S2x8]
    );
    fx.set("threads.default_size", json!("4x16")).await;
    fx.set("threads.default_agent", json!("claude")).await;
    assert_eq!(o.projects.len(), 1, "only the first project to begin with");
    assert_eq!(o.projects[0].slug, "default");
    let project = fx
        .pproject("App", &[("acme/app", "main"), ("acme/docs", "dev")])
        .await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(o.projects.len(), 2);
    let app = o
        .projects
        .iter()
        .find(|p| p.id.as_uuid() == project)
        .unwrap();
    assert_eq!(app.name, "App");
    assert_eq!(app.slug, "app");
    assert_eq!(app.repos[1].repo, "acme/docs");
    assert_eq!(app.repos[1].base_branch, "dev");
    assert!(o.capacity_note.is_none());
    fx.set("threads.codex_enabled", json!(false)).await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let codex = o
        .agents
        .iter()
        .find(|a| a.agent == ThreadAgent::Codex)
        .unwrap();
    assert!(codex.disabled_reason.is_some());
}

#[tokio::test]
async fn concurrent_admissions_cannot_pass_the_cap_together() {
    let fx = Fx::new().await;
    fx.set("threads.max_running", json!(2)).await;
    fx.set("threads.loop_reserved", json!(0)).await;
    let mut tasks = Vec::new();
    for n in 0..8_u128 {
        let service = fx.service.clone();
        let cx = fx.cx(member(1 + n % 2));
        tasks.push(tokio::spawn(async move {
            service
                .create(&cx, start_input(&format!("job {n}")))
                .await
                .unwrap()
        }));
    }
    let mut admitted = 0;
    let mut positions = Vec::new();
    for task in tasks {
        let t = task.await.unwrap();
        match t.summary.status {
            ThreadStatus::Provisioning => admitted += 1,
            ThreadStatus::Queued => positions.push(t.summary.queue_position.unwrap()),
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!(admitted, 2, "exactly the cap");
    let occupied: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id WHERE t.status <> 'queued'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(occupied, 2);
    // Positions are read at creation time, so only their range is stable.
    assert!(positions.iter().all(|p| (1..=6).contains(p)));
    let queued = fx
        .service
        .list(
            &fx.cx(member(1)),
            ListThreads {
                group: Some(ThreadGroup::Open),
                limit: Some(200),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut live: Vec<u32> = queued
        .items
        .iter()
        .filter_map(|t| t.queue_position)
        .collect();
    live.sort_unstable();
    assert_eq!(
        live,
        [1, 2, 3, 4, 5, 6],
        "a dense queue after the dust settles"
    );
}

/// Replaces ids and timestamps, which differ per run, with placeholders.
fn normalize(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(s) => {
            if uuid::Uuid::parse_str(s).is_ok() {
                *s = "[uuid]".into();
            } else if s.len() > 19 && s.as_bytes().get(4) == Some(&b'-') && s.ends_with('Z') {
                *s = "[time]".into();
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(normalize),
        serde_json::Value::Object(map) => map.values_mut().for_each(normalize),
        _ => {}
    }
}

#[tokio::test]
async fn the_detail_shape_is_pinned() {
    let fx = Fx::new().await;
    let task = fx
        .entity("T", 205, "Fix login redirect", "org", &[], None)
        .await;
    let note = fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    fx.link(task, note, "relates_to").await;
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"task": "T-205", "project": project, "keep_awake_hours": 2})),
        )
        .await
        .unwrap();
    let mut json = serde_json::to_value(&t).unwrap();
    normalize(&mut json);
    insta::assert_json_snapshot!("thread_detail", json);
}

// ---- starting in a project (plan threads-ux-v2 D3, A3) ----

#[tokio::test]
async fn a_thread_in_a_two_repo_project_gets_both_repos_with_the_default_branch_rule() {
    let fx = Fx::new().await;
    let project = fx
        .pproject("Both", &[("acme/app", "main"), ("acme/docs", "main")])
        .await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "Ship it", "project": project})),
        )
        .await
        .unwrap();
    let repos: Vec<_> = t
        .repos
        .iter()
        .map(|r| (r.repo.as_str(), r.branch.as_str(), r.created_branch))
        .collect();
    assert_eq!(
        repos,
        [
            ("acme/app", "th-1/ship-it", true),
            ("acme/docs", "th-1/ship-it", true)
        ]
    );
    let p = t.summary.project.expect("the detail names the project");
    assert_eq!(
        (p.id.as_uuid(), p.name.as_str(), false),
        (project, "Both", false)
    );
    let created = fx.events("threads.thread.created").await;
    let payload: serde_json::Value = sqlx::Row::get(&created[0], "payload");
    assert_eq!(payload["project_id"], project.to_string());
}

#[tokio::test]
async fn a_project_repo_keeps_its_own_base_branch_with_and_without_a_branch() {
    let fx = Fx::new().await;
    let project = fx
        .pproject("Mixed", &[("acme/app", "trunk"), ("acme/docs", "main")])
        .await;
    let cx = fx.cx(member(1));
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "one", "project": project})))
        .await
        .unwrap();
    assert_eq!(t.repos[0].base_branch, "trunk");
    assert_eq!(t.repos[1].base_branch, "main");
    assert!(t.repos.iter().all(|r| r.created_branch));
    // The binding the sandbox reads carries it.
    let b = wrapt_threads::sandbox::binding(&fx.deps, "th-1")
        .await
        .unwrap();
    assert_eq!(b.repos[0].base_branch, "trunk");
    // An existing branch changes only the branch, not the base.
    let t = fx
        .service
        .create(
            &cx,
            input(json!({"goal": "two", "project": project, "branch": "feat/x"})),
        )
        .await
        .unwrap();
    assert_eq!(t.repos[0].base_branch, "trunk");
    assert_eq!(t.repos[1].base_branch, "main");
}

#[tokio::test]
async fn a_branch_applies_to_every_repo_and_is_not_created() {
    let fx = Fx::new().await;
    let project = fx
        .pproject("Both", &[("acme/app", "main"), ("acme/docs", "main")])
        .await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project, "branch": "release/1.0"})),
        )
        .await
        .unwrap();
    assert_eq!(t.repos.len(), 2);
    for r in &t.repos {
        assert_eq!(r.branch, "release/1.0");
        assert!(!r.created_branch);
    }
}

#[tokio::test]
async fn without_a_project_a_thread_has_no_repos() {
    let fx = Fx::new().await;
    fx.pproject("Unused", &[("acme/app", "main")]).await;
    let t = fx.start("no project").await;
    assert!(t.repos.is_empty());
    // The thread belongs to the first project, which binds no repo here.
    assert_eq!(t.summary.project.unwrap().slug, "default");
}

#[tokio::test]
async fn an_archived_project_is_refused_with_its_reason() {
    let fx = Fx::new().await;
    let project = fx.pproject("Old", &[("acme/app", "main")]).await;
    fx.projects.archive(project);
    let e = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::ProjectArchived);
    assert_eq!(e.reason(), Some("project_archived"));
    assert_eq!(fx.thread_count().await, 0);
}

#[tokio::test]
async fn a_repo_that_left_the_allow_list_refuses_the_start_at_the_project() {
    let fx = Fx::new().await;
    // `acme/gone` is not in `[threads] repos`.
    let project = fx
        .pproject("Stale", &[("acme/app", "main"), ("acme/gone", "main")])
        .await;
    let e = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .unwrap_err();
    assert_eq!(invalid_pointers(&e), ["/project"]);
    assert_eq!(fx.thread_count().await, 0);
}

#[tokio::test]
async fn a_guest_starts_in_a_project_without_repos_and_is_refused_one_with_repos() {
    let fx = Fx::new().await;
    let with_repos = fx.pproject("App", &[("acme/app", "main")]).await;
    let empty = fx.pproject("Empty", &[]).await;
    let cx = fx.cx(guest(3));
    // A project that binds repos: guests never get repos checked out, so it stays refused.
    let e = fx
        .service
        .create(&cx, input(json!({"goal": "x", "project": with_repos})))
        .await
        .unwrap_err();
    assert_eq!(invalid_pointers(&e), ["/project"]);
    assert_eq!(fx.thread_count().await, 0);
    // A project with no repos starts, by id and by slug, with no repos and no grant.
    let t = fx
        .service
        .create(&cx, input(json!({"goal": "x", "project": empty})))
        .await
        .unwrap();
    assert!(t.repos.is_empty());
    assert_eq!(t.summary.project.as_ref().unwrap().slug, "empty");
    fx.service
        .create(&cx, input(json!({"goal": "y", "project": "empty"})))
        .await
        .unwrap();
    // An absent project resolves as for everyone else.
    fx.service
        .create(&cx, input(json!({"goal": "z"})))
        .await
        .unwrap();
    // A member is unchanged: the project's repos are checked out.
    let m = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "m", "project": with_repos})),
        )
        .await
        .unwrap();
    assert_eq!(m.repos.len(), 1);
    // The dialog lists no project to a guest.
    assert!(fx.service.options(&cx).await.unwrap().projects.is_empty());
}

#[tokio::test]
async fn threads_get_shows_the_project() {
    let fx = Fx::new().await;
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .unwrap();
    fx.start("without").await;
    let tools = wrapt_threads::mcp_tools(fx.deps.clone());
    let get = tools.iter().find(|t| t.name == "threads.get").unwrap();
    let (actor, principal) = agent(1);
    let cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    let out = (get.handler)(wrapt_mcp_api::ToolCall {
        cx,
        args: json!({}),
    })
    .await
    .unwrap()
    .value;
    assert_eq!(
        out["project"],
        json!({"id": project.to_string(), "slug": "app", "name": "App"})
    );
    assert_eq!(out["repos"][0]["repo"], "acme/app");
    // A thread started with no project belongs to the first project.
    let cx = fx.cx(member(1));
    let out = (get.handler)(wrapt_mcp_api::ToolCall {
        cx,
        args: json!({"key": "TH-2"}),
    })
    .await
    .unwrap()
    .value;
    assert_eq!(out["project"]["slug"], "default");
}

#[tokio::test]
async fn the_pill_follows_the_status_and_the_waiting_reason_end_to_end() {
    let fx = Fx::new().await;
    fx.start("a goal").await;
    let cases = [
        ("running", None, "running"),
        ("running", Some("capacity"), "running"),
        ("idle", None, "idle"),
        ("idle", Some("reply"), "idle"),
        ("idle", Some("capacity"), "idle"),
        ("idle", Some("approval"), "waiting_for_you"),
        ("provisioning", None, "starting"),
        ("resuming", None, "starting"),
        ("suspended", None, "suspended"),
        ("queued", None, "queued"),
        ("done", None, "done"),
        ("failed", None, "failed"),
    ];
    for (status, reason, pill) in cases {
        sqlx::query(
            "UPDATE threads.thread SET status = $1, waiting_reason = $2, failure_class = $3
             WHERE number = 1",
        )
        .bind(status)
        .bind(reason)
        .bind((status == "failed").then_some("other"))
        .execute(fx.test.admin())
        .await
        .unwrap();
        let got = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
        assert_eq!(got.summary.pill.as_str(), pill, "{status} {reason:?}");
        assert_eq!(got.summary.pending_approvals, 0);
    }
}

#[tokio::test]
async fn a_goal_alone_sends_no_first_turn_and_reaches_only_the_binding_context() {
    let fx = Fx::new().await;
    fx.start("Fix the login redirect.").await;
    let sends: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.driver_command WHERE kind = 'send'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(sends, 0, "a goal is context, not a first turn");
    let users: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.event WHERE kind = 'message.user'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(users, 0);
    let b = wrapt_threads::sandbox::binding(&fx.deps, "th-1")
        .await
        .unwrap();
    assert!(b.context_md.contains("Fix the login redirect."));
}
