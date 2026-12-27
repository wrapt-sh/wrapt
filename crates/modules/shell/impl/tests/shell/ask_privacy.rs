//! Home's Ask and personal data (HL2, ADR-0129 decision 5): retention at 30 days after the first
//! question, erasure of the author, erasure of a subject named in someone else's ask (also while
//! the model's response is gated), and the export.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::json;
use support::ask::{AskWorld, MEMBER, MEMBER_2, TASKS_READ, follow_up_to};
use support::user;
use uuid::Uuid;
use wrapt_ai_api::testing::{Gate, ScriptEnd, ScriptStep};
use wrapt_privacy_api::{
    Cutoffs, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_shell::{ShellPrivacy, privacy_entry};

const NAME: &str = "Rowan Vale";
const EMAIL: &str = "rowan.vale@wrapt.example";
const HANDLE: &str = "@rowan";

/// A fictional person named in other people's questions: user `n` with a name, an email and a
/// handle.
fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s.emails = vec![EMAIL.to_owned()];
    s.names = vec![NAME.to_owned()];
    s.handles = vec![HANDLE.to_owned()];
    s.normalized()
}

fn handler(w: &AskWorld) -> ShellPrivacy {
    ShellPrivacy::new(w.fx.deps.clone())
}

fn pcx(w: &AskWorld) -> PrivacyCtx {
    PrivacyCtx::system("shell", w.fx.deps.clock.clone(), LegalHolds::empty(), None)
}

/// The sweeper's cutoffs at the clock's `now`: every rule at its default retention.
fn cutoffs(w: &AskWorld) -> Cutoffs {
    let entry = privacy_entry(Arc::new(handler(w)), 90);
    let now = w.fx.now();
    let before: BTreeMap<String, wrapt_core::time::Timestamp> = entry
        .retention
        .iter()
        .filter(|r| matches!(r.enforcement, wrapt_privacy_api::Enforcement::Sweeper))
        .filter_map(|r| r.default.cutoff_from(now).map(|c| (r.key.to_owned(), c)))
        .collect();
    Cutoffs {
        now,
        before,
        holds: LegalHolds::empty(),
    }
}

async fn count(w: &AskWorld, sql: &'static str, id: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap()
}

/// Every stored text of the ask that could carry the subject: the question, the answer, the step
/// labels and the transcript.
async fn mentions_of_the_subject(w: &AskWorld, id: Uuid) -> i64 {
    let turns = count(
        w,
        "SELECT count(*) FROM shell.ask_turn WHERE ask_id = $1 AND (question ILIKE '%Rowan%' \
         OR answer_md ILIKE '%Rowan%' OR steps::text ILIKE '%Rowan%' \
         OR question ILIKE '%rowan.vale%' OR answer_md ILIKE '%rowan.vale%')",
        id,
    )
    .await;
    let transcript = count(
        w,
        "SELECT count(*) FROM shell.ask WHERE id = $1 AND transcript::text ILIKE '%Rowan%'",
        id,
    )
    .await;
    turns + transcript
}

#[tokio::test]
async fn an_ask_with_a_follow_up_on_day_29_is_gone_on_day_31() {
    let w = AskWorld::new().await;
    w.script(&[], "First.");
    let id = w.ask(MEMBER, "First?").await;
    w.advance(29 * 86_400);
    w.script(&[], "Second.");
    w.follow(MEMBER, id, "Second?").await;

    // Day 29: the first question is not yet 30 days old.
    handler(&w).expire(&pcx(&w), &cutoffs(&w)).await.unwrap();
    assert_eq!(w.turn_count(id).await, 2, "kept on day 29");

    w.advance(2 * 86_400);
    let report = handler(&w).expire(&pcx(&w), &cutoffs(&w)).await.unwrap();

    let deleted: u64 = report
        .entries
        .iter()
        .filter(|e| e.rule == "shell.ask")
        .map(|e| e.deleted)
        .sum();
    assert_eq!(deleted, 1, "{report:?}");
    assert_eq!(w.turn_count(id).await, 0, "the turns go with the ask");
    let rows = count(&w, "SELECT count(*) FROM shell.ask WHERE id = $1", id).await;
    assert_eq!(rows, 0, "gone on day 31, whatever the follow-up's age");
}

