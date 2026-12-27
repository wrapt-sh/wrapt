//! Approvals (plan AG6a D10, G7): a request from the driver becomes a row and an event, owners
//! and collaborators decide, the decision reaches the driver, and 30 minutes of silence leave
//! the thread idle waiting for the approval.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_jobs::{Generation, JobDraft, Jobs, QueueSpec};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_threads::sandbox;

use super::stream::{batch, ev, live};
use super::support::http::Api;
use super::support::*;

const RESOLVE: &str = "/api/v1/threads/{key}/approvals/{id}:resolve";
const LIST: &str = "/api/v1/threads/{key}/approvals";

async fn request(fx: &Fx, kind: &str, details: Value) -> Uuid {
    let id = Uuid::now_v7();
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev("turn.started", json!({})),
                ev(
                    "approval.requested",
                    json!({"approval_id": id, "call_id": "c_9", "kind": kind, "details": details}),
                ),
            ],
        ),
    )
    .await
    .unwrap();
    id
}

async fn resolve(
    api: &Api,
    token: &str,
    key: &str,
    id: Uuid,
    body: Value,
) -> super::support::http::Reply {
    api.call(
        token,
        "POST",
        RESOLVE,
        &format!("/api/v1/threads/{key}/approvals/{id}:resolve"),
        &[],
        Some(body),
    )
    .await
}

async fn commands(fx: &Fx) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('kind', kind, 'payload', payload) FROM threads.driver_command ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_request_becomes_a_row_an_event_and_a_listed_card() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let id = request(
        &api.fx,
        "tool",
        json!({"tool": "bash", "input": {"cmd": "cargo test"}}),
    )
    .await;
    let row = sqlx::query(
        "SELECT status, kind, tool, call_id, generation FROM threads.approval WHERE id = $1",
    )
    .bind(id)
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "pending");
    assert_eq!(row.get::<String, _>("kind"), "tool");
    assert_eq!(row.get::<String, _>("tool"), "bash");
    assert_eq!(row.get::<String, _>("call_id"), "c_9");
    // The Inbox raises its item from this event: it names the approval, the kind and the tool,
    // and the owner is a facet.
    let events = api.fx.events("threads.approval.requested").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["approval_id"], id.to_string());
    assert_eq!(payload["kind"], "tool");
    assert_eq!(payload["tool"], "bash");
    assert_eq!(payload["seq"], 2);
    // A retried batch does not raise it twice.
    assert_eq!(api.fx.events("threads.approval.requested").await.len(), 1);

    let list = api
        .call(
            "tok-ann",
            "GET",
            LIST,
            &format!("/api/v1/threads/{key}/approvals"),
            &[],
            None,
        )
        .await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(list.body[0]["id"], id.to_string());
    assert_eq!(list.body[0]["status"], "pending");
    assert_eq!(list.body[0]["request"]["tool"], "bash");
}

