//! Loop-run threads (AG6d plan D2 to D4, D6, D12, D14; G2): creation from a system context, the
//! first input, admission, the binding and the credential gate.

use serde_json::{Value, json};
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_threads::sandbox;
use wrapt_threads::{LoopRunError, LoopRunSpec, create_loop_run};
use wrapt_threads_api::internal::{
    CredentialsQuery, DriverCommandAck, DriverCommandBody, DriverCommandsQuery,
};
use wrapt_threads_api::{
    BucketSharing, CommandOutcome, StepState, ThreadAgent, ThreadKind, ThreadStatus,
};

use super::stream::{batch, ev};
use super::support::harness::acme;
use super::support::*;

pub(super) const RUN: &str = "L-6/run-42";

pub(super) fn spec(run_ref: &str) -> LoopRunSpec {
    LoopRunSpec {
        project: None,
        run_ref: run_ref.to_owned(),
        loop_key: "L-6".to_owned(),
        version: 3,
        mode: "normal".to_owned(),
        trigger_kind: "schedule".to_owned(),
        trigger_key: "schedule:2026-10-26T06:00:00Z".to_owned(),
        owner: user(1),
        agent: ThreadAgent::Claude,
        model: None,
        machine: json!({"size": "8x32", "repos": [{"repo": "acme/app", "base_branch": "main"}]}),
        skills: vec!["triage".to_owned(), "weekly-digest".to_owned()],
        scopes: vec!["tasks:read".to_owned(), "tasks:write".to_owned()],
        toolsets: vec!["core".to_owned(), "tasks".to_owned()],
        data_classes: Vec::new(),
        integrations: Vec::new(),
        tools: vec![
            "toolset:core".to_owned(),
            "tool:loops.report_run".to_owned(),
        ],
        policies: json!({"tasks:write": {"mode": "direct"}}),
        instructions: "Triage the open bugs.\nSummarise {{what}} for the team.".to_owned(),
        inputs: json!({"project": "shop", "limit": 5}),
        last_successful_run_at: Some("2026-10-25T06:00:00Z".parse().unwrap()),
        deadline_at: "2026-10-26T12:00:00Z".parse().unwrap(),
    }
}

pub(super) async fn start(fx: &Fx, spec: LoopRunSpec) -> String {
    create_loop_run(&fx.deps, &fx.system_cx(), spec)
        .await
        .unwrap()
        .thread
}

async fn refused(fx: &Fx, spec: LoopRunSpec) -> LoopRunError {
    create_loop_run(&fx.deps, &fx.system_cx(), spec)
        .await
        .unwrap_err()
}

fn is_rejected(e: &LoopRunError) -> bool {
    matches!(e, LoopRunError::Rejected(_))
}
fn is_unavailable(e: &LoopRunError) -> bool {
    matches!(e, LoopRunError::Unavailable(_))
}

pub(super) async fn status_of(fx: &Fx, key: &str) -> String {
    fx.scalar(
        "SELECT status FROM threads.thread WHERE number = $1::bigint",
        &number_of(key).to_string(),
    )
    .await
}

async fn driver_sends(fx: &Fx, sandbox_id: &str, generation: u64) -> Vec<(u64, DriverCommandBody)> {
    sandbox::driver_commands(
        &fx.deps,
        sandbox_id,
        &DriverCommandsQuery {
            generation,
            after: 0,
            wait: None,
        },
    )
    .await
    .unwrap()
    .commands
    .into_iter()
    .map(|c| (c.seq, c.body))
    .collect()
}

