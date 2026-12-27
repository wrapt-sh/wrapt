//! Chat commands over REST (plan AG6a D10, D20, G7): events and blobs with Read checks,
//! messages, interrupt, driver switching and autonomy, each ending as a driver command.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::DriverCommandsQuery;

use super::stream::{batch, ev, live};
use super::support::http::Api;
use super::support::*;

const MESSAGES: &str = "/api/v1/threads/{key}/messages";
const EVENTS: &str = "/api/v1/threads/{key}/events";

async fn post(api: &Api, token: &str, key: &str, body: Value) -> super::support::http::Reply {
    api.call(
        token,
        "POST",
        MESSAGES,
        &format!("/api/v1/threads/{key}/messages"),
        &[],
        Some(body),
    )
    .await
}

async fn commands(fx: &Fx) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('seq', seq, 'kind', kind, 'payload', payload, 'generation', generation)
         FROM threads.driver_command ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn add_member(api: &Api, key: &str, user: u128, role: &str) {
    let r = api
        .call(
            "tok-ann",
            "POST",
            "/api/v1/threads/{key}/members",
            &format!("/api/v1/threads/{key}/members"),
            &[],
            Some(json!({"user_id": api.fx.deps_user(user), "role": role})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn a_message_is_stored_at_once_and_queued_for_the_agent() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let r = post(
        &api,
        "tok-ann",
        &key,
        json!({"text": "Please look at T-205", "refs": ["T-205"]}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["seq"], 1);
    assert_eq!(r.body["queued"], false);

    // The sender sees it at once: stored, streamed, announced.
    let out = api.fx.sink.outputs();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].2["kind"], "message.user");
    assert_eq!(out[0].2["origin"], "chat");
    assert_eq!(out[0].2["data"]["text"], "Please look at T-205");
    assert_eq!(out[0].2["data"]["by"], api.fx.deps_user(1));
    let posted = api.fx.events("threads.message.posted").await;
    assert_eq!(posted.len(), 1);

    // And the driver is told to send it.
    let cmds = commands(&api.fx).await;
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["kind"], "send");
    assert_eq!(cmds[0]["generation"], 1);
    assert_eq!(cmds[0]["payload"]["text"], "Please look at T-205");
    assert_eq!(cmds[0]["payload"]["refs"], json!(["T-205"]));
    assert_eq!(cmds[0]["payload"]["interrupt"], false);
    let polled = sandbox::driver_commands(
        &api.fx.deps,
        "th-1",
        &DriverCommandsQuery {
            generation: 1,
            after: 0,
            wait: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(polled.commands.len(), 1);
    assert!(matches!(
        polled.commands[0].body,
        wrapt_threads_api::internal::DriverCommandBody::Send { .. }
    ));
}

#[tokio::test]
async fn interrupt_sets_the_flag_and_the_console_queues_the_message() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let r = post(
        &api,
        "tok-ann",
        &key,
        json!({"text": "stop that", "interrupt": true}),
    )
    .await;
    assert_eq!(r.status, 201);
    assert_eq!(commands(&api.fx).await[0]["payload"]["interrupt"], true);

    // While the console has the agent the message waits in the driver queue (THR-FR-52).
    api.fx
        .exec(
            "UPDATE threads.thread SET driver = 'console' WHERE id = $1",
            &key,
        )
        .await;
    let r = post(&api, "tok-ann", &key, json!({"text": "later please"})).await;
    assert_eq!(r.status, 201);
    assert_eq!(r.body["queued"], true);
    let notes: Vec<Value> = api
        .fx
        .sink
        .outputs()
        .into_iter()
        .map(|o| o.2)
        .filter(|e| e["kind"] == "system")
        .collect();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["data"]["code"], "console.queued");
    assert!(
        notes[0]["data"]["text"]
            .as_str()
            .unwrap()
            .contains("Console has the agent")
    );
    assert_eq!(
        commands(&api.fx).await.len(),
        2,
        "still queued for the driver"
    );
}