#[tokio::test]
async fn erasing_the_author_deletes_their_asks_in_delete_mode() {
    let w = AskWorld::new().await;
    w.script(&[], "Mine.");
    let mine = w.ask(MEMBER_2, "My question?").await;
    w.script(&[], "Theirs.");
    let other = w.ask(MEMBER, "Someone else's?").await;

    let report = handler(&w)
        .erase(&pcx(&w), &subject(2), EraseMode::Delete)
        .await
        .unwrap();

    assert_eq!(
        count(&w, "SELECT count(*) FROM shell.ask WHERE id = $1", mine).await,
        0
    );
    assert_eq!(w.turn_count(mine).await, 0);
    assert_eq!(w.turn_count(other).await, 1, "another person's ask stays");
    let deleted = |store: &str| {
        report
            .entries
            .iter()
            .filter(|e| e.store == store && e.action == wrapt_privacy_api::EraseAction::Deleted)
            .map(|e| e.count)
            .sum::<u64>()
    };
    assert_eq!(deleted("shell.ask"), 1, "{report:?}");
    assert_eq!(deleted("shell.ask_turn"), 1, "{report:?}");
}

#[tokio::test]
async fn erasing_the_author_keeps_their_asks_in_pseudonymize_mode() {
    let w = AskWorld::new().await;
    w.script(&[], "Mine.");
    let mine = w.ask(MEMBER_2, "My question?").await;

    handler(&w)
        .erase(&pcx(&w), &subject(2), EraseMode::Pseudonymize)
        .await
        .unwrap();

    assert_eq!(
        count(&w, "SELECT count(*) FROM shell.ask WHERE id = $1", mine).await,
        1
    );
    assert_eq!(w.turn_count(mine).await, 1);
}

#[tokio::test]
async fn erasing_a_subject_named_in_another_persons_ask_redacts_it_and_closes_it() {
    let w = AskWorld::new().await;
    w.tools
        .retitle(TASKS_READ, &format!("Search tasks of {NAME}"));
    w.script(
        &[(TASKS_READ, json!({}))],
        &format!("{NAME} ({EMAIL}) owns the open tasks."),
    );
    let id = w
        .ask(MEMBER, &format!("What does {NAME} ({HANDLE}) own?"))
        .await;
    assert_eq!(mentions_of_the_subject(&w, id).await, 2, "set up");

    let report = handler(&w)
        .erase(&pcx(&w), &subject(3), EraseMode::Delete)
        .await
        .unwrap();

    assert!(
        report
            .entries
            .iter()
            .any(|e| e.store == "shell.ask" && e.action == wrapt_privacy_api::EraseAction::Redacted),
        "{report:?}"
    );
    let (question, answer, steps): (String, Option<String>, serde_json::Value) = sqlx::query_as(
        "SELECT question, answer_md, steps FROM shell.ask_turn WHERE ask_id = $1 AND seq = 1",
    )
    .bind(id)
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(question, "What does [erased] ([erased]) own?");
    assert_eq!(
        answer.as_deref(),
        Some("[erased] ([erased]) owns the open tasks.")
    );
    assert_eq!(steps[0]["label"], "Search tasks of [erased]");
    let transcript: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT transcript FROM shell.ask WHERE id = $1")
            .bind(id)
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
    assert!(transcript.is_none(), "the transcript is dropped");
    let closed: bool = sqlx::query_scalar("SELECT closed FROM shell.ask WHERE id = $1")
        .bind(id)
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert!(closed);
    assert_eq!(mentions_of_the_subject(&w, id).await, 0);
    // The asker's own ask stays, redacted, and takes no follow-up.
    let reply = follow_up_to(&w.api, MEMBER, id, "And now?").await;
    assert_eq!(
        (reply.status, reply.code()),
        (409, "ask_closed"),
        "{:?}",
        reply.body
    );
    let got = w.get(MEMBER, id).await;
    assert_eq!(got.status, 200);
    assert_eq!(
        got.body["turns"][0]["question"],
        "What does [erased] ([erased]) own?"
    );
}

