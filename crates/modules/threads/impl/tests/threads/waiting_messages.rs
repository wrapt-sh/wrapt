//! Messages that wait while the container stops (ADR-0052): one that no driver ever fetched moves
//! along to the next generation and reaches the agent once; one that was fetched and never
//! confirmed is not run again, and the chat says so and offers to send it again.

use serde_json::{Value, json};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    DriverCommandAck, DriverCommandBody, DriverCommandsQuery, StateReport, Transition,
};
use wrapt_threads_api::{CommandOutcome, FinishThread, PostMessage, SandboxState};

use super::stream::{batch, ev, live};
use super::support::http::{Api, Reply};
use super::support::*;

const KEY: &str = "TH-1";
const SANDBOX: &str = "th-1";

fn message(text: &str) -> PostMessage {
    serde_json::from_value(json!({ "text": text })).unwrap()
}

/// Posts a message as the owner; returns its `seq` in the chat.
async fn say(fx: &Fx, text: &str) -> u64 {
    fx.service
        .post_message(&fx.cx(member(1)), KEY, message(text))
        .await
        .unwrap()
        .seq
}

/// Asks until there is an answer. The limit only ends a test that failed.
async fn comes<T>(mut ask: impl AsyncFnMut() -> Option<T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            if let Some(answer) = ask().await {
                return answer;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("it never came")
}

/// What a driver of `generation` fetches: the command's seq and its body.
async fn fetch(fx: &Fx, generation: u64) -> Vec<(u64, DriverCommandBody)> {
    sandbox::driver_commands(
        &fx.deps,
        SANDBOX,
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

fn texts(commands: &[(u64, DriverCommandBody)]) -> Vec<String> {
    commands
        .iter()
        .filter_map(|(_, body)| match body {
            DriverCommandBody::Send { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

async fn confirm(fx: &Fx, generation: u64, commands: &[(u64, DriverCommandBody)]) {
    for (seq, _) in commands {
        answer(fx, generation, *seq, CommandOutcome::Ok, None).await;
    }
}

/// The runner reports that the machine of `generation` does not run any more.
async fn machine_stopped(fx: &Fx, generation: u64) {
    machine_is(
        fx,
        generation,
        Transition::Observe,
        SandboxState::SuspendedHot,
    )
    .await;
}

/// The runner reports `state` of the machine of `generation`.
async fn machine_is(fx: &Fx, generation: u64, transition: Transition, state: SandboxState) {
    sandbox::report_state(
        &fx.deps,
        SANDBOX,
        &StateReport {
            epoch: None,
            runner_user: None,
            generation,
            transition,
            attempt: 1,
            state,
            machine: None,
            workspace_ref: Some("wrapt-ws-example".into()),
            snapshot_ref: None,
            dirty: Some(true),
            error: None,
            unsupported: None,
        },
    )
    .await
    .unwrap();
}

/// What the container of an earlier generation does with what it gets for `generation`: it
/// refuses it. Returns what it got.
async fn refuse(fx: &Fx, generation: u64) -> Vec<String> {
    let got = fetch(fx, generation).await;
    for (seq, _) in &got {
        answer(
            fx,
            generation,
            *seq,
            CommandOutcome::Failed,
            Some("stale generation"),
        )
        .await;
    }
    texts(&got)
}

async fn answer(fx: &Fx, generation: u64, seq: u64, outcome: CommandOutcome, detail: Option<&str>) {
    sandbox::ack_driver_command(
        &fx.deps,
        SANDBOX,
        seq,
        &DriverCommandAck {
            generation,
            outcome,
            detail: detail.map(str::to_owned),
        },
    )
    .await
    .unwrap();
}

/// The thread's status, the desired state and the generation of its sandbox.
async fn now(fx: &Fx) -> (String, String, i64) {
    sqlx::query_as(
        "SELECT t.status, s.desired_state, s.generation
         FROM threads.thread t JOIN threads.sandbox s ON s.thread_id = t.id WHERE t.number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

fn is(status: &str, desired: &str, generation: i64) -> (String, String, i64) {
    (status.to_owned(), desired.to_owned(), generation)
}

/// The messages the chat says may not have arrived.
async fn undelivered(fx: &Fx) -> Vec<u64> {
    let notes: Vec<Value> = sqlx::query_scalar(
        "SELECT payload FROM threads.event
         WHERE kind = 'system' AND payload ->> 'code' = 'message.undelivered' ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    notes
        .iter()
        .map(|n| n["message"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn a_message_nobody_fetched_reaches_the_agent_once_and_in_order_after_the_container_stopped()
{
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    say(&fx, "two").await;
    machine_stopped(&fx, 1).await;
    // The thread wakes up by itself, as it does when somebody writes to a suspended thread.
    assert_eq!(now(&fx).await, is("resuming", "running", 3));

    let got = fetch(&fx, 3).await;
    assert_eq!(texts(&got), ["one", "two"]);
    confirm(&fx, 3, &got).await;
    assert!(fetch(&fx, 3).await.is_empty());
    assert!(undelivered(&fx).await.is_empty());

    // Later generations do not run them again.
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, KEY, None).await.unwrap();
    machine_stopped(&fx, 4).await;
    fx.service.resume(&cx, KEY, None).await.unwrap();
    assert_eq!(now(&fx).await, is("resuming", "running", 5));
    assert!(fetch(&fx, 5).await.is_empty());
}

#[tokio::test]
async fn a_fetched_message_is_not_run_again_and_the_chat_says_so_once() {
    let fx = Fx::new().await;
    live(&fx).await;
    let fetched = say(&fx, "push the branch").await;
    assert_eq!(texts(&fetch(&fx, 1).await), ["push the branch"]);
    say(&fx, "and tell me").await;
    machine_stopped(&fx, 1).await;
    assert_eq!(undelivered(&fx).await, [fetched]);
    assert_eq!(texts(&fetch(&fx, 3).await), ["and tell me"]);

    // The note is not repeated for the same message: now it is the other one's turn.
    machine_stopped(&fx, 3).await;
    let notes = undelivered(&fx).await;
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert_eq!(notes[0], fetched);
    assert_ne!(notes[1], fetched);
}

#[tokio::test]
async fn the_note_about_a_lost_message_reaches_people_who_watch() {
    let fx = Fx::new().await;
    live(&fx).await;
    let fetched = say(&fx, "push the branch").await;
    fetch(&fx, 1).await;
    machine_stopped(&fx, 1).await;
    // Published after the commit, by a task of its own.
    let note = comes(async || {
        fx.sink
            .outputs()
            .into_iter()
            .map(|o| o.2)
            .find(|e| e["data"]["code"] == "message.undelivered")
    })
    .await;
    assert_eq!(note["kind"], "system");
    assert_eq!(note["data"]["message"], fetched);
    assert_eq!(
        note["data"]["text"],
        "This message may not have reached the agent."
    );
}

#[tokio::test]
async fn a_confirmed_message_is_neither_run_again_nor_reported() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    let got = fetch(&fx, 1).await;
    confirm(&fx, 1, &got).await;
    machine_stopped(&fx, 1).await;
    assert_eq!(now(&fx).await, is("suspended", "suspended", 2));
    fx.service
        .resume(&fx.cx(member(1)), KEY, None)
        .await
        .unwrap();
    assert!(fetch(&fx, 3).await.is_empty());
    assert!(undelivered(&fx).await.is_empty());
}

/// What was lost before stays lost: a command of an earlier generation, and one that a server of
/// the previous version wrote (it says nothing about fetching).
#[tokio::test]
async fn what_was_lost_long_ago_never_runs() {
    let fx = Fx::new().await;
    live(&fx).await;
    sqlx::query(
        "INSERT INTO threads.driver_command (thread_id, seq, generation, kind, payload, message_seq)
         SELECT id, v.seq, v.generation, 'send',
                jsonb_build_object('text', v.text, 'refs', '[]'::jsonb, 'interrupt', false), v.message
         FROM threads.thread,
              (VALUES (901, 0, 'an earlier generation', 1), (902, 1, 'an older server', NULL::int))
                  AS v(seq, generation, text, message)
         WHERE number = 1",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    machine_stopped(&fx, 1).await;
    assert_eq!(now(&fx).await, is("suspended", "suspended", 2));
    assert!(undelivered(&fx).await.is_empty());
    fx.service
        .resume(&fx.cx(member(1)), KEY, None)
        .await
        .unwrap();
    assert!(fetch(&fx, 3).await.is_empty());
}

/// Every other kind of command belongs to the container it was written for.
#[tokio::test]
async fn only_messages_move_along() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    sqlx::query(
        "INSERT INTO threads.driver_command (thread_id, seq, generation, kind, payload)
         SELECT id, 900 + k.n, 1, k.kind, '{}'::jsonb
         FROM threads.thread,
              unnest(ARRAY['interrupt', 'approve', 'switch_driver', 'set_permission_mode',
                           'set_model', 'restart_driver', 'scrub_credentials',
                           'refresh_credentials', 'stop']) WITH ORDINALITY AS k(kind, n)
         WHERE number = 1",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    machine_stopped(&fx, 1).await;
    let moved: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM threads.driver_command WHERE generation > 1")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(moved, ["send"]);
}

/// Admission queues the first message again until the agent's first turn. It must not move along
/// as well, and a message written behind it stays behind it.
#[tokio::test]
async fn the_first_message_is_sent_once_and_stays_first() {
    let fx = Fx::new().await;
    fx.service
        .create(&fx.cx(member(1)), input(json!({"message": "first"})))
        .await
        .unwrap();
    say(&fx, "second").await;
    say(&fx, "third").await;
    machine_stopped(&fx, 1).await;
    assert_eq!(now(&fx).await, is("resuming", "running", 3));
    let got = fetch(&fx, 3).await;
    assert_eq!(texts(&got), ["first", "second", "third"]);
    // Taken by the agent: none of them comes again.
    confirm(&fx, 3, &got).await;
    sandbox::ingest(
        &fx.deps,
        SANDBOX,
        &batch(3, vec![ev("turn.started", json!({}))]),
    )
    .await
    .unwrap();
    machine_stopped(&fx, 3).await;
    fx.service
        .resume(&fx.cx(member(1)), KEY, None)
        .await
        .unwrap();
    assert!(fetch(&fx, 5).await.is_empty());
}

#[tokio::test]
async fn a_message_wakes_a_thread_once_and_still_waits_for_the_next_resume() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    machine_stopped(&fx, 1).await;
    assert_eq!(now(&fx).await, is("resuming", "running", 3));
    // The new container stops too, before its driver asked for anything.
    machine_stopped(&fx, 3).await;
    assert_eq!(now(&fx).await, is("suspended", "suspended", 4));
    fx.service
        .resume(&fx.cx(member(1)), KEY, None)
        .await
        .unwrap();
    assert_eq!(texts(&fetch(&fx, 5).await), ["one"]);
}

#[tokio::test]
async fn the_resume_is_in_the_name_of_the_person_who_wrote() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    machine_stopped(&fx, 1).await;
    let resumed = fx.events("threads.thread.resumed").await;
    assert_eq!(resumed.len(), 1);
    let payload: Value = sqlx::Row::get(&resumed[0], "payload");
    assert_eq!(payload["by"], fx.deps_user(1));
}

#[tokio::test]
async fn a_thread_a_person_suspended_does_not_wake_by_itself() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, KEY, None).await.unwrap();
    machine_stopped(&fx, 2).await;
    assert_eq!(now(&fx).await, is("suspended", "suspended", 2));
    fx.service.resume(&cx, KEY, None).await.unwrap();
    assert_eq!(texts(&fetch(&fx, 3).await), ["one"]);
}

/// The idle rule suspends the thread while its runner is away with a message: nobody decided that
/// the thread shall rest, so it wakes once the container is confirmed down.
#[tokio::test]
async fn a_thread_the_idle_rule_suspended_wakes_for_its_message() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    fx.advance(24 * 60 * 60);
    fx.live("default").await;
    assert_eq!(
        wrapt_threads::sweeps::idle_suspend(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(now(&fx).await, is("suspended", "suspended", 2));
    machine_stopped(&fx, 2).await;
    assert_eq!(now(&fx).await, is("resuming", "running", 3));
    assert_eq!(texts(&fetch(&fx, 3).await), ["one"]);
}

/// A person who suspends (or stops) a thread the idle rule already suspended has the last word.
#[tokio::test]
async fn a_person_who_suspends_after_the_idle_rule_keeps_the_thread_down() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    fx.advance(24 * 60 * 60);
    fx.live("default").await;
    wrapt_threads::sweeps::idle_suspend(&fx.deps).await.unwrap();
    fx.service
        .suspend(&fx.cx(member(1)), KEY, None)
        .await
        .unwrap();
    machine_stopped(&fx, 2).await;
    assert_eq!(now(&fx).await, is("suspended", "suspended", 2));
}

#[tokio::test]
async fn a_thread_of_a_frozen_person_does_not_wake_by_itself() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    // The freeze lands while the container is already gone and nobody reported it yet.
    sqlx::query("INSERT INTO threads.user_freeze (user_id, frozen_by) VALUES ($1, $1)")
        .bind(user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    machine_stopped(&fx, 1).await;
    assert_eq!(now(&fx).await, is("suspended", "suspended", 2));
}

#[tokio::test]
async fn without_a_seat_the_thread_waits_in_the_queue_with_its_message() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    fx.leases.set_seat(false);
    machine_stopped(&fx, 1).await;
    assert_eq!(now(&fx).await, is("queued", "suspended", 2));
    fx.leases.set_seat(true);
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(texts(&fetch(&fx, 3).await), ["one"]);
}

/// A thread that is being handed over belongs to nobody who could resume it: the message waits.
#[tokio::test]
async fn a_thread_that_is_being_handed_over_does_not_wake_by_itself() {
    let fx = Fx::new().await;
    live(&fx).await;
    let give = serde_json::from_value(json!({"to": fx.deps_user(2)})).unwrap();
    fx.service
        .request_handover(&fx.cx(member(1)), KEY, give)
        .await
        .unwrap();
    say(&fx, "one").await;
    fx.service
        .accept_handover(&fx.cx(member(2)), KEY)
        .await
        .unwrap();
    machine_stopped(&fx, 1).await;
    let (status, _, generation) = now(&fx).await;
    assert_eq!((status.as_str(), generation), ("suspended", 2));
    fx.service
        .resume(&fx.cx(member(2)), KEY, None)
        .await
        .unwrap();
    assert_eq!(texts(&fetch(&fx, 3).await), ["one"]);
}

/// Finishing a thread ends what waits in it: reopened a month later it must not start to work on
/// an old message. The chat says that the message did not arrive.
#[tokio::test]
async fn a_finished_thread_takes_no_message_along() {
    let fx = Fx::new().await;
    live(&fx).await;
    let waiting = say(&fx, "one").await;
    let cx = fx.cx(member(1));
    fx.service
        .finish(&cx, KEY, FinishThread::default(), None)
        .await
        .unwrap();
    assert_eq!(undelivered(&fx).await, [waiting]);
    fx.exec(
        "UPDATE threads.sandbox SET state = 'terminated', workspace_ref = 'wrapt-ws-example'
         WHERE thread_id = $1",
        KEY,
    )
    .await;
    fx.service.resume(&cx, KEY, None).await.unwrap();
    assert_eq!(now(&fx).await, is("resuming", "running", 3));
    assert!(fetch(&fx, 3).await.is_empty());
}

// ---- while the container stops ----------------------------------------------------------------

/// The runner goes on asking until the container has stopped, and it asks in the generation of
/// the suspension. The container belongs to the one before and refuses what it gets.
#[tokio::test]
async fn a_container_that_is_to_stop_gets_no_message() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, KEY, None).await.unwrap();
    assert!(refuse(&fx, 2).await.is_empty(), "before the stop begins");
    machine_is(&fx, 2, Transition::Observe, SandboxState::Suspending).await;
    assert!(refuse(&fx, 2).await.is_empty(), "while it stops");
    machine_stopped(&fx, 2).await;
    fx.service.resume(&cx, KEY, None).await.unwrap();
    let got = fetch(&fx, 3).await;
    assert_eq!(texts(&got), ["one"]);
    confirm(&fx, 3, &got).await;
    assert!(fetch(&fx, 3).await.is_empty());
    assert!(undelivered(&fx).await.is_empty());
}

/// The thread is resumed before its container has stopped. The runner ends the stop in the
/// generation of the resume, and only the next container gets the messages.
#[tokio::test]
async fn a_resume_that_overtakes_the_stop_leaves_the_messages_to_the_next_container() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, KEY, None).await.unwrap();
    fx.service.resume(&cx, KEY, None).await.unwrap();
    say(&fx, "two").await;
    assert_eq!(now(&fx).await, is("resuming", "running", 3));
    assert!(refuse(&fx, 3).await.is_empty(), "before the stop begins");
    machine_is(&fx, 3, Transition::Observe, SandboxState::Suspending).await;
    assert!(refuse(&fx, 3).await.is_empty(), "while it stops");
    machine_is(&fx, 3, Transition::Terminate, SandboxState::Resuming).await;
    let got = fetch(&fx, 3).await;
    assert_eq!(texts(&got), ["one", "two"]);
    confirm(&fx, 3, &got).await;
    assert!(fetch(&fx, 3).await.is_empty());
    assert!(undelivered(&fx).await.is_empty());
}

/// Admission queues the first message again with the resume, so it is in the same place.
#[tokio::test]
async fn a_container_that_is_to_stop_does_not_get_the_first_message_either() {
    let fx = Fx::new().await;
    fx.service
        .create(&fx.cx(member(1)), input(json!({"message": "first"})))
        .await
        .unwrap();
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, KEY, None).await.unwrap();
    fx.service.resume(&cx, KEY, None).await.unwrap();
    assert_eq!(now(&fx).await, is("resuming", "running", 3));
    assert!(refuse(&fx, 3).await.is_empty());
    machine_is(&fx, 3, Transition::Terminate, SandboxState::Resuming).await;
    assert_eq!(texts(&fetch(&fx, 3).await), ["first"]);
}

/// The container that is to stop still gets what ends its work.
#[tokio::test]
async fn a_container_that_is_to_stop_still_gets_the_other_commands() {
    let fx = Fx::new().await;
    live(&fx).await;
    fx.service
        .suspend(&fx.cx(member(1)), KEY, None)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO threads.driver_command (thread_id, seq, generation, kind, payload)
         SELECT id, 900, 2, 'scrub_credentials', '{}'::jsonb FROM threads.thread WHERE number = 1",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert!(matches!(
        fetch(&fx, 2).await[..],
        [(900, DriverCommandBody::ScrubCredentials)]
    ));
}

