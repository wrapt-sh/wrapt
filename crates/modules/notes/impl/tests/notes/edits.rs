//! Direct edits (plan D13, WK2a H2): `:edit` by a person and by an agent, attribution, the
//! "before" version, read-your-writes, idempotency, the rate limit, policies, the proposal gate
//! seam, error mapping, uncertain commits and the queued path.

#![allow(
    clippy::semicolon_if_nothing_returned,
    clippy::unwrap_used,
    clippy::expect_used
)]

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::PolicyMode;
use wrapt_notes::collab::{
    Caller, CollabConfig, CollabHooks, CommitFault, CommitSite, DocOps, DocRequest, OpError,
};
use wrapt_notes_api::{
    AgentPolicy, ContentFormat, EditMode, EditOp, EditRequest, EditStatus, Note, NotePatch,
    NotesError, NotesService, SpaceRole,
};

use crate::support::collab::{Client, Collab, fast};
use crate::support::{ADMIN, Fx, user};

const MAYA: u128 = 2;
const TOM: u128 = 3;

fn request(ops: Vec<EditOp>) -> EditRequest {
    EditRequest {
        ops,
        mode: EditMode::Auto,
        base_version: None,
        reason: None,
        confidence: None,
        idempotency_key: None,
    }
}

fn replace(old: &str, new: &str) -> EditOp {
    EditOp::StrReplace {
        old: old.to_owned(),
        new: new.to_owned(),
    }
}

fn keyed(ops: Vec<EditOp>, key: &str) -> EditRequest {
    EditRequest {
        idempotency_key: Some(key.to_owned()),
        ..request(ops)
    }
}

struct World {
    fx: Fx,
    collab: Collab,
    service: Arc<dyn NotesService>,
    page: Note,
}

impl World {
    async fn new() -> Self {
        Self::with(fast()).await
    }

    async fn with(config: CollabConfig) -> Self {
        let fx = Fx::new().await;
        let space = fx.workspace("Product").await;
        let page = fx
            .page_with(MAYA, &space, "Plan", "# One\n\nalpha\n\n## Sub\n\nbeta")
            .await;
        let collab = Collab::leader(&fx.deps, config).await;
        let service =
            wrapt_notes::service_with_ops(fx.deps.clone(), DocOps::with_runtime(collab.rt.clone()));
        Self {
            fx,
            collab,
            service,
            page,
        }
    }

    fn note(&self) -> Uuid {
        self.page.id.as_uuid()
    }

    fn key(&self) -> &str {
        &self.page.key
    }

    async fn body(&self, by: u128) -> (String, i64) {
        let cx = self.fx.cx_of(by).await;
        let content = self
            .service
            .content(&cx, self.key(), ContentFormat::Markdown)
            .await
            .unwrap();
        (
            content.body.as_str().unwrap().to_owned(),
            content.doc_version,
        )
    }

    fn agent(&self, source: &str) -> wrapt_core::Ctx {
        self.fx.agent_cx_as(MAYA, source, PolicyMode::Direct, None)
    }

    async fn rows(&self, sql: &'static str) -> Vec<Value> {
        let rows: Vec<(Value,)> = sqlx::query_as(sql)
            .bind(self.note())
            .fetch_all(self.fx.test.admin())
            .await
            .unwrap();
        rows.into_iter().map(|(v,)| v).collect()
    }

    async fn agent_edits(&self) -> Vec<Value> {
        self.rows(
            "SELECT to_jsonb(e) FROM notes.agent_edit e WHERE note_id = $1 ORDER BY created_at, id",
        )
        .await
    }

    async fn updates(&self) -> Vec<Value> {
        self.rows(
            "SELECT to_jsonb(u) - 'update' FROM notes.doc_update u WHERE note_id = $1 ORDER BY seq",
        )
        .await
    }

    async fn versions(&self) -> Vec<Value> {
        self.rows("SELECT to_jsonb(v) - 'state' FROM notes.version v WHERE note_id = $1 ORDER BY created_at, id")
            .await
    }

