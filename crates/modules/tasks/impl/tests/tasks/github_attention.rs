//! The R4 notice (plan D8): `tasks.pr_closed_unmerged` is raised once when the task-level
//! predicate P turns true and resolved exactly when it turns false.
use crate::support::{github::G, member, user};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_shell_api::{ConditionItem, EventView, InboxDraft};
use wrapt_tasks_api::{TaskPatch, TaskStatus};

const KIND: &str = "tasks.pr_closed_unmerged";

fn key(task: &wrapt_tasks_api::Task) -> &str {
    &task.key
}

/// A task assigned to user 2 (or nobody).
async fn assigned(g: &G, title: &str, assignee: Option<u128>) -> wrapt_tasks_api::Task {
    let input = serde_json::from_value(json!({
        "title": title, "type": "dev", "status": "todo",
        "assignee_id": assignee.map(|n| user(n).to_string()),
    }))
    .unwrap();
    g.fx.service
        .create(&g.fx.cx(member(1)), input)
        .await
        .unwrap()
}

/// The stored events of a type as the Inbox describers see them.
async fn views(g: &G, kind: &str) -> Vec<EventView> {
    g.fx.events(kind)
        .await
        .iter()
        .map(|r| EventView {
            event_type: kind.into(),
            schema_version: 1,
            occurred_at: r.get("occurred_at"),
            actor: serde_json::from_value(r.get::<Value, _>("actor")).unwrap(),
            subject_ref: r.get::<String, _>("subject_ref").parse().unwrap(),
            subject_id: r.get("subject_id"),
            subject_version: None,
            payload: r.get("payload"),
            facets: r
                .get::<Option<Value>, _>("facets")
                .and_then(|v| v.as_object().cloned()),
        })
        .collect()
}

/// Every draft of the pull-request notice the stored events call for.
async fn drafts(g: &G) -> Vec<InboxDraft> {
    let mut out = Vec::new();
    for ev in views(g, "tasks.code_link.state_changed").await {
        for (kind, describer) in wrapt_tasks::inbox_describers() {
            if kind == ev.event_type {
                out.extend(
                    describer
                        .describe(&ev)
                        .into_iter()
                        .filter(|d| d.type_id == KIND),
                );
            }
        }
    }
    out
}

async fn cleared(g: &G) -> Vec<Value> {
    g.payloads("tasks.code_link.attention_cleared").await
}

async fn attention_rows(g: &G, task: &wrapt_tasks_api::Task) -> Vec<i32> {
    sqlx::query("SELECT number FROM tasks.code_link WHERE task_id=$1 AND attention ORDER BY number")
        .bind(task.id.as_uuid())
        .fetch_all(g.fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get("number"))
        .collect()
}

/// A task in review whose only pull request was closed without merging.
async fn closed(g: &G) -> wrapt_tasks_api::Task {
    let t = assigned(g, "Add widget", Some(2)).await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send("pr_closed", &[key(&t)], json!({})).await;
    t
}

#[tokio::test]
async fn closing_the_only_pull_request_raises_exactly_one_notice_for_the_assignee() {
    let g = G::new().await;
    let t = closed(&g).await;
    assert_eq!(g.status(key(&t)).await, "in_review");
    assert_eq!(attention_rows(&g, &t).await, [418]);
    let drafts = drafts(&g).await;
    assert_eq!(drafts.len(), 1, "{drafts:?}");
    let d = &drafts[0];
    assert_eq!(d.recipients, [user(2)]);
    assert_eq!(
        d.title,
        "PR #418 in acme-example/app was closed without merging"
    );
    assert_eq!(
        d.subject_ref.as_ref().map(ToString::to_string),
        Some(t.key.clone())
    );
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(format!("pr_closed_unmerged:{}", t.id.as_uuid()).as_str())
    );
    assert_eq!(d.primary_action, wrapt_shell_api::PrimaryAction::Open);
    assert!(cleared(&g).await.is_empty());
}

#[tokio::test]
async fn an_unassigned_task_raises_no_item() {
    let g = G::new().await;
    let t = assigned(&g, "Nobody's", None).await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send("pr_closed", &[key(&t)], json!({})).await;
    assert_eq!(attention_rows(&g, &t).await, [418]);
    assert!(drafts(&g).await.is_empty());
}

#[tokio::test]
async fn a_second_closed_pull_request_does_not_raise_a_second_notice() {
    let g = G::new().await;
    let t = assigned(&g, "Two PRs", Some(2)).await;
    g.send("pr_opened", &[key(&t)], json!({"number": 500}))
        .await;
    g.send(
        "pr_opened",
        &[key(&t)],
        json!({"number": 501, "updated_at": "2026-10-27T10:02:00Z"}),
    )
    .await;
    // 500 closes while 501 is open: no notice. 501 closes last: the one notice.
    g.send("pr_closed", &[key(&t)], json!({"number": 500}))
        .await;
    assert!(drafts(&g).await.is_empty());
    g.send("pr_closed", &[key(&t)], json!({"number": 501}))
        .await;
    assert_eq!(drafts(&g).await.len(), 1);
    assert_eq!(attention_rows(&g, &t).await, [501]);
    // The same state delivered again changes nothing.
    g.send("pr_closed", &[key(&t)], json!({"number": 501}))
        .await;
    assert_eq!(drafts(&g).await.len(), 1);
}

