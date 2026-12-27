//! The `crm.tasks` consumer and the next-action mirror against the real Tasks service
//! (CC4 E2, D8; reviews M1 and B2).
use super::fixture::World;
use crate::support::MAYA;
use serde_json::{Value, json};
use sqlx::Row;

fn sales(title: &str, deal: &str, kind: &str, due: &str) -> Value {
    json!({
        "title": title, "type": "sales", "due_date": due,
        "custom": {"next_action_kind": kind},
        "source": {"ref": deal}
    })
}

async fn world() -> World {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    w
}

async fn patch(w: &World, key: &str, body: Value) -> Value {
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/tasks/{key}",
            &format!("/api/v1/tasks/{key}"),
            Some(body),
        )
        .await;
    assert_eq!(s, 200, "{key}: {b}");
    b
}

async fn post(w: &World, key: &str, action: &str, body: Option<Value>) -> Value {
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            &format!("/api/v1/tasks/{{key}}:{action}"),
            &format!("/api/v1/tasks/{key}:{action}"),
            body,
        )
        .await;
    assert_eq!(s, 200, "{key}:{action}: {b}");
    b
}

async fn linked(w: &World) -> Vec<(String, String, Option<String>, Option<String>, i64, bool)> {
    sqlx::query(
        "SELECT task_key, status, next_action_kind, due_date::text AS due, task_version, suggested \
         FROM crm.linked_task ORDER BY task_key",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get("task_key"),
            r.get("status"),
            r.get("next_action_kind"),
            r.get("due"),
            r.get("task_version"),
            r.get("suggested"),
        )
    })
    .collect()
}