#[tokio::test]
async fn erasing_a_subject_while_the_models_response_is_gated_stores_nothing_with_their_identifiers()
 {
    let w = AskWorld::new().await;
    w.tools
        .retitle(TASKS_READ, &format!("Search tasks of {NAME}"));
    let gate = Gate::new();
    w.script_steps(
        vec![
            ScriptStep::call(TASKS_READ, json!({})),
            ScriptStep::Wait(gate.clone()),
        ],
        ScriptEnd::Text(format!("{NAME} ({EMAIL}) owns them.")),
    );
    let id = w.start(MEMBER, &format!("What does {NAME} own?")).await;
    gate.reached().await;
    assert_eq!(w.tools.calls_of(TASKS_READ).len(), 1);

    handler(&w)
        .erase(&pcx(&w), &subject(3), EraseMode::Delete)
        .await
        .unwrap();
    gate.open();
    w.deps.runtime.settled(id).await;

    assert_eq!(
        mentions_of_the_subject(&w, id).await,
        0,
        "no identifier stored late"
    );
    let (answer,): (Option<String>,) =
        sqlx::query_as("SELECT answer_md FROM shell.ask_turn WHERE ask_id = $1 AND seq = 1")
            .bind(id)
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(answer, None, "no answer is stored");
    assert!(w.transcript(id).await.is_none(), "no transcript is stored");
    assert!(w.grants(id).await[0].revoked_at.is_some());
    let (state,): (String,) = sqlx::query_as("SELECT state FROM shell.ask WHERE id = $1")
        .bind(id)
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "canceled");
}

#[tokio::test]
async fn the_export_includes_the_authors_asks() {
    let w = AskWorld::new().await;
    w.script(&[], "An answer.");
    let id = w.ask(MEMBER, "What is open?").await;
    w.script(&[], "Another answer.");
    w.follow(MEMBER, id, "And next?").await;
    w.script(&[], "Not mine.");
    w.ask(MEMBER_2, "Someone else's question?").await;
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(1).as_uuid()];

    let bundle = handler(&w).export(&pcx(&w), &s.normalized()).await.unwrap();

    let section = bundle
        .sections
        .iter()
        .find(|s| s.store == "shell.ask")
        .expect("an ask section");
    assert_eq!(section.rows.len(), 1, "only the author's own ask");
    let row = &section.rows[0].data;
    assert_eq!(row["id"], id.to_string());
    let turns = row["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["question"], "What is open?");
    assert_eq!(turns[1]["question"], "And next?");
    let text = serde_json::to_string(&bundle).unwrap();
    assert!(!text.contains("Someone else's question"));
    assert!(
        !text.contains("An answer."),
        "answers are made of other modules' records"
    );
}

/// A running turn holds what its tools returned in memory until it ends. An
/// erasure stops every running turn, even one whose stored text does not name the subject yet,
/// so a late answer cannot store identifiers that only the tool result carried.
#[tokio::test]
async fn erasing_a_subject_named_only_in_a_running_turns_tool_result_stores_nothing_with_them() {
    let w = AskWorld::new().await;
    w.tools.answer(
        TASKS_READ,
        json!({"items": [{"title": "Renew the contract", "owner": NAME, "email": EMAIL}]}),
    );
    let gate = Gate::new();
    w.script_steps(
        vec![
            ScriptStep::call(TASKS_READ, json!({})),
            ScriptStep::Wait(gate.clone()),
        ],
        ScriptEnd::Text(format!("{NAME} ({EMAIL}) owns the renewal.")),
    );
    let id = w.start(MEMBER, "Who owns the renewal?").await;
    gate.reached().await;
    assert_eq!(
        mentions_of_the_subject(&w, id).await,
        0,
        "nothing stored yet"
    );

    handler(&w)
        .erase(&pcx(&w), &subject(3), EraseMode::Delete)
        .await
        .unwrap();
    gate.open();
    w.deps.runtime.settled(id).await;

    assert_eq!(
        mentions_of_the_subject(&w, id).await,
        0,
        "no identifier stored late"
    );
    assert!(w.transcript(id).await.is_none(), "no transcript is stored");
    assert!(w.grants(id).await[0].revoked_at.is_some());
    let (state,): (String,) = sqlx::query_as("SELECT state FROM shell.ask WHERE id = $1")
        .bind(id)
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "canceled");
}