#[tokio::test]
async fn who_may_message_and_in_which_states() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    add_member(&api, &key, 2, "viewer").await;
    let body = json!({"text": "hello"});
    assert_eq!(
        post(&api, "tok-bob", &key, body.clone()).await.status,
        403,
        "viewers read"
    );
    assert_eq!(
        post(&api, "tok-agent", &key, body.clone()).await.status,
        403
    );
    assert_eq!(
        post(&api, "tok-admin", &key, body.clone()).await.status,
        403,
        "not a member"
    );
    add_member(&api, &key, 4, "collaborator").await;
    assert_eq!(
        post(&api, "tok-admin", &key, body.clone()).await.status,
        201
    );

    for bad in [
        json!({"text": "  "}),
        json!({"text": "x".repeat(20_001)}),
        json!({"text": "ok", "refs": ["not a ref!"]}),
    ] {
        let r = post(&api, "tok-ann", &key, bad).await;
        assert_eq!(r.status, 422, "{}", r.body);
    }
    // A suspended thread has no driver to take the message.
    api.fx
        .service
        .suspend(&api.fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    let r = post(&api, "tok-ann", &key, body).await;
    assert_eq!(r.status, 409, "{}", r.body);

    // A private thread is invisible to a stranger.
    let hidden = api
        .create("tok-ann", &[], json!({"goal": "secret", "private": true}))
        .await;
    let hidden = hidden.body["key"].as_str().unwrap().to_owned();
    assert_eq!(
        post(&api, "tok-bob", &hidden, json!({"text": "hi"}))
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn interrupt_and_switch_driver_become_commands() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let r = api.act("tok-ann", &key, "interrupt", &[], None).await;
    assert_eq!(r.status, 204, "{}", r.body);
    let r = api
        .act(
            "tok-ann",
            &key,
            "switchDriver",
            &[],
            Some(json!({"to": "console", "interrupt": true})),
        )
        .await;
    assert_eq!(r.status, 204, "{}", r.body);
    let cmds = commands(&api.fx).await;
    assert_eq!(cmds[0]["kind"], "interrupt");
    assert_eq!(cmds[1]["kind"], "switch_driver");
    assert_eq!(cmds[1]["payload"]["to"], "console");
    assert_eq!(cmds[1]["payload"]["interrupt"], true);
    // The driver in charge only changes when the driver says so.
    let t = api.get("tok-ann", &key).await;
    assert_ne!(t.body["driver"], "console");
    let note = api
        .fx
        .sink
        .outputs()
        .into_iter()
        .map(|o| o.2)
        .find(|e| e["kind"] == "system");
    assert_eq!(note.unwrap()["data"]["code"], "driver.switch_requested");

    let r = api
        .act(
            "tok-ann",
            &key,
            "switchDriver",
            &[],
            Some(json!({"to": "none"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    let r = api
        .act(
            "tok-ann",
            &key,
            "switchDriver",
            &[],
            Some(json!({"to": "elsewhere"})),
        )
        .await;
    assert_eq!(r.status, 400, "{}", r.body);
    let r = api.act("tok-bob", &key, "interrupt", &[], None).await;
    assert_eq!(
        r.status, 403,
        "Bob reads the thread but is no member: {}",
        r.body
    );
}

async fn switch(api: &Api, key: &str, to: &str) {
    let r = api
        .act(
            "tok-ann",
            key,
            "switchDriver",
            &[],
            Some(json!({"to": to, "interrupt": false})),
        )
        .await;
    assert_eq!(r.status, 204, "{}", r.body);
}

fn switches(cmds: &[Value]) -> Vec<&str> {
    cmds.iter()
        .filter(|c| c["kind"] == "switch_driver")
        .map(|c| c["payload"]["to"].as_str().unwrap())
        .collect()
}

/// OS5c-3 D6: Console, then Chat, while the chat's turn runs (threadd has finished neither): the
/// second click is compared with the switch still under way, not with the driver in charge, so it
/// reaches threadd and cancels the first. The same click twice is still one command.
#[tokio::test]
async fn a_switch_back_to_chat_during_a_running_turn_reaches_the_driver() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    api.fx
        .exec(
            "UPDATE threads.thread SET driver = 'chat' WHERE id = $1",
            &key,
        )
        .await;
    switch(&api, &key, "console").await;
    switch(&api, &key, "console").await;
    switch(&api, &key, "chat").await;
    assert_eq!(switches(&commands(&api.fx).await), ["console", "chat"]);
    // Once threadd has finished every switch, the driver in charge decides again.
    api.fx
        .exec(
            "UPDATE threads.driver_command SET acked_at = now(), outcome = 'ok' WHERE thread_id = $1",
            &key,
        )
        .await;
    switch(&api, &key, "chat").await;
    assert_eq!(switches(&commands(&api.fx).await), ["console", "chat"]);
}

/// The reverse during a console turn: Chat, then Console.
#[tokio::test]
async fn a_switch_back_to_console_during_a_running_turn_reaches_the_driver() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    api.fx
        .exec(
            "UPDATE threads.thread SET driver = 'console' WHERE id = $1",
            &key,
        )
        .await;
    switch(&api, &key, "chat").await;
    switch(&api, &key, "console").await;
    assert_eq!(switches(&commands(&api.fx).await), ["chat", "console"]);
    // A switch of an older machine (generation) is not under way any more.
    api.fx
        .exec(
            "UPDATE threads.driver_command SET generation = 0 WHERE thread_id = $1",
            &key,
        )
        .await;
    switch(&api, &key, "console").await;
    assert_eq!(switches(&commands(&api.fx).await), ["chat", "console"]);
}

#[tokio::test]
async fn changing_autonomy_sets_the_permission_mode_of_the_live_driver() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let version = api.get("tok-ann", &key).await.body["version"].clone();
    let r = api
        .patch(
            "tok-ann",
            &key,
            &[("If-Match", &format!("\"{version}\""))],
            json!({"autonomy": "ask"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let cmds = commands(&api.fx).await;
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["kind"], "set_permission_mode");
    assert_eq!(cmds[0]["payload"]["mode"], "ask");
}

#[tokio::test]
async fn events_page_by_seq_and_follow_the_thread_acl() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let big = "z".repeat(70 * 1024);
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev("message.agent", json!({"msg_id": "m1", "text": "one"})),
                ev(
                    "tool.completed",
                    json!({"call_id": "c", "status": "ok", "output": big}),
                ),
                ev("message.agent", json!({"msg_id": "m2", "text": "three"})),
            ],
        ),
    )
    .await
    .unwrap();
    let uri = |q: &str| format!("/api/v1/threads/{key}/events{q}");
    let page = api
        .call("tok-ann", "GET", EVENTS, &uri("?from=2&limit=1"), &[], None)
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    assert_eq!(page.body["events"].as_array().unwrap().len(), 1);
    assert_eq!(page.body["events"][0]["seq"], 2);
    assert_eq!(page.body["next_from"], 3);
    assert_eq!(page.body["head"], 3);
    let rest = api
        .call("tok-ann", "GET", EVENTS, &uri("?from=3"), &[], None)
        .await;
    assert_eq!(rest.body["events"].as_array().unwrap().len(), 1);
    assert!(rest.body.get("next_from").is_none() || rest.body["next_from"].is_null());
    // The pointer a long chunk carries: ask for that offset alone.
    let after = api
        .call(
            "tok-ann",
            "GET",
            EVENTS,
            &uri("?after=1&limit=1"),
            &[],
            None,
        )
        .await;
    assert_eq!(after.body["events"][0]["seq"], 2);
    let bad = api
        .call("tok-ann", "GET", EVENTS, &uri("?limit=0"), &[], None)
        .await;
    assert_eq!(bad.status, 400, "{}", bad.body);

    // The blob the large field became.
    let reference = page.body["events"][0]["data"]["output_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    let id = reference.trim_start_matches("blob:");
    let blob_uri = format!("/api/v1/threads/{key}/blobs/{id}");
    let blob = api
        .call(
            "tok-ann",
            "GET",
            "/api/v1/threads/{key}/blobs/{id}",
            &blob_uri,
            &[],
            None,
        )
        .await;
    assert_eq!(blob.status, 200);
    assert_eq!(blob.body.as_str().unwrap().len(), 70 * 1024);
    assert!(blob.header("content-type").starts_with("text/plain"));
    let missing = format!("/api/v1/threads/{key}/blobs/{}", uuid::Uuid::now_v7());
    let r = api
        .call(
            "tok-ann",
            "GET",
            "/api/v1/threads/{key}/blobs/{id}",
            &missing,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 404);

    // Under a restricted class the transcript follows the class (D9).
    api.fx
        .exec(
            "UPDATE threads.thread SET data_class = 'revenue', classes = '{revenue}' WHERE id = $1",
            &key,
        )
        .await;
    for (token, status) in [("tok-ann", 404), ("tok-ann-revenue", 200), ("tok-bob", 404)] {
        let r = api.call(token, "GET", EVENTS, &uri(""), &[], None).await;
        assert_eq!(r.status, status, "events as {token}: {}", r.body);
        let r = api
            .call(
                token,
                "GET",
                "/api/v1/threads/{key}/blobs/{id}",
                &blob_uri,
                &[],
                None,
            )
            .await;
        assert_eq!(r.status, status, "blob as {token}");
    }
}

/// An untitled thread (no goal, no task) whose driver is up: `TH-1`.
pub(super) async fn live_untitled(fx: &Fx) -> String {
    let t = fx
        .service
        .create(&fx.cx(member(1)), input(json!({})))
        .await
        .unwrap();
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &wrapt_threads_api::internal::StepReport {
            epoch: None,
            generation: 1,
            steps: vec![wrapt_threads_api::internal::StepItem {
                key: "start_agent".to_owned(),
                state: wrapt_threads_api::StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    t.summary.key
}

async fn title_state(fx: &Fx) -> (String, bool) {
    let row = sqlx::query("SELECT title, untitled FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (row.get("title"), row.get("untitled"))
}

async fn graph_title(fx: &Fx) -> String {
    sqlx::query_scalar("SELECT title FROM graph.entity WHERE prefix = 'TH' AND number = 1")
        .fetch_optional(fx.test.admin())
        .await
        .unwrap()
        .unwrap_or_default()
}

#[tokio::test]
async fn the_first_chat_message_titles_an_untitled_thread_once() {
    let api = Api::new().await;
    let key = live_untitled(&api.fx).await;
    assert_eq!(title_state(&api.fx).await, ("New thread".to_owned(), true));
    let long = format!("  Fix the login loop {}\nsecond line", "x".repeat(100));
    let r = post(&api, "tok-ann", &key, json!({"text": long})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let (title, untitled) = title_state(&api.fx).await;
    assert!(!untitled);
    assert_eq!(title.chars().count(), 80);
    assert!(title.starts_with("Fix the login loop xxx"));
    let updated = api.fx.events("threads.thread.updated").await;
    let last = updated.last().expect("an updated event");
    let payload: Value = last.get("payload");
    assert_eq!(payload["changes"]["title"]["to"], title);
    assert_eq!(payload["changes"]["title"]["from"], "New thread");
    assert_eq!(graph_title(&api.fx).await, title);
    // A second message does not retitle.
    let before = api.fx.events("threads.thread.updated").await.len();
    let r = post(&api, "tok-ann", &key, json!({"text": "Another thing"})).await;
    assert_eq!(r.status, 201);
    assert_eq!(title_state(&api.fx).await.0, title);
    assert_eq!(api.fx.events("threads.thread.updated").await.len(), before);
}

#[tokio::test]
async fn an_explicit_title_survives_the_first_message() {
    let api = Api::new().await;
    let key = live_untitled(&api.fx).await;
    let patch = wrapt_threads_api::ThreadPatch {
        title: Some("Chosen name".to_owned()),
        ..Default::default()
    };
    api.fx
        .service
        .update(&api.fx.cx(member(1)), &key, patch, None)
        .await
        .unwrap();
    let r = post(&api, "tok-ann", &key, json!({"text": "Fix the login loop"})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        title_state(&api.fx).await,
        ("Chosen name".to_owned(), false)
    );
}

#[tokio::test]
async fn an_empty_message_does_not_title_the_thread() {
    let api = Api::new().await;
    let key = live_untitled(&api.fx).await;
    let r = post(&api, "tok-ann", &key, json!({"text": "   "})).await;
    assert_eq!(r.status, 422);
    assert_eq!(title_state(&api.fx).await, ("New thread".to_owned(), true));
}

#[tokio::test]
async fn the_first_console_message_titles_an_untitled_thread() {
    let fx = Fx::new().await;
    live_untitled(&fx).await;
    let mut console = ev(
        "message.user",
        json!({"text": "Check the flaky test", "by": fx.deps_user(1)}),
    );
    console.origin = wrapt_threads_api::EventOrigin::Console;
    sandbox::ingest(&fx.deps, "th-1", &batch(1, vec![console]))
        .await
        .unwrap();
    assert_eq!(
        title_state(&fx).await,
        ("Check the flaky test".to_owned(), false)
    );
    let updated = fx.events("threads.thread.updated").await;
    let payload: Value = updated.last().unwrap().get("payload");
    assert_eq!(payload["changes"]["title"]["to"], "Check the flaky test");
    assert_eq!(graph_title(&fx).await, "Check the flaky test");
    // A second console message does not retitle.
    let mut again = ev("message.user", json!({"text": "Something else"}));
    again.origin = wrapt_threads_api::EventOrigin::Console;
    sandbox::ingest(&fx.deps, "th-1", &batch(1, vec![again]))
        .await
        .unwrap();
    assert_eq!(title_state(&fx).await.0, "Check the flaky test");
}

/// A console line typed at `second` (the guest sends it without `by`; the core stores it as
/// console input).
fn console_line(text: &str, second: i64) -> wrapt_threads_api::internal::NewEvent {
    let mut event = ev("message.user", json!({"text": text}));
    event.turn = None;
    event.at = wrapt_core::Timestamp::from_jiff(jiff::Timestamp::from_second(second).unwrap());
    event
}

/// Ann hands the thread to Bob; the handover completed at `second`.
async fn hand_over_to_bob(fx: &Fx, key: &str, second: i64) {
    let sql = format!(
        "WITH h AS (INSERT INTO threads.thread_handover
                (id, thread_id, from_user, to_user, requested_by, phase, requested_at, completed_at)
             VALUES (gen_random_uuid(), $1, '{ann}', '{bob}', '{ann}', 'completed',
                     to_timestamp({second} - 10), to_timestamp({second})))
         UPDATE threads.thread SET owner_id = '{bob}' WHERE id = $1",
        ann = fx.deps_user(1),
        bob = fx.deps_user(2),
    );
    fx.exec(&sql, key).await;
}

/// The `by` of each `message.user` and `message.agent` as the events API serves them (read as
/// Bob, who reads the thread before and after the handover).
async fn authors(api: &Api, key: &str) -> Vec<(String, String, Value)> {
    let page = api
        .call(
            "tok-bob",
            "GET",
            EVENTS,
            &format!("/api/v1/threads/{key}/events?from=1"),
            &[],
            None,
        )
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    page.body["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "message.user" || e["kind"] == "message.agent")
        .map(|e| {
            (
                e["data"]["text"].as_str().unwrap().to_owned(),
                e["origin"].as_str().unwrap().to_owned(),
                e["data"]["by"].clone(),
            )
        })
        .collect()
}

/// OS5c-3 D6: only the owner types in the console, so a console message read through the events
/// API names the owner as its author; nothing is stored.
#[tokio::test]
async fn a_console_message_is_read_with_the_owner_as_its_author() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(1, vec![console_line("typed in the console", 1_800_000_000)]),
    )
    .await
    .unwrap();
    assert_eq!(
        authors(&api, &key).await,
        [(
            "typed in the console".to_owned(),
            "console".to_owned(),
            json!(api.fx.deps_user(1))
        )]
    );
    let stored: Value =
        sqlx::query_scalar("SELECT payload FROM threads.event WHERE kind = 'message.user'")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert!(stored.get("by").is_none(), "nothing is stored: {stored}");
    // The stream serves the same JSON as the events API: live and on replay.
    let live_line = api
        .fx
        .sink
        .outputs()
        .into_iter()
        .map(|o| o.2)
        .find(|e| e["kind"] == "message.user")
        .unwrap();
    assert_eq!(live_line["data"]["by"], json!(api.fx.deps_user(1)));
    let replayed = wrapt_threads::stream::replay(&api.fx.deps, &key, 1, 100)
        .await
        .unwrap();
    let replayed = replayed
        .iter()
        .find(|(_, e)| e["kind"] == "message.user")
        .unwrap();
    assert_eq!(replayed.1["data"]["by"], json!(api.fx.deps_user(1)));
}

/// After a handover, old history keeps the owner of its time, and later lines name the new one.
#[tokio::test]
async fn console_messages_before_a_handover_keep_the_owner_of_their_time() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(1, vec![console_line("before", 1_800_000_000)]),
    )
    .await
    .unwrap();
    hand_over_to_bob(&api.fx, &key, 1_800_000_100).await;
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(1, vec![console_line("after", 1_800_000_200)]),
    )
    .await
    .unwrap();
    assert_eq!(
        authors(&api, &key).await,
        [
            (
                "before".to_owned(),
                "console".to_owned(),
                json!(api.fx.deps_user(1))
            ),
            (
                "after".to_owned(),
                "console".to_owned(),
                json!(api.fx.deps_user(2))
            ),
        ]
    );
}

/// A line typed before the handover whose batch arrives after it is still the old owner's.
#[tokio::test]
async fn a_console_message_delivered_after_a_handover_names_the_owner_who_typed_it() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    hand_over_to_bob(&api.fx, &key, 1_800_000_100).await;
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![console_line("typed before, sent after", 1_800_000_050)],
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        authors(&api, &key).await,
        [(
            "typed before, sent after".to_owned(),
            "console".to_owned(),
            json!(api.fx.deps_user(1))
        )]
    );
}

/// Chat messages keep their own author and agents' messages get none.
#[tokio::test]
async fn chat_and_agent_messages_keep_their_authors() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let r = post(&api, "tok-ann", &key, json!({"text": "from the chat"})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "message.agent",
                json!({"msg_id": "m1", "text": "from the agent"}),
            )],
        ),
    )
    .await
    .unwrap();
    hand_over_to_bob(&api.fx, &key, 1_900_000_000).await;
    assert_eq!(
        authors(&api, &key).await,
        [
            (
                "from the chat".to_owned(),
                "chat".to_owned(),
                json!(api.fx.deps_user(1))
            ),
            ("from the agent".to_owned(), "chat".to_owned(), Value::Null),
        ]
    );
}
