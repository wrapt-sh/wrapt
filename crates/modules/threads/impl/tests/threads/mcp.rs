//! The Threads MCP tools (plan AG6a D18, G10): an agent sees and writes only its own thread, a
//! person's token sees what the person sees, and every write is idempotent.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::{Access, ToolCall, ToolError, Toolset};
use wrapt_threads_api::{ApprovalDecision, MemberRole, ResolveApproval};

use super::stream::live;
use super::support::*;

fn agent_cx(fx: &Fx) -> Ctx {
    let (actor, principal) = agent(1);
    Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

async fn call(fx: &Fx, name: &str, cx: &Ctx, args: Value) -> Result<Value, ToolError> {
    let tools = wrapt_threads::mcp_tools(fx.deps.clone());
    let tool = tools.iter().find(|t| t.name == name).expect(name);
    (tool.handler)(ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
    .map(|o| o.value)
}

fn code(error: &ToolError) -> ErrorCode {
    error.code
}

#[tokio::test]
async fn the_tools_are_split_into_a_read_and_a_write_toolset() {
    let fx = Fx::new().await;
    let mut seen: Vec<_> = wrapt_threads::mcp_tools(fx.deps.clone())
        .iter()
        .map(|t| (t.toolset, t.name, t.access))
        .collect();
    seen.sort_by_key(|t| (t.0, t.1));
    assert_eq!(
        seen,
        [
            (Toolset::Threads, "threads.get", Access::Read),
            (Toolset::Threads, "threads.get_context", Access::Read),
            (Toolset::Threads, "threads.search", Access::Read),
            (Toolset::ThreadsWrite, "threads.add_context", Access::Write),
            (Toolset::ThreadsWrite, "threads.link_pr", Access::Write),
            (Toolset::ThreadsWrite, "threads.post_message", Access::Write),
            (
                Toolset::ThreadsWrite,
                "threads.request_approval",
                Access::Write
            ),
        ]
    );
    fx.close().await;
}

#[tokio::test]
async fn get_returns_the_own_thread_to_an_agent_and_hides_the_others() {
    let fx = Fx::new().await;
    fx.start("first goal").await;
    fx.start("second goal").await;
    let agent = agent_cx(&fx);
    // No key means "my thread" (TH-1 in the fixture's grant).
    let own = call(&fx, "threads.get", &agent, json!({})).await.unwrap();
    assert_eq!(own["key"], "TH-1");
    assert_eq!(own["goal"], "first goal");
    assert_eq!(own["status"], "provisioning");
    assert_eq!(own["owner_id"], json!(user(1)));
    let same = call(&fx, "threads.get", &agent, json!({"key": "TH-1"}))
        .await
        .unwrap();
    assert_eq!(same["key"], "TH-1");
    // Another thread of the same owner is not found, as if it did not exist.
    let other = call(&fx, "threads.get", &agent, json!({"key": "TH-2"}))
        .await
        .unwrap_err();
    assert_eq!(code(&other), ErrorCode::NotFound);
    let missing = call(&fx, "threads.get", &agent, json!({"key": "TH-99"}))
        .await
        .unwrap_err();
    assert_eq!(code(&missing), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_person_token_sees_what_the_person_sees() {
    let fx = Fx::new().await;
    fx.start("org goal").await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "secret goal", "private": true})),
        )
        .await
        .unwrap();
    let bob = fx.cx(member(2));
    let seen = call(&fx, "threads.get", &bob, json!({"key": "TH-1"}))
        .await
        .unwrap();
    assert_eq!(seen["key"], "TH-1");
    let hidden = call(&fx, "threads.get", &bob, json!({"key": "TH-2"}))
        .await
        .unwrap_err();
    assert_eq!(code(&hidden), ErrorCode::NotFound);
    // A person must name the thread.
    let none = call(&fx, "threads.get", &bob, json!({})).await.unwrap_err();
    assert_eq!(code(&none), ErrorCode::ValidationFailed);
    // The owner sees both through search.
    let found = call(&fx, "threads.search", &fx.cx(member(1)), json!({}))
        .await
        .unwrap();
    assert_eq!(found["items"].as_array().unwrap().len(), 2);
    let found = call(&fx, "threads.search", &bob, json!({})).await.unwrap();
    assert_eq!(found["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn search_matches_title_goal_and_result_and_an_agent_finds_only_itself() {
    let fx = Fx::new().await;
    fx.start("migrate the billing tables").await;
    fx.start("write the quarterly digest").await;
    sqlx::query("UPDATE threads.thread SET result = 'shipped the zebra fix' WHERE number = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let ann = fx.cx(member(1));
    let by_goal = call(&fx, "threads.search", &ann, json!({"q": "billing"}))
        .await
        .unwrap();
    assert_eq!(by_goal["items"][0]["key"], "TH-1");
    assert_eq!(by_goal["items"].as_array().unwrap().len(), 1);
    let by_result = call(&fx, "threads.search", &ann, json!({"q": "zebra"}))
        .await
        .unwrap();
    assert_eq!(by_result["items"][0]["key"], "TH-2");
    let by_wildcard = call(&fx, "threads.search", &ann, json!({"q": "100%"}))
        .await
        .unwrap();
    assert!(by_wildcard["items"].as_array().unwrap().is_empty());
    // The agent of TH-1 finds only TH-1, whatever it asks.
    let agent = agent_cx(&fx);
    let mine = call(&fx, "threads.search", &agent, json!({}))
        .await
        .unwrap();
    let keys: Vec<&str> = mine["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["TH-1"]);
    let digest = call(&fx, "threads.search", &agent, json!({"q": "digest"}))
        .await
        .unwrap();
    assert!(digest["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn get_context_returns_the_binding_context_and_the_refs() {
    let fx = Fx::new().await;
    fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    let t = fx.start("fix the login").await;
    fx.service
        .add_context(
            &fx.cx(member(1)),
            &t.summary.key,
            wrapt_threads_api::AddContext {
                reference: "N-9".into(),
                note: Some("read first".into()),
            },
        )
        .await
        .unwrap();
    let ctx = call(&fx, "threads.get_context", &agent_cx(&fx), json!({}))
        .await
        .unwrap();
    assert_eq!(ctx["key"], "TH-1");
    let md = ctx["context_md"].as_str().unwrap();
    assert!(md.contains("fix the login"), "{md}");
    assert!(md.contains("N-9: Auth notes (read first)"), "{md}");
    assert_eq!(ctx["refs"][0]["ref"], "N-9");
    assert_eq!(ctx["refs"][0]["title"], "Auth notes");
    assert_eq!(ctx["refs"][0]["note"], "read first");
    // The same text the sandbox binding serves.
    let binding = wrapt_threads::sandbox::binding(&fx.deps, "th-1")
        .await
        .unwrap();
    assert_eq!(md, binding.context_md);
}

#[allow(clippy::needless_pass_by_value)]
fn write_args(extra: Value) -> Value {
    let mut base = json!({"idempotency_key": "k-1"});
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    base
}

#[tokio::test]
async fn post_message_appends_an_agent_message_once() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    let agent = agent_cx(&fx);
    let out = call(
        &fx,
        "threads.post_message",
        &agent,
        write_args(json!({"text": "Tests are green."})),
    )
    .await
    .unwrap();
    let seq = out["seq"].as_u64().unwrap();
    let row = sqlx::query(
        "SELECT origin, kind, payload FROM threads.event WHERE seq = $1 AND kind = 'message.agent'",
    )
    .bind(i64::try_from(seq).unwrap())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("origin"), "system");
    let payload: Value = row.get("payload");
    assert_eq!(payload["text"], "Tests are green.");
    assert!(payload["msg_id"].as_str().is_some_and(|m| !m.is_empty()));
    // Published live and announced as an agent message.
    assert!(
        fx.sink
            .outputs()
            .iter()
            .any(|(k, s, e)| k == &key && *s == seq && e["kind"] == "message.agent")
    );
    let posted = fx.events("threads.message.posted").await;
    let payload: Value = posted.last().unwrap().get("payload");
    assert_eq!(payload["role"], "agent");
    assert_eq!(payload["seq"], seq);
    // The same idempotency key answers the same seq and stores nothing new.
    let again = call(
        &fx,
        "threads.post_message",
        &agent,
        write_args(json!({"text": "Tests are green."})),
    )
    .await
    .unwrap();
    assert_eq!(again["seq"], out["seq"]);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.event WHERE kind = 'message.agent'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(count, 1);
    // Another key is another message; empty text is refused.
    let second = call(
        &fx,
        "threads.post_message",
        &agent,
        json!({"idempotency_key": "k-2", "text": "Done."}),
    )
    .await
    .unwrap();
    assert!(second["seq"].as_u64().unwrap() > seq);
    let empty = call(
        &fx,
        "threads.post_message",
        &agent,
        json!({"idempotency_key": "k-3", "text": "  "}),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&empty), ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn a_person_posting_through_the_tool_talks_to_the_agent() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    let out = call(
        &fx,
        "threads.post_message",
        &fx.cx(member(1)),
        write_args(json!({"text": "Please also add a test.", "key": "TH-1"})),
    )
    .await
    .unwrap();
    assert!(out["seq"].as_u64().is_some());
    let kind: String = sqlx::query_scalar("SELECT kind FROM threads.event WHERE seq = $1")
        .bind(i64::try_from(out["seq"].as_u64().unwrap()).unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(kind, "message.user");
    // A stranger of a private thread gets not_found.
    fx.service
        .update(
            &fx.cx(member(1)),
            &key,
            wrapt_threads_api::ThreadPatch {
                private: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let denied = call(
        &fx,
        "threads.post_message",
        &fx.cx(member(2)),
        write_args(json!({"text": "hi", "key": "TH-1"})),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&denied), ErrorCode::NotFound);
}

#[tokio::test]
async fn an_agent_cannot_write_to_another_thread() {
    let fx = Fx::new().await;
    fx.start("first").await;
    fx.start("second").await;
    let agent = agent_cx(&fx);
    for (name, args) in [
        ("threads.post_message", json!({"text": "x", "key": "TH-2"})),
        (
            "threads.link_pr",
            json!({"repo": "acme/app", "number": 1, "url": "https://github.example/p/1", "key": "TH-2"}),
        ),
        ("threads.add_context", json!({"ref": "N-9", "key": "TH-2"})),
        (
            "threads.request_approval",
            json!({"question": "ok?", "key": "TH-2"}),
        ),
    ] {
        let error = call(&fx, name, &agent, write_args(args)).await.unwrap_err();
        assert_eq!(code(&error), ErrorCode::NotFound, "{name}");
    }
    let prs: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.pr_link")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(prs, 0);
    fx.close().await;
}

#[tokio::test]
async fn link_pr_stores_emits_and_tells_the_linker_once() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let task = fx.entity("T", 205, "Fix login", "org", &[], None).await;
    fx.link(t.summary.id.as_uuid(), task, "works_on").await;
    let agent = agent_cx(&fx);
    let args = write_args(json!({
        "repo": "acme/app", "number": 42,
        "url": "https://github.example/acme/app/pull/42", "head_branch": "t-205/fix"
    }));
    let out = call(&fx, "threads.link_pr", &agent, args.clone())
        .await
        .unwrap();
    assert_eq!(out["repo"], "acme/app");
    assert_eq!(out["number"], 42);
    assert_eq!(out["state"], "open");
    let again = call(&fx, "threads.link_pr", &agent, args).await.unwrap();
    assert_eq!(again, out);
    assert_eq!(fx.events("threads.pr.linked").await.len(), 1);
    let calls = fx.linker.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2, vec!["T-205".to_owned()]);
    let bad = call(
        &fx,
        "threads.link_pr",
        &agent,
        write_args(json!({"repo": "acme/other", "number": 1, "url": "https://github.example/p/1"})),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&bad), ErrorCode::ValidationFailed);
    fx.close().await;
}

#[tokio::test]
async fn add_context_attaches_what_the_owner_can_read() {
    let fx = Fx::new().await;
    fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    fx.entity("N", 10, "Owner only", "restricted", &[user(5)], None)
        .await;
    fx.start("work").await;
    let agent = agent_cx(&fx);
    let out = call(
        &fx,
        "threads.add_context",
        &agent,
        write_args(json!({"ref": "N-9", "note": "see this"})),
    )
    .await
    .unwrap();
    assert_eq!(out["ref"], "N-9");
    assert_eq!(out["title"], "Auth notes");
    assert_eq!(out["note"], "see this");
    let listed = fx.service.context(&fx.cx(member(1)), "TH-1").await.unwrap();
    assert_eq!(listed.len(), 1);
    // The agent reaches nothing its owner cannot read.
    let hidden = call(
        &fx,
        "threads.add_context",
        &agent,
        write_args(json!({"ref": "N-10"})),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&hidden), ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn request_approval_returns_the_decision_made_within_the_wait() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    let agent = agent_cx(&fx);
    let service = fx.service.clone();
    let ann = fx.cx(member(1));
    let decider = {
        let pool = fx.test.admin().clone();
        let key = key.clone();
        tokio::spawn(async move {
            // Wait for the approval to exist, then decide it as Ann.
            for _ in 0..100 {
                let id: Option<uuid::Uuid> = sqlx::query_scalar(
                    "SELECT id FROM threads.approval WHERE status = 'pending' LIMIT 1",
                )
                .fetch_optional(&pool)
                .await
                .unwrap();
                if let Some(id) = id {
                    service
                        .resolve_approval(
                            &ann,
                            &key,
                            id,
                            ResolveApproval {
                                decision: ApprovalDecision::AllowOnce,
                                message: Some("go ahead".to_owned()),
                            },
                        )
                        .await
                        .unwrap();
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            panic!("no approval appeared");
        })
    };
    let out = call(
        &fx,
        "threads.request_approval",
        &agent,
        write_args(json!({"question": "Drop the old column?", "wait_seconds": 20})),
    )
    .await
    .unwrap();
    decider.await.unwrap();
    assert_eq!(out["status"], "resolved");
    assert_eq!(out["decision"], "allow_once");
    assert_eq!(out["message"], "go ahead");
    // The request is on the record: a question approval, an event for the Inbox and a chat
    // card that the screens render like any approval.
    let row = sqlx::query("SELECT kind, request FROM threads.approval WHERE id = $1::uuid")
        .bind(out["approval_id"].as_str().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("kind"), "question");
    let request: Value = row.get("request");
    assert_eq!(request["question"], "Drop the old column?");
    assert_eq!(fx.events("threads.approval.requested").await.len(), 1);
    let cards: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.event WHERE kind = 'approval.requested' AND payload->>'approval_id' = $1",
    )
    .bind(out["approval_id"].as_str().unwrap())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(cards, 1);
}

#[tokio::test]
async fn request_approval_answers_pending_after_the_wait_and_a_retry_finds_the_same_one() {
    let fx = Fx::new().await;
    live(&fx).await;
    let agent = agent_cx(&fx);
    let args = write_args(json!({"question": "Deploy to staging?", "wait_seconds": 1}));
    let first = call(&fx, "threads.request_approval", &agent, args.clone())
        .await
        .unwrap();
    assert_eq!(first["status"], "pending");
    assert!(first.get("decision").is_none());
    // The same idempotency key is the same approval, still pending.
    let again = call(&fx, "threads.request_approval", &agent, args)
        .await
        .unwrap();
    assert_eq!(again["approval_id"], first["approval_id"]);
    assert_eq!(fx.events("threads.approval.requested").await.len(), 1);
    // A zero wait returns at once.
    let quick = call(
        &fx,
        "threads.request_approval",
        &agent,
        json!({"idempotency_key": "k-9", "question": "Merge?", "wait_seconds": 0}),
    )
    .await
    .unwrap();
    assert_eq!(quick["status"], "pending");
    assert_ne!(quick["approval_id"], first["approval_id"]);
    // Once decided, a retry of the first call returns the decision.
    let id: uuid::Uuid = first["approval_id"].as_str().unwrap().parse().unwrap();
    fx.service
        .resolve_approval(
            &fx.cx(member(1)),
            "TH-1",
            id,
            ResolveApproval {
                decision: ApprovalDecision::Deny,
                message: None,
            },
        )
        .await
        .unwrap();
    let decided = call(
        &fx,
        "threads.request_approval",
        &agent,
        write_args(json!({"question": "Deploy to staging?", "wait_seconds": 0})),
    )
    .await
    .unwrap();
    assert_eq!(decided["status"], "resolved");
    assert_eq!(decided["decision"], "deny");
}

#[tokio::test]
async fn request_approval_is_for_the_agent_and_needs_a_running_thread() {
    let fx = Fx::new().await;
    // A suspended thread has nobody to answer for.
    fx.start("work").await;
    sqlx::query("UPDATE threads.thread SET status = 'suspended'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let agent = agent_cx(&fx);
    let early = call(
        &fx,
        "threads.request_approval",
        &agent,
        write_args(json!({"question": "ok?", "wait_seconds": 0})),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&early), ErrorCode::Conflict);
    // A person's token has no use for it.
    let person = call(
        &fx,
        "threads.request_approval",
        &fx.cx(member(1)),
        write_args(json!({"question": "ok?", "key": "TH-1", "wait_seconds": 0})),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&person), ErrorCode::Forbidden);
}

#[tokio::test]
async fn a_viewer_member_cannot_write_through_the_tools() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    fx.service
        .add_member(
            &fx.cx(member(1)),
            &t.summary.key,
            wrapt_threads_api::AddMember {
                user_id: user(4),
                role: MemberRole::Viewer,
            },
        )
        .await
        .unwrap();
    let error = call(
        &fx,
        "threads.link_pr",
        &fx.cx(member(4)),
        write_args(json!({"repo": "acme/app", "number": 1, "url": "https://github.example/p/1", "key": "TH-1"})),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&error), ErrorCode::Forbidden);
    fx.close().await;
}

#[tokio::test]
async fn a_question_from_the_agent_is_a_new_version_of_the_thread() {
    // The thread's pending count and pill derive from its approvals (TC2), so the question's
    // event carries a new version of the thread; realtime skips one at the version a client
    // already holds.
    let fx = Fx::new().await;
    live(&fx).await;
    let version = || async {
        sqlx::query_scalar::<_, i64>("SELECT version FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
    };
    let before = version().await;
    call(
        &fx,
        "threads.request_approval",
        &agent_cx(&fx),
        write_args(json!({"question": "Deploy to staging?", "wait_seconds": 0})),
    )
    .await
    .unwrap();
    let events = fx.events("threads.approval.requested").await;
    assert_eq!(events.len(), 1);
    let requested = events[0]
        .get::<Option<i64>, _>("subject_version")
        .expect("a thread event carries the thread's version");
    assert!(requested > before, "{requested} > {before}");
    assert_eq!(version().await, requested);
}