#[tokio::test]
async fn it_creates_the_thread_with_the_run_facts() {
    let fx = Fx::new().await;
    let key = start(&fx, spec(RUN)).await;
    assert_eq!(key, "TH-1");

    let row = sqlx::query(
        "SELECT kind, loop_run_ref, owner_id, autonomy, driver, private, title, goal, size, status,
                loop_run FROM threads.thread WHERE number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    use sqlx::Row;
    assert_eq!(row.get::<String, _>("kind"), "loop_run");
    assert_eq!(row.get::<String, _>("loop_run_ref"), RUN);
    assert_eq!(row.get::<uuid::Uuid, _>("owner_id"), user(1).as_uuid());
    assert_eq!(row.get::<String, _>("autonomy"), "autonomous");
    assert_eq!(row.get::<String, _>("driver"), "chat");
    assert!(row.get::<bool, _>("private"));
    assert_eq!(row.get::<String, _>("title"), RUN);
    assert_eq!(
        row.get::<String, _>("goal"),
        "Loop run L-6/run-42 \u{b7} version 3 \u{b7} schedule"
    );
    assert_eq!(row.get::<String, _>("size"), "8x32");
    // FakeLeases admits at once.
    assert_eq!(row.get::<String, _>("status"), "provisioning");
    let run: Value = row.get("loop_run");
    assert_eq!(run["skills"], json!(["triage", "weekly-digest"]));
    assert_eq!(
        run["tools"],
        json!(["toolset:core", "tool:loops.report_run"])
    );
    assert_eq!(run["version"], 3);

    let repos: Vec<(String, String, String, bool)> =
        sqlx::query_as("SELECT repo, branch, base_branch, created_branch FROM threads.thread_repo")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        repos,
        vec![(
            "acme/app".to_owned(),
            "th-1/l-6-run-42".to_owned(),
            "main".to_owned(),
            true
        )]
    );
    // The owner is the only member.
    let members: Vec<(uuid::Uuid, String)> =
        sqlx::query_as("SELECT user_id, role FROM threads.thread_member")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(members, vec![(user(1).as_uuid(), "owner".to_owned())]);

    let created = fx.events("threads.thread.created").await;
    assert_eq!(created.len(), 1);
    let payload: Value = created[0].get("payload");
    assert_eq!(payload["kind"], "loop_run");
    assert_eq!(payload["private"], true);
    assert_eq!(payload["title"], RUN);
    // The owner can read it; another member cannot (private).
    let got = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    assert_eq!(got.summary.kind, ThreadKind::LoopRun);
    assert!(fx.service.get(&fx.cx(member(2)), "TH-1").await.is_err());
}

#[tokio::test]
async fn a_second_call_for_the_same_run_returns_the_same_thread() {
    let fx = Fx::new().await;
    let first = create_loop_run(&fx.deps, &fx.system_cx(), spec(RUN))
        .await
        .unwrap();
    assert!(first.created);
    let again = create_loop_run(&fx.deps, &fx.system_cx(), spec(RUN))
        .await
        .unwrap();
    assert_eq!(again.thread, first.thread);
    assert!(!again.created);
    assert_eq!(fx.thread_count().await, 1);
    assert_eq!(fx.events("threads.thread.created").await.len(), 1);
    // A different run is a different thread.
    assert_eq!(start(&fx, spec("L-6/run-43")).await, "TH-2");
}

#[tokio::test]
async fn two_concurrent_calls_create_one_thread() {
    let fx = Fx::new().await;
    let cx = fx.system_cx();
    let (a, b) = tokio::join!(
        create_loop_run(&fx.deps, &cx, spec(RUN)),
        create_loop_run(&fx.deps, &cx, spec(RUN)),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.thread, b.thread);
    assert_eq!([a.created, b.created].iter().filter(|c| **c).count(), 1);
    assert_eq!(fx.thread_count().await, 1);
}

