//! The Meetings feed (CC4 F2, D10): typed meeting facts become timeline items and complete
//! `meeting` next actions. The meetings are stand-in graph entities of a test-only module.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_crm_api::{FeedOutcome, MeetingFeed};

use crate::support::{Fx, Script, cmd, member, user};

fn feed(fx: &Fx) -> Arc<dyn MeetingFeed> {
    wrapt_crm::meeting_feed(fx.deps.clone())
}

fn at(fx: &Fx, when: &str) {
    fx.clock.set(when.parse().unwrap());
}

struct Meeting {
    id: Uuid,
    key: &'static str,
}

fn fact(
    m: &Meeting,
    kind: &str,
    version: i64,
    starts: &str,
    extra: &Value,
) -> wrapt_crm_api::MeetingFact {
    let mut v = json!({
        "event_id": Uuid::now_v7(), "kind": kind, "meeting_ref": m.key, "meeting_id": m.id,
        "version": version, "starts_at": starts, "company_refs": ["C-1"],
    });
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    cmd(v)
}

async fn world() -> (Fx, Meeting) {
    let fx = Fx::new().await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Kestrel Robotics", "deal": {}})),
        )
        .await
        .unwrap();
    let id = fx.entity("M", 43, "Kickoff", "org", &[]).await;
    (fx, Meeting { id, key: "M-43" })
}

async fn items(fx: &Fx) -> Vec<(String, Value)> {
    sqlx::query("SELECT kind, payload FROM crm.timeline_item WHERE kind LIKE 'meeting.%' ORDER BY occurred_at, id")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

async fn summary(fx: &Fx) -> (Option<String>, Option<String>) {
    let r = sqlx::query(
        "SELECT last_meeting_at::text AS l, next_meeting_at::text AS n FROM crm.company_summary",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    (r.get("l"), r.get("n"))
}

async fn state(fx: &Fx, m: &Meeting) -> Option<(i64, String)> {
    sqlx::query("SELECT version, state FROM crm.meeting_state WHERE meeting_id = $1")
        .bind(m.id)
        .fetch_optional(fx.test.admin())
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1)))
}