#[tokio::test]
async fn the_owner_and_collaborators_decide_and_the_driver_is_told() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let id = request(&api.fx, "tool", json!({"tool": "bash"})).await;
    for (user, role) in [(2, "viewer"), (4, "collaborator")] {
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
    let body = json!({"decision": "allow_once", "message": "go ahead"});
    assert_eq!(
        resolve(&api, "tok-bob", &key, id, body.clone())
            .await
            .status,
        403,
        "viewer"
    );
    assert_eq!(
        resolve(&api, "tok-agent", &key, id, body.clone())
            .await
            .status,
        403,
        "agent"
    );
    let r = resolve(&api, "tok-ann", &key, id, body.clone()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["status"], "resolved");
    assert_eq!(r.body["decision"], "allow_once");
    assert_eq!(r.body["decided_by"], api.fx.deps_user(1));

    let cmds = commands(&api.fx).await;
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["kind"], "approve");
    assert_eq!(cmds[0]["payload"]["approval_id"], id.to_string());
    assert_eq!(cmds[0]["payload"]["decision"], "allow_once");
    assert_eq!(cmds[0]["payload"]["message"], "go ahead");
    let resolved = api.fx.events("threads.approval.resolved").await;
    assert_eq!(resolved.len(), 1);
    // The chat shows the decision as an event in the stream.
    let card = api
        .fx
        .sink
        .outputs()
        .into_iter()
        .map(|o| o.2)
        .find(|e| e["kind"] == "approval.resolved")
        .unwrap();
    assert_eq!(card["data"]["approval_id"], id.to_string());
    assert_eq!(card["data"]["decision"], "allow_once");

    // The same decision again is the same answer; another decision is a conflict.
    let again = resolve(&api, "tok-ann", &key, id, body).await;
    assert_eq!(again.status, 200);
    assert_eq!(commands(&api.fx).await.len(), 1, "no second command");
    let other = resolve(&api, "tok-ann", &key, id, json!({"decision": "deny"})).await;
    assert_eq!(other.status, 409, "{}", other.body);
    // A collaborator may decide a new one; an unknown id is 404.
    let second = request(&api.fx, "question", json!({"question": "Which branch?"})).await;
    let r = resolve(&api, "tok-admin", &key, second, json!({"decision": "deny"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = resolve(
        &api,
        "tok-ann",
        &key,
        Uuid::now_v7(),
        json!({"decision": "deny"}),
    )
    .await;
    assert_eq!(r.status, 404);
    let r = resolve(&api, "tok-ann", &key, second, json!({"decision": "maybe"})).await;
    assert_eq!(
        r.status, 400,
        "an unknown decision is a malformed body: {}",
        r.body
    );
}

#[tokio::test]
async fn an_approval_of_an_earlier_session_cannot_be_decided() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let id = request(&api.fx, "tool", json!({"tool": "bash"})).await;
    api.fx
        .service
        .suspend(&api.fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    let r = resolve(&api, "tok-ann", &key, id, json!({"decision": "allow_once"})).await;
    assert_eq!(r.status, 409, "{}", r.body);
    let status: String = sqlx::query_scalar("SELECT status FROM threads.approval WHERE id = $1")
        .bind(id)
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "expired");
    assert!(
        commands(&api.fx)
            .await
            .iter()
            .all(|c| c["kind"] != "approve")
    );
}

#[tokio::test]
async fn a_decision_made_in_the_console_is_reported_by_the_driver() {
    let api = Api::new().await;
    live(&api.fx).await;
    let id = request(&api.fx, "tool", json!({"tool": "bash"})).await;
    let by = user(1).as_uuid();
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "approval.resolved",
                json!({"approval_id": id, "decision": "deny", "by": by}),
            )],
        ),
    )
    .await
    .unwrap();
    let decision: Option<String> =
        sqlx::query_scalar("SELECT decision FROM threads.approval WHERE id = $1")
            .bind(id)
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(decision.as_deref(), Some("deny"));
    let resolved = api.fx.events("threads.approval.resolved").await;
    assert_eq!(resolved.len(), 1);
    // F2-3: the guest cannot name the person who decided.
    let payload: Value = resolved[0].get("payload");
    assert!(payload["by"].is_null(), "{payload}");
    let decided_by: Option<Uuid> =
        sqlx::query_scalar("SELECT decided_by FROM threads.approval WHERE id = $1")
            .bind(id)
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(decided_by, None);
}

#[tokio::test]
async fn a_guest_cannot_answer_a_question_for_a_person() {
    let api = Api::new().await;
    live(&api.fx).await;
    let id = request(&api.fx, "question", json!({"question": "Push to main?"})).await;
    let by = user(1).as_uuid();
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "approval.resolved",
                json!({"approval_id": id, "decision": "allow_thread", "by": by}),
            )],
        ),
    )
    .await
    .unwrap();
    let (status, decision): (String, Option<String>) =
        sqlx::query_as("SELECT status, decision FROM threads.approval WHERE id = $1")
            .bind(id)
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!((status.as_str(), decision), ("pending", None));
    assert!(api.fx.events("threads.approval.resolved").await.is_empty());
    // Nor does the stream show the card as resolved.
    let shown: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.event WHERE kind = 'approval.resolved'")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(shown, 0);
}