#[tokio::test]
async fn the_first_chat_event_is_the_run_prompt() {
    let fx = Fx::new().await;
    fx.leases.set_seat(false);
    start(&fx, spec(RUN)).await;
    let row = sqlx::query(
        "SELECT seq, origin, kind, payload FROM threads.event WHERE thread_id =
         (SELECT id FROM threads.thread WHERE number = 1) ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    use sqlx::Row;
    assert_eq!(row.len(), 1);
    assert_eq!(row[0].get::<i64, _>("seq"), 1);
    assert_eq!(row[0].get::<String, _>("origin"), "system");
    assert_eq!(row[0].get::<String, _>("kind"), "message.user");
    let payload: Value = row[0].get("payload");
    assert_eq!(payload["by"], RUN);
    insta::assert_snapshot!("loop_run_prompt", payload["text"].as_str().unwrap());
    // The instructions are verbatim, placeholders in them are not substituted again.
    assert!(
        payload["text"]
            .as_str()
            .unwrap()
            .contains("Summarise {{what}} for the team.")
    );

    let mut test_run = spec("L-6/run-44");
    test_run.mode = "test".to_owned();
    start(&fx, test_run).await;
    let text: String = fx
        .scalar(
            "SELECT payload ->> 'text' FROM threads.event WHERE thread_id =
             (SELECT id FROM threads.thread WHERE number = 2::bigint AND $1 = $1)",
            "x",
        )
        .await;
    assert!(text.contains("This is a test run"));
}

#[tokio::test]
async fn the_prompt_is_a_driver_command_only_once_admission_allocated_a_generation() {
    let fx = Fx::new().await;
    // Queued: no sandbox generation yet, so no driver command.
    fx.leases.set_seat(false);
    start(&fx, spec(RUN)).await;
    assert_eq!(status_of(&fx, "TH-1").await, "queued");
    let commands: i64 = fx
        .scalar(
            "SELECT count(*) FROM threads.driver_command WHERE $1 = $1",
            "x",
        )
        .await;
    assert_eq!(commands, 0);

    // A later admission by the dispatcher queues it for the generation it allocated.
    fx.leases.set_seat(true);
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    let sends = driver_sends(&fx, "th-1", 1).await;
    assert_eq!(sends.len(), 1, "exactly one prompt");
    let DriverCommandBody::Send {
        text, interrupt, ..
    } = &sends[0].1
    else {
        panic!("the first command is the prompt: {:?}", sends[0].1);
    };
    assert!(text.contains("Triage the open bugs."));
    assert!(!interrupt);
    // Once acknowledged it is not delivered again; nothing else was queued.
    sandbox::ack_driver_command(
        &fx.deps,
        "th-1",
        sends[0].0,
        &DriverCommandAck {
            generation: 1,
            outcome: CommandOutcome::Ok,
            detail: None,
        },
    )
    .await
    .unwrap();
    assert!(driver_sends(&fx, "th-1", 1).await.is_empty());
    let total: i64 = fx
        .scalar(
            "SELECT count(*) FROM threads.driver_command WHERE $1 = $1",
            "x",
        )
        .await;
    assert_eq!(total, 1);

    // Immediate admission queues it at once.
    start(&fx, spec("L-6/run-43")).await;
    let sends = driver_sends(&fx, "th-2", 1).await;
    assert_eq!(sends.len(), 1);
    assert!(matches!(sends[0].1, DriverCommandBody::Send { .. }));
}

#[tokio::test]
async fn the_first_binding_does_not_resume_and_names_the_kind_and_the_skills() {
    let fx = Fx::new().await;
    start(&fx, spec(RUN)).await;
    // A chat event is stored (the prompt), yet there is no session to resume.
    let binding = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert!(!binding.resume);
    assert_eq!(binding.kind, ThreadKind::LoopRun);
    assert_eq!(binding.skills, vec!["triage", "weekly-digest"]);
    assert_eq!(binding.autonomy, wrapt_threads_api::Autonomy::Autonomous);
    assert_eq!(binding.size, wrapt_threads_api::SandboxSize::S8x32);
    assert_eq!(binding.repos.len(), 1);
    // The command the control plane polls carries the same binding.
    let polled = sandbox::commands(&fx.deps, &Default::default())
        .await
        .unwrap()
        .expect("a start is pending");
    let carried = polled.commands[0].binding.as_ref().unwrap();
    assert_eq!(carried.kind, ThreadKind::LoopRun);
    assert_eq!(carried.skills, vec!["triage", "weekly-digest"]);

    // The agent starts its turn: later bindings resume the session, and the prompt is no longer
    // pending for a re-provisioned generation.
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &wrapt_threads_api::internal::StepReport {
            epoch: None,
            generation: 1,
            steps: vec![wrapt_threads_api::internal::StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("turn.started", json!({}))]),
    )
    .await
    .unwrap();
    assert!(sandbox::binding(&fx.deps, "th-1").await.unwrap().resume);
    let pending: Option<i64> = fx
        .scalar(
            "SELECT (loop_run ->> 'first_input_seq')::bigint FROM threads.thread WHERE number = 1 AND $1 = $1",
            "x",
        )
        .await;
    assert_eq!(pending, None);
}