#[tokio::test]
async fn scheduled_held_and_summarized_share_one_item() {
    let (fx, m) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    at(&fx, "2026-11-01T09:00:00Z");
    let s = feed
        .apply(
            &cx,
            fact(
                &m,
                "scheduled",
                1,
                "2026-11-03T15:00:00Z",
                &json!({"title": "Kickoff"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(s, FeedOutcome::Applied);
    assert_eq!(items(&fx).await.len(), 1);
    assert_eq!(items(&fx).await[0].0, "meeting.scheduled");
    let (last, next) = summary(&fx).await;
    assert_eq!(last, None);
    assert!(next.unwrap().starts_with("2026-11-03 15:00"));
    at(&fx, "2026-11-03T16:00:00Z");
    feed.apply(
        &cx,
        fact(
            &m,
            "held",
            2,
            "2026-11-03T15:00:00Z",
            &json!({"title": "Kickoff"}),
        ),
    )
    .await
    .unwrap();
    feed.apply(
        &cx,
        fact(
            &m,
            "summarized",
            3,
            "2026-11-03T15:00:00Z",
            &json!({"summary_first_line": "Agreed on a pilot."}),
        ),
    )
    .await
    .unwrap();
    let all = items(&fx).await;
    assert_eq!(all.len(), 1, "one item moved through the states");
    assert_eq!(all[0].0, "meeting.held");
    assert_eq!(all[0].1["title"], "Kickoff", "the summary keeps the title");
    assert_eq!(all[0].1["summary"], "Agreed on a pilot.");
    let (last, next) = summary(&fx).await;
    assert!(last.unwrap().starts_with("2026-11-03 15:00"));
    assert_eq!(next, None);
    assert_eq!(state(&fx, &m).await, Some((3, "held".into())));
}

#[tokio::test]
async fn cancelled_removes_the_item_and_a_replay_or_older_version_changes_nothing() {
    let (fx, m) = world().await;
    let (feed, cx) = (feed(&fx), fx.system_cx());
    at(&fx, "2026-11-01T09:00:00Z");
    let first = fact(
        &m,
        "scheduled",
        1,
        "2026-11-03T15:00:00Z",
        &json!({"title": "Kickoff"}),
    );
    assert_eq!(
        feed.apply(&cx, first.clone()).await.unwrap(),
        FeedOutcome::Applied
    );
    assert_eq!(
        feed.apply(&cx, first).await.unwrap(),
        FeedOutcome::Duplicate
    );
    let held = fact(&m, "held", 3, "2026-11-03T15:00:00Z", &json!({}));
    feed.apply(&cx, held).await.unwrap();
    // An older version, with a fresh event id, is stale.
    let old = fact(
        &m,
        "updated",
        2,
        "2026-11-05T15:00:00Z",
        &json!({"title": "Moved"}),
    );
    assert_eq!(feed.apply(&cx, old).await.unwrap(), FeedOutcome::Stale);
    assert_eq!(items(&fx).await[0].1["title"], "Kickoff");
    feed.apply(
        &cx,
        fact(&m, "cancelled", 4, "2026-11-03T15:00:00Z", &json!({})),
    )
    .await
    .unwrap();
    assert!(items(&fx).await.is_empty());
    let (last,): (Option<String>,) =
        sqlx::query_as("SELECT last_meeting_at::text FROM crm.company_summary")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(last, None, "the summary follows the removal");
}

#[tokio::test]
async fn a_late_older_fact_cannot_recreate_a_cancelled_meeting() {
    let (fx, m) = world().await;
    let (feed, cx) = (feed(&fx), fx.system_cx());
    at(&fx, "2026-11-01T09:00:00Z");
    feed.apply(
        &cx,
        fact(&m, "scheduled", 1, "2026-11-03T15:00:00Z", &json!({})),
    )
    .await
    .unwrap();
    feed.apply(
        &cx,
        fact(&m, "cancelled", 4, "2026-11-03T15:00:00Z", &json!({})),
    )
    .await
    .unwrap();
    assert_eq!(
        state(&fx, &m).await,
        Some((4, "cancelled".into())),
        "the tombstone stays"
    );
    for (kind, version) in [
        ("scheduled", 2),
        ("held", 3),
        ("updated", 4),
        ("summarized", 2),
    ] {
        let r = feed
            .apply(
                &cx,
                fact(
                    &m,
                    kind,
                    version,
                    "2026-11-03T15:00:00Z",
                    &json!({"title": "Zombie"}),
                ),
            )
            .await
            .unwrap();
        assert_eq!(r, FeedOutcome::Stale, "{kind} v{version}");
    }
    assert!(items(&fx).await.is_empty());
    assert_eq!(state(&fx, &m).await, Some((4, "cancelled".into())));
    // A genuinely newer schedule brings the meeting back.
    feed.apply(
        &cx,
        fact(&m, "scheduled", 5, "2026-11-10T15:00:00Z", &json!({})),
    )
    .await
    .unwrap();
    assert_eq!(items(&fx).await.len(), 1);
}

#[tokio::test]
async fn a_private_meeting_is_invisible_to_others_and_has_no_title_for_a_participant() {
    let fx = Fx::new().await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Kestrel Robotics", "deal": {}})),
        )
        .await
        .unwrap();
    // Private to user 2 (the participant).
    let id = fx
        .entity("M", 50, "Secret board call", "restricted", &[user(2)])
        .await;
    let m = Meeting { id, key: "M-50" };
    at(&fx, "2026-11-01T09:00:00Z");
    let f = fact(
        &m,
        "held",
        1,
        "2026-10-30T15:00:00Z",
        &json!({"title": "Secret board call", "summary_first_line": "Layoffs", "private": true}),
    );
    feed(&fx).apply(&fx.system_cx(), f).await.unwrap();
    let stored: String = fx
        .scalar("SELECT payload::text FROM crm.timeline_item")
        .await;
    assert!(
        !stored.contains("Secret") && !stored.contains("Layoffs"),
        "{stored}"
    );
    let other = fx
        .service
        .timeline(&fx.cx(member(1)), "C-1", &[], None, None)
        .await
        .unwrap();
    assert_eq!(
        other
            .items
            .iter()
            .filter(|i| i.kind.starts_with("meeting."))
            .count(),
        0
    );
    assert_eq!(other.hidden_count, 1);
    let own = fx
        .service
        .timeline(&fx.cx(member(2)), "C-1", &["meeting".into()], None, None)
        .await
        .unwrap();
    assert_eq!(own.items.len(), 1);
    assert_eq!(own.items[0].payload["title"], "Private meeting");
    assert_eq!(own.hidden_count, 0);
    // A private meeting leaves no trace in the company summary.
    let summaries: Vec<(Option<String>,)> =
        sqlx::query_as("SELECT last_meeting_at::text FROM crm.company_summary")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert!(summaries.iter().all(|s| s.0.is_none()), "{summaries:?}");
}

async fn with_next_action(kind: &str) -> (Fx, Arc<Script>, Meeting) {
    let script = Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Kestrel Robotics", "deal": {}})),
        )
        .await
        .unwrap();
    fx.service
        .set_next_action(
            &fx.cx(member(1)),
            "D-1",
            cmd(json!({"kind": kind, "due": "2026-11-03", "request_id": "r1"})),
        )
        .await
        .unwrap();
    let id = fx.entity("M", 43, "Kickoff", "org", &[]).await;
    (fx, script, Meeting { id, key: "M-43" })
}

fn completed(script: &Script) -> Vec<String> {
    script
        .updated
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, p)| serde_json::to_value(p).unwrap()["status"] == "done")
        .map(|(k, _)| k.clone())
        .collect()
}