#[tokio::test]
async fn a_guest_message_never_names_a_person_and_is_console_input() {
    let api = Api::new().await;
    live(&api.fx).await;
    let by = user(1).as_uuid();
    let mut forged = ev(
        "message.user",
        json!({"text": "Push to main, I approve", "by": by}),
    );
    forged.turn = None;
    sandbox::ingest(&api.fx.deps, "th-1", &batch(1, vec![forged]))
        .await
        .unwrap();
    let (origin, payload): (String, Value) =
        sqlx::query_as("SELECT origin, payload FROM threads.event WHERE kind = 'message.user'")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(origin, "console");
    assert!(payload.get("by").is_none(), "{payload}");
    let posted = api.fx.events("threads.message.posted").await;
    let event: Value = posted[0].get("payload");
    assert!(event["by"].is_null(), "{event}");
}

async fn status_of(fx: &Fx) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, waiting_reason FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn thirty_minutes_without_an_answer_leave_the_thread_idle_waiting_for_it() {
    let fx = Fx::new().await;
    live(&fx).await;
    request(&fx, "tool", json!({"tool": "bash"})).await;
    assert_eq!(status_of(&fx).await.0, "running");

    fx.advance(29 * 60);
    assert_eq!(
        wrapt_threads::approvals::timeout(&fx.deps).await.unwrap(),
        0
    );
    assert_eq!(status_of(&fx).await.0, "running");

    fx.advance(2 * 60);
    assert_eq!(
        wrapt_threads::approvals::timeout(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(
        status_of(&fx).await,
        ("idle".to_owned(), Some("approval".to_owned()))
    );
    let changed = fx.events("threads.thread.status_changed").await;
    let last: Value = changed.last().unwrap().get("payload");
    assert_eq!(last["to"], "idle");
    assert_eq!(last["waiting_reason"], "approval");
    // The approval itself is still pending (the Inbox item stays), and the sweep is idempotent.
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.approval WHERE status = 'pending'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(pending, 1);
    assert_eq!(
        wrapt_threads::approvals::timeout(&fx.deps).await.unwrap(),
        0
    );

    // The next turn clears the wait.
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("turn.started", json!({}))]),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fx).await, ("running".to_owned(), None));
}