#[tokio::test]
async fn a_template_skill_that_a_pinned_plugin_bundles_is_not_an_image_skill_name() {
    let fx = Fx::new().await;
    fx.harness.install(super::support::harness::bundle(
        "acme-harness",
        "1.0.0",
        'a',
    ));
    // `triage-notes` is the plugin's skill, `weekly-digest` is an image skill.
    let mut s = spec(RUN);
    s.skills = vec!["triage-notes".to_owned(), "weekly-digest".to_owned()];
    start(&fx, s).await;
    let binding = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert_eq!(binding.skills, vec!["weekly-digest"]);
    assert_eq!(binding.harnesses[0].skills[0].name, "triage-notes");
}

#[tokio::test]
async fn an_interactive_threads_binding_resume_is_unchanged() {
    let fx = Fx::new().await;
    fx.start("work").await;
    let b = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert!(!b.resume);
    assert_eq!(b.kind, ThreadKind::Interactive);
    assert!(b.skills.is_empty());
    // Stored chat events still make an interactive thread resume (unchanged rule).
    fx.exec(
        "UPDATE threads.thread SET last_seq = 3 WHERE id = $1",
        "TH-1",
    )
    .await;
    assert!(sandbox::binding(&fx.deps, "th-1").await.unwrap().resume);
}

// ---- credentials ------------------------------------------------------------------

const ACME_SECRET: &str = "fictional-acme-secret-0042";

/// A run of `acme-harness` whose owner (the loop's owner) has a personal key.
async fn acme_run(declared: &[&str]) -> (Fx, wrapt_threads::ThreadsDeps) {
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    let mut s = spec(RUN);
    s.integrations = declared.iter().map(|d| (*d).to_owned()).collect();
    start(&fx, s).await;
    sandbox::binding(&fx.deps, "th-1").await.unwrap();
    let keys = FakePersonalKeys::new();
    keys.set(user(1), ACME_SECRET, "https://acme.example");
    let mut deps = fx.deps.clone();
    deps.personal_credentials = keys;
    (fx, deps)
}

#[tokio::test]
async fn a_harness_credential_is_delivered_to_a_loop_run_only_when_declared() {
    for (declared, delivered) in [
        (vec!["acme"], true),
        (vec!["github"], false),
        (vec![], false),
    ] {
        let (_fx, deps) = acme_run(&declared).await;
        let got = sandbox::credentials(&deps, "th-1", &CredentialsQuery { generation: 1 })
            .await
            .unwrap();
        let token = got
            .credentials
            .get("acme-harness.acme-key")
            .map(|c| c.token.expose().to_owned());
        assert_eq!(
            token.as_deref(),
            delivered.then_some(ACME_SECRET),
            "{declared:?}"
        );
    }
}

// ---- refusals --------------------------------------------------------------------------------

#[tokio::test]
async fn only_the_system_may_start_a_loop_run_thread() {
    let fx = Fx::new().await;
    let e = create_loop_run(&fx.deps, &fx.cx(member(1)), spec(RUN))
        .await
        .unwrap_err();
    assert!(is_rejected(&e), "{e:?}");
    let admin_cx = fx.cx(Principal::new(user(2), Role::Admin, PrincipalKind::Session));
    assert!(is_rejected(
        &create_loop_run(&fx.deps, &admin_cx, spec(RUN))
            .await
            .unwrap_err()
    ));
    assert_eq!(fx.thread_count().await, 0);
}

#[tokio::test]
async fn a_bad_request_is_rejected_and_nothing_is_written() {
    let fx = Fx::new().await;
    for (name, machine) in [
        ("unknown machine key", json!({"cpus": 4})),
        ("unknown repo", json!({"repos": [{"repo": "acme/unknown"}]})),
        (
            "repeated repo",
            json!({"repos": [{"repo": "acme/app"}, {"repo": "acme/app"}]}),
        ),
        ("bad size", json!({"size": "64x256"})),
        (
            "bad branch",
            json!({"repos": [{"repo": "acme/app", "branch": "../x"}]}),
        ),
        ("16x64 for a member", json!({"size": "16x64"})),
    ] {
        let mut s = spec(RUN);
        s.machine = machine;
        let e = refused(&fx, s).await;
        assert!(is_rejected(&e), "{name}: {e:?}");
    }
    let mut s = spec(RUN);
    s.model = Some("no-such-model".to_owned());
    assert!(is_rejected(&refused(&fx, s).await));
    let mut s = spec(RUN);
    s.data_classes = vec!["revenue".to_owned(), "no_such_class".to_owned()];
    assert!(is_rejected(&refused(&fx, s).await), "an unknown class");
    assert_eq!(fx.thread_count().await, 0);

    // The same spec with null machine takes the defaults of a thread.
    let mut s = spec(RUN);
    s.machine = Value::Null;
    start(&fx, s).await;
    let size: String = fx
        .scalar(
            "SELECT size FROM threads.thread WHERE number = 1 AND $1 = $1",
            "x",
        )
        .await;
    assert_eq!(size, "4x16");
}