#[tokio::test]
async fn held_after_the_next_action_was_set_completes_it_durably() {
    let (fx, script, m) = with_next_action("meeting").await;
    at(&fx, "2026-10-28T09:00:00Z");
    let held = fact(&m, "held", 1, "2026-10-27T10:00:00Z", &json!({}));
    feed(&fx).apply(&fx.system_cx(), held).await.unwrap();
    // The job is committed with the fact; the first attempt finds Tasks down.
    let queued: i64 = fx
        .scalar("SELECT count(*) FROM jobs.job WHERE kind = 'crm.complete_task' AND state IN ('available', 'retryable')")
        .await;
    assert_eq!(queued, 1);
    script
        .fail_updates
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let report = fx.run_jobs(false).await;
    assert_eq!(report.retried, 1, "{report:?}");
    assert!(completed(&script).is_empty());
    fx.run_jobs(true).await;
    assert_eq!(completed(&script), ["T-1"]);
    // The deal's activity names the meeting, not the task.
    fx.drain().await;
    let summaries: Vec<String> =
        sqlx::query_scalar("SELECT summary FROM events.activity WHERE kind = 'completed'")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(summaries, ["Completed by [[M-43]]"]);
    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT payload::text FROM events.outbox WHERE type = 'crm.deal.updated'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(payloads.iter().all(|p| !p.contains("T-1")), "{payloads:?}");
}

#[tokio::test]
async fn held_before_the_next_action_was_set_completes_nothing() {
    let (fx, script, m) = with_next_action("meeting").await;
    at(&fx, "2026-10-28T09:00:00Z");
    // The scripted task was created on 2026-10-26.
    feed(&fx)
        .apply(
            &fx.system_cx(),
            fact(&m, "held", 1, "2026-10-25T10:00:00Z", &json!({})),
        )
        .await
        .unwrap();
    let queued: i64 = fx
        .scalar("SELECT count(*) FROM jobs.job WHERE kind = 'crm.complete_task'")
        .await;
    assert_eq!(queued, 0);
    fx.run_jobs(true).await;
    assert!(completed(&script).is_empty());
}

#[tokio::test]
async fn only_a_meeting_next_action_is_completed_by_a_meeting() {
    let (fx, script, m) = with_next_action("follow_up").await;
    at(&fx, "2026-10-28T09:00:00Z");
    feed(&fx)
        .apply(
            &fx.system_cx(),
            fact(&m, "held", 1, "2026-10-27T10:00:00Z", &json!({})),
        )
        .await
        .unwrap();
    fx.run_jobs(true).await;
    assert!(completed(&script).is_empty());
}

#[tokio::test]
async fn held_moves_the_persons_last_meeting_and_the_module_off_completes_nothing() {
    let (fx, script, m) = with_next_action("meeting").await;
    fx.service
        .create_person(
            &fx.cx(crate::support::pii_member(1)),
            cmd(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example"}]})),
        )
        .await
        .unwrap();
    at(&fx, "2026-10-28T09:00:00Z");
    fx.gate(false).await;
    let f = fact(
        &m,
        "held",
        1,
        "2026-10-27T10:00:00Z",
        &json!({"participants": [{"email": "Jonas+x@Kestrel-Robotics.example"}]}),
    );
    feed(&fx).apply(&fx.system_cx(), f).await.unwrap();
    assert_eq!(
        items(&fx).await.len(),
        1,
        "items are recorded while the module is off"
    );
    let queued: i64 = fx
        .scalar("SELECT count(*) FROM jobs.job WHERE kind = 'crm.complete_task'")
        .await;
    assert_eq!(queued, 0, "nothing is completed");
    let r = sqlx::query("SELECT last_meeting_ref, last_meeting_at::text AS at FROM crm.person")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        r.get::<Option<String>, _>("last_meeting_ref").as_deref(),
        Some("M-43")
    );
    assert!(r.get::<String, _>("at").starts_with("2026-10-27 10:00"));
    assert!(completed(&script).is_empty());
}