/// A second container of the thread that should be gone asks as well. It refuses the message, and
/// that settles nothing: the right container still gets it.
#[tokio::test]
async fn a_message_the_wrong_container_refused_still_reaches_the_agent() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    assert_eq!(refuse(&fx, 1).await, ["one"]);
    let got = fetch(&fx, 1).await;
    assert_eq!(texts(&got), ["one"]);
    confirm(&fx, 1, &got).await;
    // A refusal that comes late takes nothing back.
    answer(
        &fx,
        1,
        got[0].0,
        CommandOutcome::Failed,
        Some("stale generation"),
    )
    .await;
    assert!(fetch(&fx, 1).await.is_empty());
}

/// If nobody else took the message, the chat says so.
#[tokio::test]
async fn a_refused_message_is_reported_when_the_container_stops() {
    let fx = Fx::new().await;
    live(&fx).await;
    let m = say(&fx, "one").await;
    assert_eq!(refuse(&fx, 1).await, ["one"]);
    machine_stopped(&fx, 1).await;
    assert_eq!(undelivered(&fx).await, [m]);
}

/// Waits until a statement of another connection waits for a row lock.
async fn somebody_waits_for_a_lock(fx: &Fx) {
    comes(async || {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
             WHERE wait_event_type = 'Lock' AND datname = current_database()
               AND pid <> pg_backend_pid())",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        waiting.then_some(())
    })
    .await;
}