#[tokio::test]
async fn the_largest_size_is_for_an_administrator_owner() {
    let fx = Fx::new().await;
    fx.make_admin(4).await;
    let mut s = spec(RUN);
    s.owner = user(4);
    s.machine = json!({"size": "16x64"});
    start(&fx, s).await;
    let size: String = fx
        .scalar(
            "SELECT size FROM threads.thread WHERE number = 1 AND $1 = $1",
            "x",
        )
        .await;
    assert_eq!(size, "16x64");
}

#[tokio::test]
async fn a_frozen_or_guest_owner_is_rejected() {
    let fx = Fx::new().await;
    sqlx::query("INSERT INTO threads.user_freeze (user_id, frozen_by) VALUES ($1, $2)")
        .bind(user(1).as_uuid())
        .bind(user(2).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(is_rejected(&refused(&fx, spec(RUN)).await));
    // User 3 is a guest.
    let mut s = spec("L-6/run-43");
    s.owner = user(3);
    assert!(is_rejected(&refused(&fx, s).await));
    // A user that does not exist.
    let mut s = spec("L-6/run-44");
    s.owner = user(99);
    assert!(is_rejected(&refused(&fx, s).await));
    assert_eq!(fx.thread_count().await, 0);
}

#[tokio::test]
async fn a_disabled_threads_or_codex_is_unavailable() {
    let fx = Fx::new().await;
    // Codex off (it is on by default since AG6c's entry gate passed).
    fx.set("threads.codex_enabled", json!(false)).await;
    let mut s = spec(RUN);
    s.agent = ThreadAgent::Codex;
    s.model = None;
    assert!(is_unavailable(&refused(&fx, s.clone()).await));
    fx.set("threads.codex_enabled", json!(true)).await;
    start(&fx, s).await;
    // Threads off for the owner.
    fx.gate(false).await;
    let e = refused(&fx, spec("L-6/run-43")).await;
    assert!(is_unavailable(&e), "{e:?}");
    assert_eq!(fx.thread_count().await, 1);
    // A repeated start of a run that has its thread still answers with it.
    assert_eq!(
        start(&fx, {
            let mut s = spec(RUN);
            s.agent = ThreadAgent::Codex;
            s
        })
        .await,
        "TH-1"
    );
}

#[tokio::test]
async fn no_bucket_that_could_serve_the_owner_is_unavailable_but_a_busy_one_queues() {
    let fx = Fx::with_pool().await;
    // No bucket at all.
    let e = refused(&fx, spec(RUN)).await;
    assert!(is_unavailable(&e), "{e:?}");
    // Somebody else's personal seat does not serve the owner.
    fx.seat(
        "seat-of-user-2",
        BucketSharing::Personal,
        Some(2),
        1,
        pooling::TOKEN_A,
    )
    .await;
    assert!(is_unavailable(&refused(&fx, spec(RUN)).await));
    // Pooled seats without an acceptance cannot serve anybody.
    fx.seat("pool-01", BucketSharing::Pooled, None, 1, pooling::TOKEN_B)
        .await;
    assert!(is_unavailable(&refused(&fx, spec(RUN)).await));
    assert_eq!(fx.thread_count().await, 0);

    // The owner's own seat exists but is busy: the thread queues.
    fx.seat(
        "seat-of-user-1",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_C,
    )
    .await;
    let first = fx.start("takes the only seat").await;
    assert_eq!(first.summary.status, ThreadStatus::Provisioning);
    let key = start(&fx, spec(RUN)).await;
    assert_eq!(status_of(&fx, &key).await, "queued");
    let got = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(
        got.queue_reason,
        Some(wrapt_threads_api::QueueReason::NoFreeSeat)
    );
}

// ---- admission -------------------------------------------------------------------------------

#[tokio::test]
async fn a_loop_run_is_admitted_into_the_reserved_slots() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "seat-of-user-1",
        BucketSharing::Personal,
        Some(1),
        10,
        pooling::TOKEN_A,
    )
    .await;
    fx.set("threads.max_running", json!(2)).await;
    fx.set("threads.loop_reserved", json!(1)).await;
    let a = fx.start("fills the interactive share").await;
    assert_eq!(a.summary.status, ThreadStatus::Provisioning);
    let b = fx.start("over the interactive share").await;
    assert_eq!(b.summary.status, ThreadStatus::Queued);
    // The loop run takes the reserved slot.
    let key = start(&fx, spec(RUN)).await;
    assert_eq!(status_of(&fx, &key).await, "provisioning");
    let leases = fx.leases_of(&key).await;
    assert_eq!(leases.len(), 1);
}