async fn mirror(w: &World) -> (Option<String>, Option<String>, Option<String>) {
    let r = sqlx::query(
        "SELECT next_action_key, next_action_kind, next_action_due::text AS due FROM crm.deal WHERE number = 1",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    (
        r.get("next_action_key"),
        r.get("next_action_kind"),
        r.get("due"),
    )
}

#[tokio::test]
async fn a_task_made_outside_the_crm_is_projected_and_shown_with_one_change_event() {
    let w = world().await;
    w.task(sales("Call Jonas", "D-1", "follow_up", "2026-11-05"))
        .await;
    assert!(w.deal_of(&w.tom, "D-1").await["next_action"].is_null());
    w.drain().await;
    let na = &w.deal_of(&w.tom, "D-1").await["next_action"];
    assert_eq!(na["task_key"], "T-1");
    assert_eq!(na["kind"], "follow_up");
    assert_eq!(na["due"], "2026-11-05");
    assert_eq!(na["suggested"], false);
    assert_eq!(
        w.event_payloads("crm.deal.next_action_changed").await,
        [json!({"deal": "D-1"})]
    );
    // A replay of the consumer changes nothing: rows, mirror and events stay as they were.
    let rows = linked(&w).await;
    let events = w.event_payloads("crm.deal.next_action_changed").await.len();
    let report =
        wrapt_testkit::events::replay(&w.t.app.platform.events, &w.t.app.platform.db, "crm.tasks")
            .await
            .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert!(report.handled["crm.tasks"] >= 1);
    assert_eq!(linked(&w).await, rows);
    assert_eq!(
        w.event_payloads("crm.deal.next_action_changed").await.len(),
        events
    );
}

#[tokio::test]
async fn reversed_delivery_and_sibling_events_converge_on_the_current_task() {
    let w = world().await;
    w.task(sales("Call Jonas", "D-1", "follow_up", "2026-11-05"))
        .await;
    patch(&w, "T-1", json!({"due_date": "2026-11-20"})).await; // version 2
    patch(
        &w,
        "T-1",
        json!({"custom": {"next_action_kind": "meeting"}}),
    )
    .await; // version 3
    // The change of version 3 is delivered before the change of version 2.
    let updates: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT id FROM events.outbox WHERE type = 'tasks.task.updated' ORDER BY occurred_at, id",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(updates.len(), 2);
    for (id, at) in [
        (updates[0], "2030-01-02T00:00:00Z"),
        (updates[1], "2030-01-01T00:00:00Z"),
    ] {
        sqlx::query("UPDATE events.outbox SET occurred_at = $2::timestamptz WHERE id = $1")
            .bind(id)
            .bind(at)
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    w.drain().await;
    let order: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT id FROM events.outbox WHERE type = 'tasks.task.updated' ORDER BY feed_seq",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(order, [updates[1], updates[0]], "delivered in reverse");
    let version: i64 = sqlx::query_scalar("SELECT version FROM tasks.task WHERE number = 1")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(version, 3);
    assert_eq!(
        linked(&w).await,
        [(
            "T-1".into(),
            "todo".into(),
            Some("meeting".into()),
            Some("2026-11-20".into()),
            3,
            false
        )]
    );
    assert_eq!(
        mirror(&w).await,
        (
            Some("T-1".into()),
            Some("meeting".into()),
            Some("2026-11-20".into())
        )
    );
    // One update that moves several fields emits sibling events at one version.
    let count = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM events.outbox WHERE type LIKE 'tasks.task.%'",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
    };
    let before = count().await;
    patch(
        &w,
        "T-1",
        json!({"status": "in_progress", "due_date": "2026-11-25"}),
    )
    .await;
    assert!(
        count().await - before >= 2,
        "an update emits sibling events at version 4"
    );
    w.drain().await;
    let row = &linked(&w).await[0];
    assert_eq!(
        (row.1.as_str(), row.3.as_deref(), row.4),
        ("in_progress", Some("2026-11-25"), 4)
    );
    // A stored version at or above the snapshot's wins: the projection only moves forward.
    sqlx::query("UPDATE crm.linked_task SET task_version = 99, due_date = '2031-01-01'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    patch(&w, "T-1", json!({"due_date": "2026-12-01"})).await; // version 5
    w.drain().await;
    let row = &linked(&w).await[0];
    assert_eq!((row.3.as_deref(), row.4), (Some("2031-01-01"), 99));
}

#[tokio::test]
async fn a_task_narrowed_after_projection_disappears_for_non_readers_everywhere() {
    let w = world().await;
    w.task(sales("Call Jonas", "D-1", "follow_up", "2026-11-05"))
        .await;
    w.drain().await;
    assert_eq!(
        w.deal_of(&w.tom, "D-1").await["next_action"]["task_key"],
        "T-1"
    );
    post(
        &w,
        "T-1",
        "setVisibility",
        Some(json!({"visibility": "restricted", "principals": [MAYA]})),
    )
    .await;
    w.drain().await;
    // Tom no longer sees it on the deal, the company, the board, the filters, or the card.
    assert!(w.deal_of(&w.tom, "D-1").await["next_action"].is_null());
    let (_, company) = w
        .get(&w.tom, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert!(company["deal"]["next_action"].is_null(), "{company}");
    let board = |who| {
        let w = &w;
        async move {
            w.get(
                who,
                "/api/v1/crm/pipelines/{slug}/board",
                "/api/v1/crm/pipelines/sales/board",
            )
            .await
            .1
        }
    };
    let find = |board: &Value| {
        board["stages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| c["cards"].as_array().unwrap().clone())
            .find(|c| c["deal"] == "D-1")
            .unwrap()
    };
    assert!(find(&board(&w.tom).await)["next_action"].is_null());
    assert_eq!(
        find(&board(&w.maya).await)["next_action"]["task_key"],
        "T-1"
    );
    for (q, tom, maya) in [
        ("has_next_action:true", 0, 1),
        ("next_action_kind:follow_up", 0, 1),
        ("next_action_due%3C2026-12-01", 0, 1),
    ] {
        for (who, expected) in [(&w.tom, tom), (&w.maya, maya)] {
            let (s, b) = w
                .get(who, "/api/v1/deals", &format!("/api/v1/deals?q={q}"))
                .await;
            assert_eq!(s, 200, "{b}");
            assert_eq!(b["items"].as_array().unwrap().len(), expected, "{q}: {b}");
        }
    }
    // No CRM event, facet or activity entry carries the task's key, kind or due date.
    let leaks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type LIKE 'crm.%' AND \
         (payload::text ~ 'T-[0-9]+|follow_up|2026-11-05' OR facets::text ~ 'T-[0-9]+|follow_up|2026-11-05')",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(leaks, 0);
    let activity: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.activity a JOIN events.outbox o ON o.id = a.event_id \
         WHERE o.type LIKE 'crm.%' AND (a.summary ~ 'T-[0-9]+|follow_up|2026-11-05' OR a.data::text ~ 'T-[0-9]+|follow_up|2026-11-05')",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(activity, 0);
}

#[tokio::test]
async fn the_earliest_due_task_wins_and_completion_cancellation_archive_and_delete_move_the_mirror()
{
    let w = world().await;
    w.task(sales("Later", "D-1", "meeting", "2026-12-01")).await; // T-1
    w.task(sales("Sooner", "D-1", "follow_up", "2026-11-05"))
        .await; // T-2
    w.drain().await;
    assert_eq!(mirror(&w).await.0.as_deref(), Some("T-2"));
    // Completing the earlier one moves the mirror to the other.
    patch(&w, "T-2", json!({"status": "done"})).await;
    w.drain().await;
    assert_eq!(
        mirror(&w).await,
        (
            Some("T-1".into()),
            Some("meeting".into()),
            Some("2026-12-01".into())
        )
    );
    // Archive and unarchive.
    post(&w, "T-1", "archive", None).await;
    w.drain().await;
    assert_eq!(mirror(&w).await, (None, None, None));
    post(&w, "T-1", "unarchive", None).await;
    w.drain().await;
    assert_eq!(mirror(&w).await.0.as_deref(), Some("T-1"));
    // Cancelling clears it; so does deleting.
    patch(
        &w,
        "T-1",
        json!({"status": "canceled", "cancel_reason": "wont_do"}),
    )
    .await;
    w.drain().await;
    assert_eq!(mirror(&w).await, (None, None, None));
    patch(&w, "T-1", json!({"status": "todo"})).await;
    w.drain().await;
    assert_eq!(mirror(&w).await.0.as_deref(), Some("T-1"));
    let (s, b) = w
        .call(
            &w.maya,
            "DELETE",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1",
            None,
        )
        .await;
    assert!(s == 204 || s == 200, "{s} {b}");
    w.drain().await;
    assert_eq!(mirror(&w).await, (None, None, None));
    assert!(
        linked(&w).await.iter().all(|r| r.0 != "T-1"),
        "the deleted task's row is closed"
    );
}

#[tokio::test]
async fn a_kind_changed_in_place_is_mirrored_and_a_company_task_leaves_the_mirror_alone() {
    let w = world().await;
    w.task(sales("Call Jonas", "D-1", "follow_up", "2026-11-05"))
        .await;
    w.drain().await;
    patch(
        &w,
        "T-1",
        json!({"custom": {"next_action_kind": "meeting"}}),
    )
    .await;
    w.drain().await;
    assert_eq!(
        w.deal_of(&w.maya, "D-1").await["next_action"]["kind"],
        "meeting"
    );
    // A task naming the company but no deal is projected without touching the mirror.
    let before = w.event_payloads("crm.deal.next_action_changed").await.len();
    w.task(json!({"title": "Prepare QBR", "type": "sales", "custom": {"company": "C-1"}}))
        .await;
    w.drain().await;
    let rows = linked(&w).await;
    assert!(rows.iter().any(|r| r.0 == "T-2"), "{rows:?}");
    let via: String = sqlx::query_scalar("SELECT via FROM crm.linked_task WHERE task_key = 'T-2'")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(via, "company_field");
    assert_eq!(mirror(&w).await.0.as_deref(), Some("T-1"));
    assert_eq!(
        w.event_payloads("crm.deal.next_action_changed").await.len(),
        before
    );
    // The deal card counts both open tasks of the company for a reader.
    let (_, cards) = w
        .get(&w.maya, "/api/v1/deals", "/api/v1/deals?q=company:C-1")
        .await;
    assert_eq!(cards["items"][0]["task_count"], 2, "{cards}");
}

#[tokio::test]
async fn a_suggested_task_shows_as_suggested_and_does_not_count_for_hygiene() {
    let w = world().await;
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/tasks",
            "/api/v1/tasks",
            Some(json!({
                "mode": "suggest", "title": "Maybe call Jonas", "type": "sales",
                "due_date": "2026-11-05", "custom": {"next_action_kind": "follow_up"},
                "source": {"ref": "D-1"}, "idempotency_key": "fixture:1"
            })),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    w.drain().await;
    let na = &w.deal_of(&w.maya, "D-1").await["next_action"];
    assert_eq!(na["suggested"], true, "{na}");
    let since: Option<String> =
        sqlx::query_scalar("SELECT no_next_action_since::text FROM crm.deal WHERE number = 1")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert!(
        since.is_some(),
        "a suggestion is not an accepted next action"
    );
    // Accepting it makes it count.
    post(&w, "T-1", "accept", Some(json!({}))).await;
    w.drain().await;
    let since: Option<String> =
        sqlx::query_scalar("SELECT no_next_action_since::text FROM crm.deal WHERE number = 1")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert!(since.is_none());
    assert_eq!(
        w.deal_of(&w.maya, "D-1").await["next_action"]["suggested"],
        false
    );
}