    async fn stop(mut self) {
        self.collab.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_edits_directly_as_themselves_and_leaves_no_agent_record() {
    let w = World::new().await;
    let cx = w.fx.cx_of(TOM).await;
    let before = w.updates().await.len();
    let outcome = w
        .service
        .edit(&cx, w.key(), request(vec![replace("alpha", "gamma")]))
        .await
        .unwrap();
    assert_eq!(outcome.status, EditStatus::Applied);
    assert_eq!(outcome.agent_edit_id, None);
    assert_eq!(outcome.summary.unwrap().changed, 1);
    let (body, version) = w.body(MAYA).await;
    assert!(body.contains("gamma") && !body.contains("alpha"), "{body}");
    assert!(version >= outcome.doc_version.unwrap());

    assert!(w.agent_edits().await.is_empty());
    let updates = w.updates().await;
    assert_eq!(updates.len(), before + 1);
    let last = updates.last().unwrap();
    assert_eq!(last["actor_ids"], json!([user(TOM).as_uuid()]));
    assert_eq!(last["agent_edit_id"], Value::Null);
    let events = w.fx.events_of("notes.note.edited").await;
    let event = events.last().unwrap();
    assert_eq!(event["actor"]["type"], "user");
    assert_eq!(event["actor"]["user_id"], json!(user(TOM).as_uuid()));
    assert_eq!(
        event["payload"]["authors"][0]["user_id"],
        json!(user(TOM).as_uuid())
    );
    assert_eq!(event["payload"]["authors"][0]["agent"], Value::Null);
    assert!(
        w.versions().await.is_empty(),
        "people get no before-version"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_editor_or_above_may_edit() {
    let w = World::new().await;
    let restricted = w.fx.restricted(MAYA, "Private-ish").await;
    w.fx.member(&restricted, MAYA, TOM, SpaceRole::Commenter)
        .await;
    let page =
        w.fx.page_with(MAYA, &restricted, "Notes", "# H\n\ntext")
            .await;
    let cx = w.fx.cx_of(TOM).await;
    assert_eq!(
        w.service
            .edit(&cx, &page.key, request(vec![replace("text", "x")]))
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    // A user with no role at all cannot even tell the page exists.
    let other = w.fx.cx_of(4).await;
    assert_eq!(
        w.service
            .edit(&other, &page.key, request(vec![replace("text", "x")]))
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_direct_edit_is_attributed_to_the_agent_for_its_user() {
    let w = World::new().await;
    let cx = w.agent("TH-7");
    let outcome = w
        .service
        .edit(
            &cx,
            w.key(),
            EditRequest {
                reason: Some("tidy".into()),
                ..keyed(vec![replace("beta", "delta")], "k-1")
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.status, EditStatus::Applied);
    let edit_id = outcome.agent_edit_id.expect("a revert token");
    let (body, version) = w.body(MAYA).await;
    assert!(body.contains("delta"), "{body}");
    assert!(version >= outcome.doc_version.unwrap(), "read your writes");

    let last = w.updates().await.pop().unwrap();
    assert_eq!(last["actor_ids"], json!([user(MAYA).as_uuid()]));
    assert_eq!(last["agent_edit_id"], json!(edit_id));
    let records = w.agent_edits().await;
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["id"], json!(edit_id));
    assert_eq!(record["source_ref"], "TH-7");
    assert_eq!(record["idempotency_key"], "k-1");
    assert_eq!(record["actor"]["type"], "agent");
    assert_eq!(record["actor"]["user_id"], json!(user(MAYA).as_uuid()));
    assert_eq!(record["summary"]["changed"], 1);
    assert_eq!(record["summary"]["reason"], "tidy");
    assert_eq!(record["doc_seq_after"], json!(outcome.doc_version.unwrap()));
    assert!(record["before"].as_array().is_some_and(|b| !b.is_empty()));

    let events = w.fx.events_of("notes.note.edited").await;
    let event = events.last().unwrap();
    assert_eq!(event["actor"]["type"], "agent");
    assert_eq!(event["payload"]["agent_edit_id"], json!(edit_id));
    assert_eq!(
        event["payload"]["doc_version"],
        json!(outcome.doc_version.unwrap())
    );
    let authors = event["payload"]["authors"].as_array().unwrap();
    assert!(
        authors
            .iter()
            .any(|a| a["agent"] == "TH-7" && a["user_id"] == json!(user(MAYA).as_uuid()))
    );

    let note = w
        .service
        .get(&w.fx.cx_of(TOM).await, w.key())
        .await
        .unwrap();
    assert_eq!(note.updated_by.user_id, user(MAYA));
    assert!(note.updated_by.via.user_id() == user(MAYA));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_before_version_is_written_once_per_source_and_ten_minutes() {
    let w = World::new().await;
    let a = w.agent("TH-7");
    let edit = |n: u32| {
        keyed(
            vec![replace(if n == 0 { "alpha" } else { "alpha0" }, "alpha0")],
            &format!("v-{n}"),
        )
    };
    w.service.edit(&a, w.key(), edit(0)).await.unwrap();
    assert_eq!(w.versions().await.len(), 1);
    let first = w.versions().await.remove(0);
    assert_eq!(first["kind"], "agent_before");
    assert_eq!(first["created_by"], json!(user(MAYA).as_uuid()));
    // The same source, soon after: no second version.
    w.service
        .edit(&a, w.key(), keyed(vec![replace("beta", "beta1")], "v-1"))
        .await
        .unwrap();
    assert_eq!(w.versions().await.len(), 1);
    // Another source gets its own.
    let b = w.agent("TH-8");
    w.service
        .edit(&b, w.key(), keyed(vec![replace("beta1", "beta2")], "v-2"))
        .await
        .unwrap();
    assert_eq!(w.versions().await.len(), 2);
    // Eleven minutes later the first source is due again.
    w.fx.clock.advance(jiff::SignedDuration::from_secs(11 * 60));
    w.service
        .edit(&a, w.key(), keyed(vec![replace("beta2", "beta3")], "v-3"))
        .await
        .unwrap();
    assert_eq!(w.versions().await.len(), 3);
    assert_eq!(w.fx.events_of("notes.version.created").await.len(), 3);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connected_client_sees_the_change_and_a_synthetic_agent_cursor_for_three_seconds() {
    use wrapt_notes::collab::{SessionOut, SyncOut};
    let w = World::new().await;
    let mut client = Client::new(w.note(), user(TOM).as_uuid());
    client.join(w.collab.registry(), true, false).await;
    client.pump();
    let cx = w.agent("TH-7");
    w.service
        .edit(&cx, w.key(), keyed(vec![replace("alpha", "omega")], "c-1"))
        .await
        .unwrap();
    let mut update = false;
    let mut shown = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut gone = false;
    while tokio::time::Instant::now() < deadline && !gone {
        while let Ok(message) = client.rx.try_recv() {
            match message {
                SessionOut::Sync {
                    message: SyncOut::Update(_),
                    ..
                } => update = true,
                SessionOut::Awareness { entries, .. } => {
                    for entry in entries {
                        if entry.json == "null" {
                            gone = true;
                        } else {
                            shown = Some(serde_json::from_str::<Value>(&entry.json).unwrap());
                        }
                    }
                }
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(update, "the update reaches the client");
    let shown = shown.expect("the synthetic entry is shown");
    assert_eq!(shown["user"]["id"], json!(user(MAYA).as_uuid()));
    assert_eq!(shown["user"]["agent"]["ref"], "TH-7");
    assert!(shown["user"]["name"].as_str().unwrap().contains("TH-7"));
    assert!(gone, "the entry is removed after about three seconds");
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_with_the_same_key_returns_the_first_outcome_without_a_second_change() {
    let w = World::new().await;
    let cx = w.agent("TH-7");
    let first = w
        .service
        .edit(&cx, w.key(), keyed(vec![replace("alpha", "beta2")], "same"))
        .await
        .unwrap();
    let updates = w.updates().await.len();
    let (body, _) = w.body(MAYA).await;
    let second = w
        .service
        .edit(&cx, w.key(), keyed(vec![replace("alpha", "beta2")], "same"))
        .await
        .unwrap();
    assert_eq!(second, first);
    assert_eq!(w.updates().await.len(), updates);
    assert_eq!(w.agent_edits().await.len(), 1);
    assert_eq!(w.body(MAYA).await.0, body);
    // Another source may use the same key.
    let other = w.agent("TH-8");
    let third = w
        .service
        .edit(&other, w.key(), keyed(vec![replace("beta2", "x")], "same"))
        .await
        .unwrap();
    assert_ne!(third.agent_edit_id, first.agent_edit_id);
    w.stop().await;
}

/// `n` operations that walk the word `alpha` through `alpha1`, `alpha2`, ... from step `start`.
fn chain(start: usize, n: usize) -> Vec<EditOp> {
    let word = |i: usize| {
        if i == 0 {
            "alpha".to_owned()
        } else {
            format!("alpha{i}")
        }
    };
    (start..start + n)
        .map(|i| replace(&word(i), &word(i + 1)))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rate_limit_counts_operations_not_calls() {
    let w = World::new().await;
    let cx = w.agent("TH-7");
    w.service
        .edit(&cx, w.key(), keyed(chain(0, 20), "c-1"))
        .await
        .unwrap();
    // 20 recorded + 11 would be 31.
    let refused = w
        .service
        .edit(&cx, w.key(), keyed(chain(20, 11), "c-2"))
        .await
        .unwrap_err();
    assert_eq!(refused, NotesError::RateLimited);
    // 20 + 10 is the budget.
    w.service
        .edit(&cx, w.key(), keyed(chain(20, 10), "c-3"))
        .await
        .unwrap();
    assert_eq!(w.agent_edits().await.len(), 2);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_calls_on_different_pages_share_one_budget() {
    let w = World::new().await;
    let other_space = w.fx.workspace("Elsewhere").await;
    let other =
        w.fx.page_with(MAYA, &other_space, "Other plan", "alpha")
            .await;
    let cx = w.agent("TH-7");
    let (a, b) = tokio::join!(
        w.service.edit(&cx, w.key(), keyed(chain(0, 16), "p-1")),
        w.service.edit(&cx, &other.key, keyed(chain(0, 16), "p-2")),
    );
    let refused = [a, b]
        .into_iter()
        .filter(|r| matches!(r, Err(NotesError::RateLimited)))
        .count();
    assert_eq!(refused, 1, "exactly one of the two 16-operation calls fits");
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gated_call_over_the_budget_is_refused_before_the_gate() {
    let w = World::new().await;
    let cx = w.agent("TH-7");
    w.service
        .edit(&cx, w.key(), keyed(chain(0, 20), "g-1"))
        .await
        .unwrap();
    w.service
        .edit(&cx, w.key(), keyed(chain(20, 10), "g-2"))
        .await
        .unwrap();
    let gated = w.fx.agent_cx_as(MAYA, "TH-7", PolicyMode::Review, None);
    let refused = w
        .service
        .edit(&gated, w.key(), keyed(chain(30, 1), "g-3"))
        .await
        .unwrap_err();
    assert_eq!(refused, NotesError::RateLimited);
    assert!(w.fx.gate.drafts.lock().unwrap().is_empty());
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_source_is_limited_to_thirty_operations_a_minute() {
    let w = World::new().await;
    let cx = w.agent("TH-7");
    for i in 0..30 {
        let (old, new) = if i % 2 == 0 {
            ("alpha", "alpha!")
        } else {
            ("alpha!", "alpha")
        };
        w.service
            .edit(
                &cx,
                w.key(),
                keyed(vec![replace(old, new)], &format!("r-{i}")),
            )
            .await
            .unwrap();
    }
    let refused = w
        .service
        .edit(&cx, w.key(), keyed(vec![replace("alpha", "zzz")], "r-31"))
        .await
        .unwrap_err();
    assert_eq!(refused, NotesError::RateLimited);
    // A replay of a recorded call is not an operation.
    w.service
        .edit(&cx, w.key(), keyed(vec![replace("alpha", "alpha!")], "r-0"))
        .await
        .unwrap();
    // Another source is not affected; a minute later this one is free again.
    let other = w.agent("TH-8");
    w.service
        .edit(
            &other,
            w.key(),
            keyed(vec![replace("alpha", "other")], "o-1"),
        )
        .await
        .unwrap();
    w.fx.clock.advance(jiff::SignedDuration::from_secs(61));
    w.service
        .edit(&cx, w.key(), keyed(vec![replace("other", "again")], "r-32"))
        .await
        .unwrap();
    w.stop().await;
}

async fn set_policy(w: &World, policy: Option<AgentPolicy>) {
    let cx = w.fx.cx_of(ADMIN).await;
    w.service
        .update(
            &cx,
            w.key(),
            NotePatch {
                agent_policy: Some(policy),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_page_and_a_deny_policy_are_forbidden_with_their_reason() {
    let w = World::new().await;
    set_policy(&w, Some(AgentPolicy::ReadOnly)).await;
    let cx = w.agent("TH-7");
    let error = w
        .service
        .edit(&cx, w.key(), keyed(vec![replace("alpha", "x")], "p-1"))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        NotesError::Denied("the page's agent policy is read_only".into())
    );
    // People are not bound by an agent policy.
    w.service
        .edit(
            &w.fx.cx_of(MAYA).await,
            w.key(),
            request(vec![replace("alpha", "x")]),
        )
        .await
        .unwrap();
    set_policy(&w, None).await;
    let denied = w.fx.agent_cx_as(MAYA, "TH-7", PolicyMode::Deny, None);
    let error = w
        .service
        .edit(&denied, w.key(), keyed(vec![replace("beta", "x")], "p-2"))
        .await
        .unwrap_err();
    assert!(matches!(error, NotesError::Denied(_)), "{error:?}");
    assert!(w.fx.gate.drafts.lock().unwrap().is_empty());
    // The user's role still bounds the agent: a commenter's agent cannot write.
    let restricted = w.fx.restricted(MAYA, "Docs").await;
    w.fx.member(&restricted, MAYA, TOM, SpaceRole::Commenter)
        .await;
    let page =
        w.fx.page_with(MAYA, &restricted, "Spec", "# H\n\ntext")
            .await;
    let agent =
        w.fx.agent_cx_resolved(TOM, "TH-9", PolicyMode::Direct)
            .await;
    assert_eq!(
        w.service
            .edit(&agent, &page.key, keyed(vec![replace("text", "x")], "p-3"))
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_back_edit_reaches_the_gate_with_the_review_request_and_never_applies_directly() {
    let w = World::new().await;
    let body_before = w.body(MAYA).await.0;
    // A review page.
    set_policy(&w, Some(AgentPolicy::Review)).await;
    let cx = w.agent("TH-7");
    let outcome = w
        .service
        .edit(
            &cx,
            w.key(),
            EditRequest {
                confidence: Some(0.8),
                reason: Some("because".into()),
                base_version: Some(3),
                ..keyed(vec![replace("alpha", "x")], "g-1")
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.status, EditStatus::Proposed);
    assert_eq!(outcome.proposal.as_deref(), Some("PC-1"));
    {
        let drafts = w.fx.gate.drafts.lock().unwrap();
        let draft = &drafts[0];
        assert_eq!(draft.kind, "notes.edit");
        assert_eq!(draft.target_ref.as_ref().unwrap().to_string(), w.key());
        assert_eq!(draft.idempotency_key, "g-1");
        assert_eq!(draft.confidence, Some(0.8));
        assert!(!draft.review_required);
        assert_eq!(draft.payload["base_version"], 3);
        assert_eq!(draft.payload["reason"], "because");
        assert_eq!(draft.payload["ops"][0]["op"], "str_replace");
    }
    // `mode = propose` on a direct page asks the gate for review itself.
    set_policy(&w, Some(AgentPolicy::Direct)).await;
    w.service
        .edit(
            &cx,
            w.key(),
            EditRequest {
                mode: EditMode::Propose,
                ..keyed(vec![replace("alpha", "x")], "g-2")
            },
        )
        .await
        .unwrap();
    assert!(w.fx.gate.drafts.lock().unwrap()[1].review_required);
    // An agent whose own write policy is `review` is gated too.
    let reviewer = w.fx.agent_cx_as(MAYA, "TH-7", PolicyMode::Review, None);
    w.service
        .edit(
            &reviewer,
            w.key(),
            keyed(vec![replace("alpha", "x")], "g-3"),
        )
        .await
        .unwrap();
    assert_eq!(w.fx.gate.drafts.lock().unwrap().len(), 3);
    assert_eq!(w.body(MAYA).await.0, body_before, "nothing was applied");
    assert!(w.agent_edits().await.is_empty());

    // The gate's other answers.
    set_policy(&w, Some(AgentPolicy::Review)).await;
    *w.fx.gate.answer.lock().unwrap() = Some(Ok(wrapt_shell_api::GateOutcome::Denied));
    assert!(matches!(
        w.service
            .edit(&cx, w.key(), keyed(vec![replace("alpha", "x")], "g-4"))
            .await,
        Err(NotesError::Denied(_))
    ));
    *w.fx.gate.answer.lock().unwrap() = Some(Err(wrapt_shell_api::ShellError::Invalid(
        "unregistered proposal kind".into(),
    )));
    assert_eq!(
        w.service
            .edit(&cx, w.key(), keyed(vec![replace("alpha", "x")], "g-5"))
            .await
            .unwrap_err(),
        NotesError::Unavailable
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gated_payload_over_64_kb_is_refused_before_the_gate() {
    let w = World::new().await;
    set_policy(&w, Some(AgentPolicy::Review)).await;
    let big = "x".repeat(70 * 1024);
    let cx = w.agent("TH-7");
    let error = w
        .service
        .edit(
            &cx,
            w.key(),
            keyed(vec![EditOp::Append { markdown: big }], "big"),
        )
        .await
        .unwrap_err();
    let NotesError::Invalid(errors) = error else {
        panic!("{error:?}");
    };
    assert_eq!(errors[0].code, "too_large");
    assert!(w.fx.gate.drafts.lock().unwrap().is_empty());
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operation_problems_carry_their_details_and_conflicts_are_conflicts() {
    let w = World::new().await;
    let cx = w.fx.cx_of(MAYA).await;
    let error = w
        .service
        .edit(&cx, w.key(), request(vec![replace("alfa", "x")]))
        .await
        .unwrap_err();
    let NotesError::Ops(problems) = error else {
        panic!("{error:?}");
    };
    assert_eq!(problems[0].index, 0);
    assert_eq!(problems[0].code, "not_found");
    assert!(
        problems[0]
            .closest
            .as_deref()
            .is_some_and(|c| c.contains("alpha"))
    );
    // A later operation's failure rejects the whole call and names its index.
    let error = w
        .service
        .edit(
            &cx,
            w.key(),
            request(vec![
                replace("alpha", "kept?"),
                EditOp::Insert {
                    after_block: Some("nonexistent".into()),
                    section: None,
                    markdown: "x".into(),
                },
            ]),
        )
        .await
        .unwrap_err();
    let NotesError::Ops(problems) = error else {
        panic!("{error:?}");
    };
    assert_eq!(problems[0].index, 1);
    assert!(!w.body(MAYA).await.0.contains("kept?"), "atomic");
    // Ambiguity lists every occurrence.
    w.service
        .edit(
            &cx,
            w.key(),
            request(vec![EditOp::Append {
                markdown: "twice twice".into(),
            }]),
        )
        .await
        .unwrap();
    let error = w
        .service
        .edit(&cx, w.key(), request(vec![replace("twice", "once")]))
        .await
        .unwrap_err();
    let NotesError::Ops(problems) = error else {
        panic!("{error:?}");
    };
    assert_eq!(problems[0].code, "ambiguous");
    assert!(!problems[0].occurrences.is_empty());
    // Too many operations, an empty call and a missing replace_all base are validation errors.
    for bad in [
        request(vec![]),
        request((0..21).map(|_| replace("a", "b")).collect()),
        request(vec![EditOp::ReplaceAll {
            markdown: "x".into(),
        }]),
    ] {
        assert!(matches!(
            w.service.edit(&cx, w.key(), bad).await.unwrap_err(),
            NotesError::Invalid(_)
        ));
    }
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replace_all_is_a_conflict_while_people_are_editing() {
    let w = World::new().await;
    let (_, base) = w.body(MAYA).await;
    let cx = w.fx.cx_of(MAYA).await;
    let mut client = Client::new(w.note(), user(TOM).as_uuid());
    client.join(w.collab.registry(), true, false).await;
    // A person's change was applied just now.
    client.insert(0, "x").await;
    let error = w
        .service
        .edit(
            &cx,
            w.key(),
            EditRequest {
                base_version: Some(base),
                ..request(vec![EditOp::ReplaceAll {
                    markdown: "# One\n\nalpha\n\n## Sub\n\nreplaced".into(),
                }])
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, NotesError::Conflict(_)), "{error:?}");
    w.stop().await;
}

/// Fails the commit of operations on demand.
struct Faults(Mutex<CommitFault>);

#[async_trait]
impl CollabHooks for Faults {
    fn commit_fault(&self, site: CommitSite, _note: Uuid) -> CommitFault {
        if site == CommitSite::Operation {
            std::mem::take(&mut *self.0.lock().unwrap())
        } else {
            CommitFault::None
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_uncertain_commit_answers_unavailable_retires_the_actor_and_a_retry_returns_the_record()
{
    let faults = Arc::new(Faults(Mutex::new(CommitFault::None)));
    let mut config = fast();
    let hooks: Arc<dyn CollabHooks> = faults.clone();
    config.hooks = Some(hooks);
    let w = World::with(config).await;
    let mut client = Client::new(w.note(), user(TOM).as_uuid());
    client.join(w.collab.registry(), true, false).await;
    let cx = w.agent("TH-7");
    let call = keyed(vec![replace("alpha", "committed")], "u-1");

    *faults.0.lock().unwrap() = CommitFault::FailAfterCommit;
    let error = w
        .service
        .edit(&cx, w.key(), call.clone())
        .await
        .unwrap_err();
    assert_eq!(error, NotesError::Unavailable);
    // The change did commit, and the actor retired: its sockets were closed with 1013.
    assert_eq!(w.agent_edits().await.len(), 1);
    crate::support::collab::eventually_async(Duration::from_secs(5), || {
        client.pump();
        let closed = client.socket_closes.contains(&1013);
        async move { closed }
    })
    .await;
    // The retry finds the record: no second change.
    let updates = w.updates().await.len();
    let outcome = w.service.edit(&cx, w.key(), call).await.unwrap();
    assert_eq!(outcome.status, EditStatus::Applied);
    assert_eq!(
        outcome.agent_edit_id.unwrap().to_string(),
        w.agent_edits().await[0]["id"].as_str().unwrap()
    );
    assert_eq!(w.updates().await.len(), updates);
    assert!(w.body(MAYA).await.0.contains("committed"));
    w.stop().await;
}

fn agent_caller(fx: &Fx, mode: PolicyMode, scopes: Option<&[&str]>) -> Caller {
    let (actor, principal) = crate::support::agent_as(MAYA, "TH-7", mode, scopes);
    let _ = fx;
    Caller::new(actor, principal)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_operations_of_an_agent_run_with_its_principal() {
    let w = World::new().await;
    // A process with no runtime: the call travels through the request queue to the leader.
    let queued = DocOps::queue_only(
        w.fx.test.db().clone(),
        w.fx.deps.clock.clone(),
        Duration::from_secs(5),
    );
    let edit = |old: &str, new: &str, key: &str| DocRequest::ApplyOps {
        ops: vec![wrapt_doc_format::Op::StrReplace {
            old: old.into(),
            new: new.into(),
        }],
        base_version: None,
        idempotency_key: Some(key.into()),
        reason: None,
    };
    // Scopes bound the agent: a read-only token cannot write.
    let read_only = agent_caller(&w.fx, PolicyMode::Direct, Some(&["notes:read"]));
    assert_eq!(
        queued
            .call(w.note(), edit("alpha", "q", "q-0"), &read_only)
            .await
            .unwrap_err(),
        OpError::Forbidden
    );
    // Its write policy holds at the leader too.
    let review = agent_caller(&w.fx, PolicyMode::Review, None);
    assert!(matches!(
        queued
            .call(w.note(), edit("alpha", "q", "q-1"), &review)
            .await
            .unwrap_err(),
        OpError::Refused { .. }
    ));
    let deny = agent_caller(&w.fx, PolicyMode::Deny, None);
    assert_eq!(
        queued
            .call(w.note(), edit("alpha", "q", "q-2"), &deny)
            .await
            .unwrap_err(),
        OpError::Forbidden
    );
    // A direct agent writes, attributed to its source, and `render_live` works for it.
    let direct = agent_caller(&w.fx, PolicyMode::Direct, None);
    let value = queued
        .call(w.note(), edit("alpha", "queued", "q-3"), &direct)
        .await
        .unwrap();
    assert!(value["agent_edit_id"].is_string());
    assert_eq!(w.agent_edits().await[0]["source_ref"], "TH-7");
    let (_, markdown) = queued.render_live(w.note(), &direct).await.unwrap();
    assert!(markdown.contains("queued"));
    // The service of a non-leader process does the same.
    let service = wrapt_notes::service(w.fx.deps.clone());
    let cx = w.agent("TH-7");
    let outcome = service
        .edit(&cx, w.key(), keyed(vec![replace("queued", "again")], "q-4"))
        .await
        .unwrap();
    assert_eq!(outcome.status, EditStatus::Applied);
    assert!(w.body(MAYA).await.0.contains("again"));
    w.stop().await;
}

// ------------------------------------------------------------------------------- revert (H4)

impl World {
    /// The agent `TH-7` of `user(MAYA)` edits `old` to `new`; the record's id.
    async fn agent_edit(&self, ops: Vec<EditOp>, key: &str) -> Uuid {
        let outcome = self
            .service
            .edit(&self.agent("TH-7"), self.key(), keyed(ops, key))
            .await
            .unwrap();
        outcome.agent_edit_id.expect("a revert token")
    }

    async fn person_edit(&self, by: u128, old: &str, new: &str) {
        let cx = self.fx.cx_of(by).await;
        self.service
            .edit(&cx, self.key(), request(vec![replace(old, new)]))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revert_restores_the_page_and_records_the_reverter() {
    let w = World::new().await;
    let (original, _) = w.body(MAYA).await;
    let edit = w.agent_edit(vec![replace("alpha", "gamma")], "r-1").await;
    assert_ne!(w.body(MAYA).await.0, original);

    let tom = w.fx.cx_of(TOM).await;
    let outcome = w.service.revert_edit(&tom, w.key(), edit).await.unwrap();
    assert_eq!(outcome.reverted, 1);
    assert!(outcome.conflicts.is_empty(), "{:?}", outcome.conflicts);
    assert_eq!(w.body(MAYA).await.0, original);

    let record = &w.agent_edits().await[0];
    assert!(!record["reverted_at"].is_null());
    assert_eq!(record["reverted_by"], json!(user(TOM).as_uuid()));
    let last = w.updates().await.pop().unwrap();
    assert_eq!(last["actor_ids"], json!([user(TOM).as_uuid()]));

    let events = w.fx.events_of("notes.edit.reverted").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["actor"]["user_id"], json!(user(TOM).as_uuid()));
    assert_eq!(events[0]["payload"]["agent_edit_id"], json!(edit));
    wrapt_testkit::events::drain(&w.fx.events, w.fx.test.db())
        .await
        .unwrap();
    let activity: Vec<(String, uuid::Uuid)> = sqlx::query_as(
        "SELECT kind, actor_user_id FROM events.activity WHERE subject_id = $1 AND kind = 'edit_reverted'",
    )
    .bind(w.note())
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(activity.len(), 1, "{activity:?}");
    assert_eq!(activity[0].1, user(TOM).as_uuid());

    // The list shows it as reverted and no longer revertable.
    let listed = w.service.edits(&tom, w.key()).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, edit);
    assert!(listed[0].reverted_at.is_some());
    assert!(!listed[0].revertable);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_change_to_an_edited_block_makes_the_revert_partial() {
    let w = World::new().await;
    let edit = w
        .agent_edit(
            vec![replace("alpha", "gamma"), replace("beta", "delta")],
            "r-2",
        )
        .await;
    w.person_edit(MAYA, "gamma", "omega").await;

    let tom = w.fx.cx_of(TOM).await;
    let outcome = w.service.revert_edit(&tom, w.key(), edit).await.unwrap();
    assert_eq!(outcome.reverted, 1);
    assert_eq!(outcome.conflicts.len(), 1);
    assert!(outcome.conflicts[0].markdown.contains("omega"));
    assert!(!outcome.conflicts[0].block_id.is_empty());
    let (body, _) = w.body(MAYA).await;
    assert!(body.contains("omega"), "the person's block is kept: {body}");
    assert!(body.contains("beta") && !body.contains("delta"), "{body}");
    assert!(!w.agent_edits().await[0]["reverted_at"].is_null());
    assert_eq!(
        w.fx.events_of("notes.edit.reverted").await[0]["payload"]["conflicts"],
        1
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_revert_is_a_conflict_and_unknown_or_foreign_edits_are_not_found() {
    let w = World::new().await;
    let edit = w.agent_edit(vec![replace("alpha", "gamma")], "r-3").await;
    let tom = w.fx.cx_of(TOM).await;
    w.service.revert_edit(&tom, w.key(), edit).await.unwrap();
    assert!(matches!(
        w.service
            .revert_edit(&tom, w.key(), edit)
            .await
            .unwrap_err(),
        NotesError::Conflict(_)
    ));
    assert_eq!(
        w.service
            .revert_edit(&tom, w.key(), Uuid::now_v7())
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    // An edit of another page is not this page's.
    let space = w.fx.workspace("Other").await;
    let other = w.fx.page_with(MAYA, &space, "Other", "# O\n\nzeta").await;
    assert_eq!(
        w.service
            .revert_edit(&tom, &other.key, edit)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_writers_revert_and_agents_revert_only_their_source() {
    let w = World::new().await;
    let restricted = w.fx.restricted(MAYA, "Private-ish").await;
    w.fx.member(&restricted, MAYA, TOM, SpaceRole::Commenter)
        .await;
    w.fx.member(&restricted, MAYA, 5, SpaceRole::Viewer).await;
    let page =
        w.fx.page_with(MAYA, &restricted, "Notes", "# H\n\ntext")
            .await;
    let agent =
        w.fx.agent_cx_resolved(MAYA, "TH-7", PolicyMode::Direct)
            .await;
    let edit = w
        .service
        .edit(
            &agent,
            &page.key,
            keyed(vec![replace("text", "agent text")], "r-4"),
        )
        .await
        .unwrap()
        .agent_edit_id
        .unwrap();

    for reader in [TOM, 5] {
        let cx = w.fx.cx_of(reader).await;
        assert_eq!(
            w.service
                .revert_edit(&cx, &page.key, edit)
                .await
                .unwrap_err(),
            NotesError::Forbidden
        );
    }
    let stranger = w.fx.cx_of(4).await;
    assert_eq!(
        w.service
            .revert_edit(&stranger, &page.key, edit)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    let other =
        w.fx.agent_cx_resolved(MAYA, "TH-8", PolicyMode::Direct)
            .await;
    assert_eq!(
        w.service
            .revert_edit(&other, &page.key, edit)
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    assert!(w.fx.events_of("notes.edit.reverted").await.is_empty());
    assert!(
        w.service
            .revert_edit(&agent, &page.key, edit)
            .await
            .unwrap()
            .reverted
            > 0
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_that_is_not_the_leader_reverts_through_the_queue() {
    let w = World::new().await;
    let edit = w.agent_edit(vec![replace("alpha", "gamma")], "r-5").await;
    let queued = wrapt_notes::service_with_ops(
        w.fx.deps.clone(),
        DocOps::queue_only(
            w.fx.test.db().clone(),
            w.fx.deps.clock.clone(),
            Duration::from_secs(10),
        ),
    );
    let tom = w.fx.cx_of(TOM).await;
    let outcome = queued.revert_edit(&tom, w.key(), edit).await.unwrap();
    assert_eq!(outcome.reverted, 1);
    assert!(w.body(MAYA).await.0.contains("alpha"));
    // Refusals travel back as themselves.
    assert!(matches!(
        queued.revert_edit(&tom, w.key(), edit).await.unwrap_err(),
        NotesError::Conflict(_)
    ));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_edit_list_is_newest_first_flags_revertable_and_hides_the_page_from_non_readers() {
    let w = World::new().await;
    let first = w.agent_edit(vec![replace("alpha", "gamma")], "l-1").await;
    w.fx.clock.advance(jiff::SignedDuration::from_secs(5));
    let second = w.agent_edit(vec![replace("beta", "delta")], "l-2").await;
    let tom = w.fx.cx_of(TOM).await;
    w.service.revert_edit(&tom, w.key(), first).await.unwrap();

    let listed = w.service.edits(&tom, w.key()).await.unwrap();
    assert_eq!(
        listed.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![second, first],
        "newest first"
    );
    assert_eq!(listed[0].source_ref, "TH-7");
    assert_eq!(
        listed[0].on_behalf_of,
        Some(wrapt_core::id::UserId::from_uuid(user(MAYA).as_uuid()))
    );
    assert_eq!(listed[0].summary.changed, 1);
    assert!(listed[0].revertable);
    assert!(listed[0].proposal.is_none());
    assert!(!listed[1].revertable && listed[1].reverted_at.is_some());

    // A reader who cannot write sees the edits, none revertable; an agent is not a reverter.
    let restricted = w.fx.restricted(MAYA, "Quiet").await;
    w.fx.member(&restricted, MAYA, TOM, SpaceRole::Viewer).await;
    let page =
        w.fx.page_with(MAYA, &restricted, "Quiet", "# H\n\ntext")
            .await;
    let agent =
        w.fx.agent_cx_resolved(MAYA, "TH-7", PolicyMode::Direct)
            .await;
    w.service
        .edit(&agent, &page.key, keyed(vec![replace("text", "x")], "l-3"))
        .await
        .unwrap();
    let tom = w.fx.cx_of(TOM).await;
    let viewed = w.service.edits(&tom, &page.key).await.unwrap();
    assert_eq!(viewed.len(), 1);
    assert!(!viewed[0].revertable);
    let maya = w.fx.cx_of(MAYA).await;
    assert!(w.service.edits(&maya, &page.key).await.unwrap()[0].revertable);
    assert!(!w.service.edits(&agent, &page.key).await.unwrap()[0].revertable);
    let stranger = w.fx.cx_of(4).await;
    assert_eq!(
        w.service.edits(&stranger, &page.key).await.unwrap_err(),
        NotesError::NotFound
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_edit_methods_answer_503_when_the_module_is_off() {
    let w = World::new().await;
    let edit = w.agent_edit(vec![replace("alpha", "gamma")], "k-1").await;
    w.fx.gate(false).await;
    let tom = w.fx.cx_of(TOM).await;
    assert_eq!(
        w.service.edits(&tom, w.key()).await.unwrap_err(),
        NotesError::Disabled
    );
    assert_eq!(
        w.service
            .revert_edit(&tom, w.key(), edit)
            .await
            .unwrap_err(),
        NotesError::Disabled
    );
    w.stop().await;
}

// ---- the policy chain has no depth cap ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_70_levels_below_a_read_only_page_inherits_its_policy() {
    let w = World::new().await;
    set_policy(&w, Some(AgentPolicy::ReadOnly)).await;
    let space = w.page.space.id;
    let space = wrapt_notes_api::Space {
        id: space,
        ..w.fx.workspace("Unused").await
    };
    let mut parent = w.page.clone();
    for level in 1..=70 {
        let cx = w.fx.cx_of(MAYA).await;
        parent = w
            .service
            .create(
                &cx,
                wrapt_notes_api::CreateNote {
                    markdown: Some("# Deep\n\nalpha".to_owned()),
                    ..crate::support::pages::create(&space, Some(&parent), &format!("L{level}"))
                },
            )
            .await
            .unwrap();
    }
    let seen = w
        .service
        .get(&w.fx.cx_of(MAYA).await, &parent.key)
        .await
        .unwrap();
    assert_eq!(seen.agent_policy, None);
    assert_eq!(seen.effective_agent_policy, AgentPolicy::ReadOnly);
    let error = w
        .service
        .edit(
            &w.agent("TH-7"),
            &parent.key,
            keyed(vec![replace("alpha", "x")], "deep-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error,
        NotesError::Denied("the page's agent policy is read_only".into())
    );
}

// ---- agent edits expire after 90 days ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweeper_deletes_agent_edits_older_than_90_days_and_only_those() {
    let w = World::new().await;
    let young = w.agent_edit(vec![replace("alpha", "gamma")], "ret-1").await;
    let old = w.agent_edit(vec![replace("beta", "delta")], "ret-2").await;
    let now = wrapt_core::time::Clock::now(w.fx.clock.as_ref());
    let ago = |days: i64| {
        wrapt_core::time::Timestamp::from_jiff(
            now.as_jiff()
                .checked_sub(jiff::SignedDuration::from_hours(days * 24))
                .unwrap(),
        )
    };
    for (id, days) in [(young, 89), (old, 91)] {
        sqlx::query("UPDATE notes.agent_edit SET created_at = $2 WHERE id = $1")
            .bind(id)
            .bind(ago(days))
            .execute(w.fx.test.admin())
            .await
            .unwrap();
    }
    let versions: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.version")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();

    // `notes.housekeeping` no longer expires them; the `notes.agent_edit` sweeper rule does.
    w.fx.run_housekeeping().await;
    let both: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.agent_edit")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(both, 2, "housekeeping keeps the agent edits");
    w.fx.sweep().await;

    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM notes.agent_edit")
        .fetch_all(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, vec![young], "only the 91-day record expires");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.version")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(after, versions, "versions are the long-term safety net");
    let tom = w.fx.cx_of(TOM).await;
    let listed = w.service.edits(&tom, w.key()).await.unwrap();
    assert_eq!(listed.iter().map(|e| e.id).collect::<Vec<_>>(), vec![young]);
    assert_eq!(
        w.service.revert_edit(&tom, w.key(), old).await.unwrap_err(),
        NotesError::NotFound
    );
    w.stop().await;
}