/// The driver fetches at the very moment the container is reported stopped. Whoever comes second
/// waits for the first: here the fetch is first, so the message counts as fetched.
#[tokio::test]
async fn a_stop_waits_for_a_fetch_under_way_and_sees_it() {
    let fx = Fx::new().await;
    live(&fx).await;
    let m = say(&fx, "one").await;
    // The fetch, held before its commit.
    let mut fetching = fx.test.admin().begin().await.unwrap();
    sqlx::query(
        "UPDATE threads.driver_command SET fetched_at = now() WHERE message_seq IS NOT NULL",
    )
    .execute(&mut *fetching)
    .await
    .unwrap();
    tokio::join!(machine_stopped(&fx, 1), async {
        somebody_waits_for_a_lock(&fx).await;
        fetching.commit().await.unwrap();
    });
    assert_eq!(now(&fx).await, is("suspended", "suspended", 2));
    assert_eq!(undelivered(&fx).await, [m]);
}

/// The other way round: the message moved along first, so the old driver gets nothing.
#[tokio::test]
async fn a_fetch_waits_for_a_stop_under_way_and_gets_nothing() {
    let fx = Fx::new().await;
    live(&fx).await;
    say(&fx, "one").await;
    let mut stopping = fx.test.admin().begin().await.unwrap();
    sqlx::query("UPDATE threads.driver_command SET generation = 2 WHERE message_seq IS NOT NULL")
        .execute(&mut *stopping)
        .await
        .unwrap();
    let (got, ()) = tokio::join!(fetch(&fx, 1), async {
        somebody_waits_for_a_lock(&fx).await;
        stopping.commit().await.unwrap();
    });
    assert!(got.is_empty(), "{got:?}");
    let marked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.driver_command WHERE fetched_at IS NOT NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(marked, 0, "the message still waits for the new container");
}