#[tokio::test]
async fn the_dispatcher_admits_a_queued_interactive_thread_before_a_loop_run() {
    let fx = Fx::with_pool().await;
    // No seat yet: the loop run queues first, an interactive thread second. The loop run
    // exists with a seat for another person, which does not serve the owner of the thread.
    fx.seat(
        "seat-of-user-1",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    let holder = fx.start("holds the only slot").await;
    let run = start(&fx, spec(RUN)).await;
    let interactive = fx.start("queued after the run").await;
    assert_eq!(status_of(&fx, &run).await, "queued");
    assert_eq!(interactive.summary.status, ThreadStatus::Queued);
    // The slot frees: the interactive thread is admitted first although the run waited longer.
    fx.report_sandbox(&holder.summary.key, "suspended_hot")
        .await;
    fx.exec(
        "UPDATE threads.pool_lease SET state = 'released' WHERE thread_id = $1",
        &holder.summary.key,
    )
    .await;
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        &holder.summary.key,
    )
    .await;
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(status_of(&fx, &run).await, "queued");
    assert_ne!(status_of(&fx, &interactive.summary.key).await, "queued");
}

// ---- Inbox (D12) -----------------------------------------------------------------------------

#[test]
fn loop_run_threads_raise_no_failed_waiting_or_ttl_notice() {
    use wrapt_shell_api::EventView;
    let view = |kind: &str, facet_kind: &str, payload: Value| EventView {
        event_type: kind.into(),
        schema_version: 1,
        occurred_at: "2026-10-26T12:00:00Z".parse().unwrap(),
        actor: wrapt_core::Actor::User { user_id: user(9) },
        subject_ref: "TH-12".parse().unwrap(),
        subject_id: uuid::Uuid::from_u128(12),
        subject_version: None,
        payload,
        facets: Some(
            json!({"owner_id": user(1), "status": "idle", "kind": facet_kind})
                .as_object()
                .unwrap()
                .clone(),
        ),
    };
    let describe = |ev: &EventView| -> usize {
        wrapt_threads::inbox_describers()
            .into_iter()
            .filter(|(kind, _)| *kind == ev.event_type)
            .map(|(_, d)| d.describe(ev).len())
            .sum()
    };
    let cases = [
        (
            "threads.thread.failed",
            json!({"failure_class": "boot", "title": "T"}),
        ),
        (
            "threads.thread.waiting_for_reply",
            json!({"owner_id": user(1), "title": "T", "waiting_minutes": 5}),
        ),
        (
            "threads.thread.ttl_warning",
            json!({"owner_id": user(1), "title": "T", "suspended_days": 12, "finishes_at": "2026-10-28T12:00:00Z"}),
        ),
    ];
    for (kind, payload) in cases {
        assert_eq!(
            describe(&view(kind, "interactive", payload.clone())),
            1,
            "{kind}"
        );
        assert_eq!(describe(&view(kind, "loop_run", payload)), 0, "{kind}");
    }
}

// ---------------------------------------------------------------------------------------------
// Projects and the legacy `repos` form (plan threads-ux-v2 D9, task D4)
// ---------------------------------------------------------------------------------------------