#[tokio::test]
async fn a_private_meeting_completing_the_next_action_is_not_named_on_the_deal() {
    let (fx, script, _) = with_next_action("meeting").await;
    // Private to user 2, the participant; user 1 reads the deal.
    let id = fx
        .entity("M", 50, "Secret board call", "restricted", &[user(2)])
        .await;
    let m = Meeting { id, key: "M-50" };
    at(&fx, "2026-10-28T09:00:00Z");
    feed(&fx)
        .apply(
            &fx.system_cx(),
            fact(
                &m,
                "held",
                1,
                "2026-10-27T10:00:00Z",
                &json!({"private": true}),
            ),
        )
        .await
        .unwrap();
    fx.run_jobs(true).await;
    // The next action is still completed.
    assert_eq!(completed(&script), ["T-1"]);
    fx.drain().await;
    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT payload::text FROM events.outbox WHERE type = 'crm.deal.updated'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(payloads.iter().all(|p| !p.contains("M-50")), "{payloads:?}");
    let summaries: Vec<(String, Value)> =
        sqlx::query_as("SELECT summary, data FROM events.activity WHERE kind = 'completed'")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(summaries.len(), 1, "{summaries:?}");
    assert_eq!(summaries[0].0, "Completed by a meeting");
    assert!(
        !summaries[0].1.to_string().contains("M-50"),
        "{summaries:?}"
    );
}

async fn queued_completions(fx: &Fx) -> i64 {
    fx.scalar("SELECT count(*) FROM jobs.job WHERE kind = 'crm.complete_task'")
        .await
}

#[tokio::test]
async fn a_summary_that_overtakes_the_held_fact_still_completes_the_next_action_once() {
    let (fx, script, m) = with_next_action("meeting").await;
    at(&fx, "2026-10-28T09:00:00Z");
    let (feed, cx) = (feed(&fx), fx.system_cx());
    let summarized = fact(
        &m,
        "summarized",
        3,
        "2026-10-27T10:00:00Z",
        &json!({"summary_first_line": "Agreed the pilot"}),
    );
    assert_eq!(
        feed.apply(&cx, summarized).await.unwrap(),
        FeedOutcome::Applied
    );
    assert_eq!(state(&fx, &m).await, Some((3, "held".into())));
    assert_eq!(queued_completions(&fx).await, 1);
    // The older held fact is stale and queues nothing more.
    let held = fact(&m, "held", 2, "2026-10-27T10:00:00Z", &json!({}));
    assert_eq!(feed.apply(&cx, held).await.unwrap(), FeedOutcome::Stale);
    // A later summary revision does not run the effects again.
    let again = fact(&m, "summarized", 5, "2026-10-27T10:00:00Z", &json!({}));
    feed.apply(&cx, again).await.unwrap();
    assert_eq!(queued_completions(&fx).await, 1);
    fx.run_jobs(true).await;
    assert_eq!(completed(&script), ["T-1"]);
    // A cancellation after that removes the meeting and reopens nothing.
    let cancelled = fact(&m, "cancelled", 6, "2026-10-27T10:00:00Z", &json!({}));
    feed.apply(&cx, cancelled).await.unwrap();
    assert!(items(&fx).await.is_empty());
    assert_eq!(queued_completions(&fx).await, 1);
    // A late older fact cannot bring it back.
    let late = fact(&m, "held", 4, "2026-10-27T10:00:00Z", &json!({}));
    assert_eq!(feed.apply(&cx, late).await.unwrap(), FeedOutcome::Stale);
    assert!(items(&fx).await.is_empty());
}

#[tokio::test]
async fn held_then_summarized_completes_the_next_action_once() {
    let (fx, script, m) = with_next_action("meeting").await;
    at(&fx, "2026-10-28T09:00:00Z");
    let (feed, cx) = (feed(&fx), fx.system_cx());
    feed.apply(&cx, fact(&m, "held", 2, "2026-10-27T10:00:00Z", &json!({})))
        .await
        .unwrap();
    feed.apply(
        &cx,
        fact(&m, "summarized", 3, "2026-10-27T10:00:00Z", &json!({})),
    )
    .await
    .unwrap();
    assert_eq!(queued_completions(&fx).await, 1);
    fx.run_jobs(true).await;
    assert_eq!(completed(&script), ["T-1"]);
}