// ---- send again -------------------------------------------------------------------------------

async fn resend(api: &Api, token: &str, seq: u64) -> Reply {
    api.call(
        token,
        "POST",
        "/api/v1/threads/{key}/messages/{seq}:resend",
        &format!("/api/v1/threads/{KEY}/messages/{seq}:resend"),
        &[],
        None,
    )
    .await
}

/// A thread with a message that was fetched and never confirmed when the container stopped.
async fn with_lost_message(api: &Api) -> u64 {
    live(&api.fx).await;
    let seq = api
        .fx
        .service
        .post_message(
            &api.fx.cx(member(1)),
            KEY,
            serde_json::from_value(json!({"text": "look at T-205", "refs": ["T-205"]})).unwrap(),
        )
        .await
        .unwrap()
        .seq;
    fetch(&api.fx, 1).await;
    machine_stopped(&api.fx, 1).await;
    assert_eq!(now(&api.fx).await, is("suspended", "suspended", 2));
    seq
}

#[tokio::test]
async fn send_again_posts_the_message_anew_and_wakes_the_thread() {
    let api = Api::new().await;
    let lost = with_lost_message(&api).await;
    let r = resend(&api, "tok-ann", lost).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let again = r.body["seq"].as_u64().unwrap();
    assert!(again > lost);
    let stored: Value = sqlx::query_scalar(
        "SELECT payload FROM threads.event WHERE kind = 'message.user' AND seq = $1",
    )
    .bind(i64::try_from(again).unwrap())
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(stored["text"], "look at T-205");
    assert_eq!(stored["refs"], json!(["T-205"]));
    assert_eq!(stored["by"], api.fx.deps_user(1));
    assert_eq!(stored["resend_of"], lost);

    assert_eq!(now(&api.fx).await, is("resuming", "running", 3));
    assert_eq!(texts(&fetch(&api.fx, 3).await), ["look at T-205"]);

    // Once: a second click, or another person's, is told so.
    let r = resend(&api, "tok-ann", lost).await;
    assert_eq!(r.status, 409, "{}", r.body);
}