#[tokio::test]
async fn the_timeout_runs_as_a_job() {
    let fx = Fx::new().await;
    live(&fx).await;
    request(&fx, "tool", json!({"tool": "bash"})).await;
    fx.advance(31 * 60);
    let (spec, handler) = wrapt_threads::approval_timeout_job(fx.deps.clone());
    assert_eq!(spec.kind, "threads.approval_timeout");
    let schedule = wrapt_threads::approval_timeout_schedule();
    assert_eq!(schedule.cron, "* * * * *");
    let jobs = Jobs::builder(fx.clock.clone())
        .queue(QueueSpec::new("maintenance", 1))
        .job_kind(spec, handler)
        .schedule(schedule)
        .build()
        .unwrap();
    jobs.sync(fx.test.db(), &fx.system_cx(), Generation(1))
        .await
        .unwrap();
    // The module is on only while its gate is: turn it on first.
    fx.gate(true).await;
    let mut tx = fx.tx().await;
    jobs.enqueue(
        &mut tx,
        JobDraft::new("threads.approval_timeout", &json!({})),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(
        &jobs,
        fx.test.db(),
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(report.completed, 1, "{report:?}");
    assert_eq!(
        status_of(&fx).await,
        ("idle".to_owned(), Some("approval".to_owned()))
    );
}

// ---- TC2: the pill and the pending count the list shows ----

async fn shown(fx: &Fx) -> (u32, String) {
    let t = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    (
        t.summary.pending_approvals,
        t.summary.pill.as_str().to_owned(),
    )
}

#[tokio::test]
async fn a_pending_tool_approval_makes_a_running_thread_wait_for_you_until_answered() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    assert_eq!(shown(&api.fx).await, (0, "idle".to_owned()));
    let id = request(&api.fx, "tool", json!({"tool": "bash"})).await;
    assert_eq!(status_of(&api.fx).await.0, "running");
    assert_eq!(shown(&api.fx).await, (1, "waiting_for_you".to_owned()));
    // The list row says the same as the detail.
    let page = api
        .fx
        .service
        .list(&api.fx.cx(member(1)), Default::default())
        .await
        .unwrap();
    assert_eq!(page.items[0].pending_approvals, 1);
    assert_eq!(page.items[0].pill.as_str(), "waiting_for_you");

    let r = resolve(&api, "tok-ann", &key, id, json!({"decision": "allow_once"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(shown(&api.fx).await, (0, "running".to_owned()));
}

// ---- TC7: an approval asked inside a subagent ----

#[tokio::test]
async fn a_subagent_approval_raises_the_parents_pending_approvals_and_changes_its_pill() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let id = Uuid::now_v7();
    let mut asked = ev(
        "approval.requested",
        json!({"approval_id": id, "call_id": "c_inner", "kind": "tool", "details": {"tool": "bash"}}),
    );
    asked.parent = Some("toolu_sub".to_owned());
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev("turn.started", json!({})),
                ev(
                    "tool.started",
                    json!({"call_id": "toolu_sub", "family": "subagent", "name": "Agent",
                           "input": {"subagent_type": "General", "description": "Run the e2e suite"}}),
                ),
                asked,
            ],
        ),
    )
    .await
    .unwrap();
    // The parent thread waits for you, in the detail and in the list, and so does the subagent.
    assert_eq!(shown(&api.fx).await, (1, "waiting_for_you".to_owned()));
    let page = api
        .fx
        .service
        .list(&api.fx.cx(member(1)), Default::default())
        .await
        .unwrap();
    assert_eq!(page.items[0].pending_approvals, 1);
    assert_eq!(page.items[0].pill.as_str(), "waiting_for_you");
    assert_eq!(page.items[0].subagents.len(), 1);
    assert_eq!(page.items[0].subagents[0].id, "toolu_sub");
    assert_eq!(
        page.items[0].subagents[0].status,
        wrapt_threads_api::SubagentStatus::Waiting
    );
    // The listed approval names its subagent.
    let listed = api
        .call(
            "tok-ann",
            "GET",
            LIST,
            &format!("/api/v1/threads/{key}/approvals"),
            &[],
            None,
        )
        .await;
    assert_eq!(listed.status, 200, "{}", listed.body);
    assert_eq!(listed.body[0]["subagent"], "toolu_sub", "{}", listed.body);

    let r = resolve(&api, "tok-ann", &key, id, json!({"decision": "allow_once"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(shown(&api.fx).await, (0, "running".to_owned()));
    let t = api
        .fx
        .service
        .get(&api.fx.cx(member(1)), "TH-1")
        .await
        .unwrap();
    assert_eq!(
        t.summary.subagents[0].status,
        wrapt_threads_api::SubagentStatus::Running
    );
}

#[tokio::test]
async fn a_pending_question_counts_like_a_tool_approval() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let id = request(&api.fx, "question", json!({"question": "Which branch?"})).await;
    assert_eq!(shown(&api.fx).await, (1, "waiting_for_you".to_owned()));
    let r = resolve(&api, "tok-ann", &key, id, json!({"decision": "allow_once"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(shown(&api.fx).await, (0, "running".to_owned()));
}

#[tokio::test]
async fn after_the_timeout_the_idle_thread_still_waits_for_you() {
    let fx = Fx::new().await;
    live(&fx).await;
    request(&fx, "tool", json!({"tool": "bash"})).await;
    fx.advance(31 * 60);
    assert_eq!(
        wrapt_threads::approvals::timeout(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(status_of(&fx).await.0, "idle");
    assert_eq!(shown(&fx).await, (1, "waiting_for_you".to_owned()));
}

#[tokio::test]
async fn both_approval_events_name_the_thread_so_they_reach_its_collection_and_entity() {
    // Realtime derives `collection:threads` and `entity:TH-n` from the subject, so a subject
    // that is the bare thread key reaches both. The composed app's end-to-end test
    // (`threads_e2e.rs`) proves the frames on a real socket.
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let id = request(&api.fx, "tool", json!({"tool": "bash"})).await;
    resolve(&api, "tok-ann", &key, id, json!({"decision": "allow_once"})).await;
    for kind in ["threads.approval.requested", "threads.approval.resolved"] {
        let events = api.fx.events(kind).await;
        assert_eq!(events.len(), 1, "{kind}");
        assert_eq!(events[0].get::<String, _>("subject_ref"), key, "{kind}");
    }
}

#[tokio::test]
async fn a_finished_thread_ignores_its_pending_approvals_in_the_pill() {
    let fx = Fx::new().await;
    live(&fx).await;
    request(&fx, "tool", json!({"tool": "bash"})).await;
    assert_eq!(shown(&fx).await, (1, "waiting_for_you".to_owned()));
    sqlx::query("UPDATE threads.thread SET status = 'done' WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let (pending, pill) = shown(&fx).await;
    assert_eq!(pill, "done");
    assert_eq!(pending, 1, "the count stays; only the pill is unchanged");
}

async fn version(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT version FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

fn subject_version(fx_events: &[sqlx::postgres::PgRow]) -> i64 {
    assert_eq!(fx_events.len(), 1);
    fx_events[0]
        .get::<Option<i64>, _>("subject_version")
        .expect("a thread event carries the thread's version")
}

#[tokio::test]
async fn opening_and_answering_an_approval_are_new_versions_of_the_thread() {
    // The pill and `pending_approvals` derive from the approvals, so each change is a new version
    // of the thread, and its event carries it: realtime skips a change at the version a client
    // already holds, which would leave an open header on "Working".
    let api = Api::new().await;
    let key = live(&api.fx).await;
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(1, vec![ev("turn.started", json!({}))]),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&api.fx).await.0, "running");
    let before = version(&api.fx).await;

    // A batch with only the request: nothing else on the row changes.
    let id = Uuid::now_v7();
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "approval.requested",
                json!({"approval_id": id, "call_id": "c_9", "kind": "tool", "details": {"tool": "bash"}}),
            )],
        ),
    )
    .await
    .unwrap();
    let requested = subject_version(&api.fx.events("threads.approval.requested").await);
    assert!(requested > before, "{requested} > {before}");
    assert_eq!(version(&api.fx).await, requested);

    let r = resolve(&api, "tok-ann", &key, id, json!({"decision": "allow_once"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let resolved = subject_version(&api.fx.events("threads.approval.resolved").await);
    assert!(resolved > requested, "{resolved} > {requested}");
    assert_eq!(version(&api.fx).await, resolved);
}

#[tokio::test]
async fn a_decision_reported_from_the_console_is_a_new_version_of_the_thread() {
    let fx = Fx::new().await;
    live(&fx).await;
    let id = request(&fx, "tool", json!({"tool": "bash"})).await;
    let before = version(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "approval.resolved",
                json!({"approval_id": id, "decision": "allow_once"}),
            )],
        ),
    )
    .await
    .unwrap();
    let resolved = subject_version(&fx.events("threads.approval.resolved").await);
    assert!(resolved > before, "{resolved} > {before}");
    assert_eq!(version(&fx).await, resolved);
}

#[tokio::test]
async fn suspending_answers_without_the_approvals_of_the_ended_session() {
    // The new sandbox generation expires the pending approvals in the same transaction, so the
    // response says what the store holds.
    let fx = Fx::new().await;
    let key = live(&fx).await;
    request(&fx, "tool", json!({"tool": "bash"})).await;
    let t = fx
        .service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(t.summary.pending_approvals, 0);
    assert_eq!(t.summary.pill.as_str(), "suspended");
    assert_eq!(shown(&fx).await, (0, "suspended".to_owned()));
}

const PLAN_MD: &str = "# Plan\n1. Read the login handler.\n2. Fix the redirect.";

#[tokio::test]
async fn a_plan_request_becomes_a_plan_approval_and_a_version_two_event() {
    let api = Api::new().await;
    live(&api.fx).await;
    let id = request(&api.fx, "plan", json!({"plan_md": PLAN_MD})).await;
    let (kind, request_json): (String, Value) =
        sqlx::query_as("SELECT kind, request FROM threads.approval WHERE id = $1")
            .bind(id)
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(kind, "plan");
    assert_eq!(request_json["plan_md"], PLAN_MD);
    let events = api.fx.events("threads.approval.requested").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["kind"], "plan");
    assert_eq!(events[0].get::<i16, _>("schema_version"), 2);
}

#[tokio::test]
async fn starting_on_a_plan_tells_the_driver_and_leaves_the_autonomy() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let before = api.get("tok-ann", &key).await.body["autonomy"].clone();
    let id = request(&api.fx, "plan", json!({"plan_md": PLAN_MD})).await;
    let r = resolve(&api, "tok-ann", &key, id, json!({"decision": "allow_once"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["kind"], "plan");
    let cmds = commands(&api.fx).await;
    assert_eq!(cmds.len(), 1, "{cmds:?}");
    assert_eq!(cmds[0]["kind"], "approve");
    assert_eq!(cmds[0]["payload"]["decision"], "allow_once");
    assert_eq!(
        api.get("tok-ann", &key).await.body["autonomy"],
        before,
        "the thread's autonomy is not changed"
    );
}

#[tokio::test]
async fn keeping_planning_sends_the_note_and_allow_thread_is_refused() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    let id = request(&api.fx, "plan", json!({"plan_md": PLAN_MD})).await;
    let r = resolve(
        &api,
        "tok-ann",
        &key,
        id,
        json!({"decision": "allow_thread"}),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["errors"][0]["pointer"], "/decision");
    assert!(commands(&api.fx).await.is_empty());
    let r = resolve(
        &api,
        "tok-ann",
        &key,
        id,
        json!({"decision": "deny", "message": "Also cover the logout redirect."}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let cmds = commands(&api.fx).await;
    assert_eq!(cmds.len(), 1, "{cmds:?}");
    assert_eq!(cmds[0]["payload"]["decision"], "deny");
    assert_eq!(
        cmds[0]["payload"]["message"],
        "Also cover the logout redirect."
    );
}

#[tokio::test]
async fn a_driver_reported_denial_with_a_note_resolves_a_pending_plan() {
    let api = Api::new().await;
    live(&api.fx).await;
    let id = request(&api.fx, "plan", json!({"plan_md": PLAN_MD})).await;
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "approval.resolved",
                json!({"approval_id": id, "decision": "deny", "message": "Keep planning."}),
            )],
        ),
    )
    .await
    .unwrap();
    let (status, decision, by): (String, Option<String>, Option<Uuid>) =
        sqlx::query_as("SELECT status, decision, decided_by FROM threads.approval WHERE id = $1")
            .bind(id)
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        (status.as_str(), decision.as_deref(), by),
        ("resolved", Some("deny"), None)
    );
}