async fn repo_rows(fx: &Fx) -> Vec<(String, String, String, bool)> {
    sqlx::query_as("SELECT repo, branch, base_branch, created_branch FROM threads.thread_repo")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_run_in_a_project_gets_its_repos_in_order_with_the_project_base_branches() {
    let fx = Fx::new().await;
    let project = fx
        .pproject("Shop", &[("acme/docs", "trunk"), ("acme/app", "main")])
        .await;
    let mut s = spec(RUN);
    s.project = Some(project);
    s.machine = json!({"size": "8x32"});
    start(&fx, s).await;
    assert_eq!(
        repo_rows(&fx).await,
        vec![
            (
                "acme/docs".to_owned(),
                "th-1/l-6-run-42".to_owned(),
                "trunk".to_owned(),
                true
            ),
            (
                "acme/app".to_owned(),
                "th-1/l-6-run-42".to_owned(),
                "main".to_owned(),
                true
            ),
        ]
    );
    let stored: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, Some(project));
    let created = fx.events("threads.thread.created").await;
    let payload: Value = sqlx::Row::get(&created[0], "payload");
    assert_eq!(payload["project_id"], json!(project));
}

#[tokio::test]
async fn a_branch_in_a_project_run_names_every_repo_branch_and_is_not_created() {
    let fx = Fx::new().await;
    let project = fx
        .pproject("Shop", &[("acme/app", "trunk"), ("acme/docs", "main")])
        .await;
    let mut s = spec(RUN);
    s.project = Some(project);
    s.machine = json!({"branch": "release/weekly"});
    start(&fx, s).await;
    assert_eq!(
        repo_rows(&fx).await,
        vec![
            (
                "acme/app".to_owned(),
                "release/weekly".to_owned(),
                "trunk".to_owned(),
                false
            ),
            (
                "acme/docs".to_owned(),
                "release/weekly".to_owned(),
                "main".to_owned(),
                false
            ),
        ]
    );
    let mut s = spec("L-6/run-43");
    s.project = Some(project);
    s.machine = json!({"branch": "../x"});
    assert!(is_rejected(&refused(&fx, s).await));
}

#[tokio::test]
async fn a_legacy_machine_with_repos_still_starts_with_its_repo_branch_and_base_branch() {
    let fx = Fx::new().await;
    let mut s = spec(RUN);
    s.machine =
        json!({"repos": [{"repo": "acme/app", "branch": "nightly", "base_branch": "trunk"}]});
    start(&fx, s).await;
    assert_eq!(
        repo_rows(&fx).await,
        vec![(
            "acme/app".to_owned(),
            "nightly".to_owned(),
            "trunk".to_owned(),
            false
        )]
    );
    let stored: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, Some(wrapt_projects_api::DEFAULT_PROJECT_ID));
}

#[tokio::test]
async fn a_project_with_repos_an_archived_or_unknown_project_and_a_removed_repo_are_rejected() {
    let fx = Fx::new().await;
    let live = fx.pproject("Shop", &[("acme/app", "main")]).await;
    let archived = fx.pproject("Old", &[("acme/app", "main")]).await;
    fx.projects.archive(archived);
    let gone = fx.pproject("Gone", &[("acme/left-the-list", "main")]).await;
    for (name, project, machine) in [
        ("both", Some(live), json!({"repos": [{"repo": "acme/app"}]})),
        ("archived", Some(archived), json!({})),
        ("unknown", Some(uuid::Uuid::now_v7()), json!({})),
        ("a repo that left the list", Some(gone), json!({})),
        ("a branch without a project", None, json!({"branch": "x"})),
        // `machine.project` is ignored (PJ8e), so it never gives a branch a project.
        (
            "a branch with only a machine project",
            None,
            json!({"project": live, "branch": "x"}),
        ),
    ] {
        let mut s = spec(RUN);
        s.project = project;
        s.machine = machine;
        let e = refused(&fx, s).await;
        assert!(is_rejected(&e), "{name}: {e:?}");
    }
    assert_eq!(fx.thread_count().await, 0);
}

#[tokio::test]
async fn a_run_with_two_classes_is_admitted_and_writes_no_source_rows() {
    let fx = Fx::new().await;
    let mut s = spec(RUN);
    s.data_classes = vec!["revenue".to_owned(), "crm.pii".to_owned()];
    let key = start(&fx, s).await;
    let classes: Vec<String> =
        sqlx::query_scalar("SELECT classes FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .map(|c: Vec<String>| c)
            .unwrap();
    assert!(classes.contains(&"revenue".to_owned()) && classes.contains(&"crm.pii".to_owned()));
    let sources: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.thread_source")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(sources, 0);
    assert_eq!(key, "TH-1");
}