#[tokio::test]
async fn send_again_works_while_the_agent_runs() {
    let api = Api::new().await;
    let lost = with_lost_message(&api).await;
    api.fx
        .service
        .resume(&api.fx.cx(member(1)), KEY, None)
        .await
        .unwrap();
    let r = resend(&api, "tok-ann", lost).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(now(&api.fx).await.2, 3, "nothing is resumed twice");
    assert_eq!(texts(&fetch(&api.fx, 3).await), ["look at T-205"]);
}

#[tokio::test]
async fn only_a_lost_message_can_be_sent_again_and_only_by_people_who_talk_to_the_agent() {
    let api = Api::new().await;
    let lost = with_lost_message(&api).await;
    // A viewer reads the thread and does not talk to the agent.
    let r = api
        .call(
            "tok-ann",
            "POST",
            "/api/v1/threads/{key}/members",
            &format!("/api/v1/threads/{KEY}/members"),
            &[],
            Some(json!({"user_id": api.fx.deps_user(2), "role": "viewer"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(resend(&api, "tok-bob", lost).await.status, 403);

    // No such message, and a message that arrived.
    assert_eq!(resend(&api, "tok-ann", 9_999).await.status, 404);
    api.fx
        .service
        .resume(&api.fx.cx(member(1)), KEY, None)
        .await
        .unwrap();
    let arrived = say(&api.fx, "hello").await;
    assert_eq!(resend(&api, "tok-ann", arrived).await.status, 409);
    let got = fetch(&api.fx, 3).await;
    confirm(&api.fx, 3, &got).await;
    assert_eq!(resend(&api, "tok-ann", arrived).await.status, 409);

    // A thread that ended takes no message.
    let ended = FinishThread {
        force: true,
        ..FinishThread::default()
    };
    api.fx
        .service
        .finish(&api.fx.cx(member(1)), KEY, ended, None)
        .await
        .unwrap();
    assert_eq!(resend(&api, "tok-ann", lost).await.status, 409);
}