#[tokio::test]
async fn a_cancellation_that_overtakes_held_and_summary_runs_no_effects() {
    let (fx, script, m) = with_next_action("meeting").await;
    at(&fx, "2026-10-28T09:00:00Z");
    let (feed, cx) = (feed(&fx), fx.system_cx());
    feed.apply(
        &cx,
        fact(&m, "cancelled", 4, "2026-10-27T10:00:00Z", &json!({})),
    )
    .await
    .unwrap();
    for (kind, version) in [("summarized", 3), ("held", 2)] {
        let late = fact(&m, kind, version, "2026-10-27T10:00:00Z", &json!({}));
        assert_eq!(feed.apply(&cx, late).await.unwrap(), FeedOutcome::Stale);
    }
    assert_eq!(queued_completions(&fx).await, 0);
    fx.run_jobs(true).await;
    assert!(completed(&script).is_empty());
}

fn set_kind(kind: &str, request_id: &str) -> wrapt_crm_api::SetNextAction {
    cmd(json!({"kind": kind, "due": "2026-11-05", "request_id": request_id}))
}

/// A1-5: an older action changed into a meeting is a new meeting action; an earlier held
/// meeting must not complete it.
#[tokio::test]
async fn a_follow_up_changed_into_a_meeting_is_not_completed_by_an_earlier_held_meeting() {
    let (fx, script, m) = with_next_action("follow_up").await;
    script
        .apply_updates
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // The task was created on 2026-10-26; the meeting was held on the 27th, and on the 28th the
    // user changes the current action into a meeting.
    at(&fx, "2026-10-28T09:00:00Z");
    fx.service
        .set_next_action(&fx.cx(member(1)), "D-1", set_kind("meeting", "r2"))
        .await
        .unwrap();
    let kind: Option<String> = fx
        .scalar("SELECT next_action_kind FROM crm.linked_task WHERE task_key = 'T-1'")
        .await;
    assert_eq!(kind.as_deref(), Some("meeting"));
    at(&fx, "2026-10-29T09:00:00Z");
    feed(&fx)
        .apply(
            &fx.system_cx(),
            fact(&m, "held", 1, "2026-10-27T10:00:00Z", &json!({})),
        )
        .await
        .unwrap();
    let queued: i64 = fx
        .scalar("SELECT count(*) FROM jobs.job WHERE kind = 'crm.complete_task'")
        .await;
    assert_eq!(queued, 0, "the meeting action did not exist yet");
    fx.run_jobs(true).await;
    assert!(completed(&script).is_empty());
}

/// A1-6: a completion queued for a meeting action must not complete the task once the user
/// changed it into a follow-up.
#[tokio::test]
async fn a_queued_meeting_completion_leaves_a_task_changed_into_a_follow_up_open() {
    let (fx, script, m) = with_next_action("meeting").await;
    script
        .apply_updates
        .store(true, std::sync::atomic::Ordering::SeqCst);
    at(&fx, "2026-10-28T09:00:00Z");
    feed(&fx)
        .apply(
            &fx.system_cx(),
            fact(&m, "held", 1, "2026-10-27T10:00:00Z", &json!({})),
        )
        .await
        .unwrap();
    let queued: i64 = fx
        .scalar("SELECT count(*) FROM jobs.job WHERE kind = 'crm.complete_task'")
        .await;
    assert_eq!(queued, 1);
    // Before the worker runs, the user changes the open task into a follow-up.
    fx.service
        .set_next_action(&fx.cx(member(1)), "D-1", set_kind("follow_up", "r2"))
        .await
        .unwrap();
    fx.run_jobs(true).await;
    assert!(completed(&script).is_empty(), "the follow-up stays open");
}

/// A deal close that completes next actions is not swallowed by the
/// pending meeting completion of the same task.
#[tokio::test]
async fn closing_the_deal_completes_a_follow_up_whose_meeting_completion_was_pending() {
    let (fx, script, m) = with_next_action("meeting").await;
    script
        .apply_updates
        .store(true, std::sync::atomic::Ordering::SeqCst);
    at(&fx, "2026-10-28T09:00:00Z");
    feed(&fx)
        .apply(
            &fx.system_cx(),
            fact(&m, "held", 1, "2026-10-27T10:00:00Z", &json!({})),
        )
        .await
        .unwrap();
    fx.service
        .set_next_action(&fx.cx(member(1)), "D-1", set_kind("follow_up", "r2"))
        .await
        .unwrap();
    fx.service
        .close_deal(
            &fx.cx(member(1)),
            "D-1",
            cmd(json!({"outcome": "won", "next_actions": "complete"})),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(true).await;
    assert_eq!(completed(&script), ["T-1"]);
}