#[tokio::test]
async fn reopening_the_pull_request_clears_the_attention() {
    let g = G::new().await;
    let t = closed(&g).await;
    g.send(
        "pr_opened",
        &[key(&t)],
        json!({"action": "reopened", "updated_at": "2026-10-27T10:40:00Z"}),
    )
    .await;
    assert_eq!(g.status(key(&t)).await, "in_review");
    assert!(attention_rows(&g, &t).await.is_empty());
    let cleared = cleared(&g).await;
    assert_eq!(cleared.len(), 1);
    assert_eq!(cleared[0]["reason"], "reopened");
    assert!(cleared[0]["link_id"].as_str().is_some());
    // Closing it again raises a fresh notice.
    g.send(
        "pr_closed",
        &[key(&t)],
        json!({"updated_at": "2026-10-27T10:45:00Z"}),
    )
    .await;
    assert_eq!(drafts(&g).await.len(), 2);
    assert_eq!(attention_rows(&g, &t).await, [418]);
}

#[tokio::test]
async fn linking_another_open_closing_pull_request_clears_the_attention() {
    let g = G::new().await;
    let t = closed(&g).await;
    g.send(
        "pr_opened",
        &[key(&t)],
        json!({"number": 419, "updated_at": "2026-10-27T10:50:00Z"}),
    )
    .await;
    assert!(attention_rows(&g, &t).await.is_empty());
    let cleared = cleared(&g).await;
    assert_eq!(cleared.len(), 1);
    assert_eq!(cleared[0]["reason"], "open_pr");
    assert_eq!(g.status(key(&t)).await, "in_review");
}

#[tokio::test]
async fn a_flagged_pull_request_whose_key_is_removed_clears_the_attention() {
    let g = G::new().await;
    let t = closed(&g).await;
    g.send(
        "pr_edited_without_key",
        &[],
        json!({"state": "closed", "updated_at": "2026-10-27T10:40:00Z"}),
    )
    .await;
    let links = g.links(&t).await;
    assert_eq!(links[0].removed.as_deref(), Some("key_removed"));
    assert!(attention_rows(&g, &t).await.is_empty());
    let cleared = cleared(&g).await;
    assert_eq!(cleared.len(), 1);
    assert_eq!(cleared[0]["reason"], "unlinked");
}

#[tokio::test]
async fn a_status_change_resolves_through_status_changed_and_emits_no_attention_cleared() {
    let g = G::new().await;
    let t = closed(&g).await;
    g.fx.service
        .update(
            &g.fx.cx(member(1)),
            key(&t),
            TaskPatch {
                status: Some(TaskStatus::InProgress),
                ..TaskPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let moves = g.payloads("tasks.task.status_changed").await;
    assert_eq!(moves.last().unwrap()["from"], "in_review");
    assert!(cleared(&g).await.is_empty());
    // The stale flag is dropped silently by the next write to the task's links.
    g.send(
        "pr_closed",
        &[key(&t)],
        json!({"title": "{KEY} Add widget v2".replace("{KEY}", key(&t)), "updated_at": "2026-10-27T10:50:00Z"}),
    )
    .await;
    assert!(attention_rows(&g, &t).await.is_empty());
    assert!(cleared(&g).await.is_empty());
}

#[tokio::test]
async fn the_condition_check_evaluates_the_predicate() {
    let g = G::new().await;
    let late = wrapt_tasks::LateTasks::new();
    assert!(late.set(g.fx.deps.clone()));
    let checks = wrapt_tasks::condition_checks(late);
    let check = &checks.iter().find(|(k, _)| *k == KIND).unwrap().1;
    let t = closed(&g).await;
    let item = ConditionItem {
        type_id: KIND.into(),
        subject_ref: Some(t.key.parse().unwrap()),
        source_ref: None,
        dedupe_key: Some(format!("pr_closed_unmerged:{}", t.id.as_uuid())),
    };
    assert!(check.still_true(&g.fx.cx(member(2)), &item).await);
    // Not the assignee.
    assert!(!check.still_true(&g.fx.cx(member(1)), &item).await);
    g.send(
        "pr_opened",
        &[key(&t)],
        json!({"action": "reopened", "updated_at": "2026-10-27T10:40:00Z"}),
    )
    .await;
    assert!(!check.still_true(&g.fx.cx(member(2)), &item).await);
    g.send(
        "pr_closed",
        &[key(&t)],
        json!({"updated_at": "2026-10-27T10:45:00Z"}),
    )
    .await;
    assert!(check.still_true(&g.fx.cx(member(2)), &item).await);
    let _: Uuid = t.id.as_uuid();
}

#[tokio::test]
async fn replays_yield_one_notice_and_one_attention_cleared() {
    let g = G::new().await;
    let t = assigned(&g, "Replay", Some(2)).await;
    for payload in [
        G::item("pr_opened", &[key(&t)], &json!({})),
        G::item("pr_closed", &[key(&t)], &json!({})),
        G::item(
            "pr_opened",
            &[key(&t)],
            &json!({"action": "reopened", "updated_at": "2026-10-27T10:40:00Z"}),
        ),
    ] {
        g.emit(&payload).await;
        g.drain().await;
        let once = g.world().await;
        // The same event again, then a new event with the same payload.
        wrapt_testkit::events::replay(&g.events, g.fx.test.db(), "tasks.github")
            .await
            .unwrap();
        assert_eq!(g.world().await, once);
        g.emit(&payload).await;
        g.drain().await;
        assert_eq!(g.world().await, once);
    }
    assert_eq!(drafts(&g).await.len(), 1);
    assert_eq!(cleared(&g).await.len(), 1);
}
