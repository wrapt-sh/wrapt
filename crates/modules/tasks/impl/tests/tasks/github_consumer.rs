//! The `tasks.github` consumer (plan D6): links, status rules, tombstones, actor, activity.
use crate::support::{
    github::{G, Link, envelope},
    member, user,
};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_tasks_api::Mode;

fn key(task: &wrapt_tasks_api::Task) -> &str {
    &task.key
}

#[test]
fn the_consumer_listens_to_both_synced_events() {
    let spec = wrapt_tasks::github_consumer(wrapt_tasks::LateTasks::new());
    assert_eq!(spec.name, "tasks.github");
    assert!(matches!(
        spec.filter,
        wrapt_events::EventFilter::Types(ref t)
            if t == &["integrations.github_pull_request.synced", "integrations.github_branch.synced"]
    ));
}

#[tokio::test]
async fn an_opened_pull_request_links_the_task_and_moves_it_to_in_review() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    let id = g.emit(&G::item("pr_opened", &[key(&t)], &json!({}))).await;
    g.drain().await;
    assert_eq!(g.status(key(&t)).await, "in_review");
    assert_eq!(
        g.links(&t).await,
        [Link {
            kind: "pr".into(),
            number: Some(418),
            state: "open".into(),
            closing: true,
            source: "title".into(),
            removed: None,
            attention: false,
            explicit: false
        }]
    );
    let added = g.payloads("tasks.code_link.added").await;
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["link"]["repo_full_name"], "acme-example/app");
    assert_eq!(added[0]["delivery_id"], "delivery-opened");
    let status = g.payloads("tasks.task.status_changed").await;
    assert_eq!(status.len(), 1);
    assert_eq!(status[0]["from"], "todo");
    assert_eq!(status[0]["to"], "in_review");
    let cause = &status[0]["cause"];
    assert_eq!(cause["kind"], "github");
    assert_eq!(cause["rule"], "in_review");
    assert_eq!(cause["event"], "opened");
    assert_eq!(cause["number"], 418);
    assert_eq!(cause["by_login"], "maya-example");
    // Actor and causation: integration/github, the system user (no people mapping), caused by
    // the synced event.
    for kind in [
        "tasks.code_link.added",
        "tasks.task.updated",
        "tasks.task.status_changed",
    ] {
        let rows = g.fx.events(kind).await;
        let row = rows.last().unwrap();
        let actor: Value = row.get("actor");
        assert_eq!(actor["type"], "integration", "{kind}");
        assert_eq!(actor["integration"], "github", "{kind}");
        assert_eq!(
            actor["user_id"],
            json!(SYSTEM_USER_ID.to_string()),
            "{kind}"
        );
        let causation: Option<uuid::Uuid> = row.get("causation_id");
        assert_eq!(causation, Some(id.as_uuid()), "{kind}");
    }
}

#[tokio::test]
async fn the_actor_is_the_mapped_sender_else_the_mapped_author_else_the_system_user() {
    let g = G::new().await;
    g.set_people(json!({"people": {"maya-example": "@user1", "mo-example": "@user2"}}))
        .await;
    let a = g.task("First").await;
    let b = g.task_in("Second", "in_progress").await;
    let c = g.task("Third").await;
    g.send("pr_opened", &[key(&a)], json!({})).await;
    g.send(
        "pr_review_requested",
        &[key(&b)],
        json!({"number": 419, "sender_login": "mo-example", "author_login": "maya-example"}),
    )
    .await;
    g.send(
        "pr_opened",
        &[key(&c)],
        json!({"number": 420, "sender_login": "stranger-example", "author_login": "mo-example"}),
    )
    .await;
    let actors: Vec<Value> =
        g.fx.events("tasks.task.status_changed")
            .await
            .iter()
            .map(|r| r.get::<Value, _>("actor")["user_id"].clone())
            .collect();
    assert_eq!(
        actors,
        [
            json!(user(1).to_string()),
            json!(user(2).to_string()),
            json!(user(2).to_string())
        ]
    );
    let payloads = g.payloads("tasks.task.status_changed").await;
    assert_eq!(payloads[0]["cause"]["by_handle"], "@user1");
    assert_eq!(
        payloads[0]["cause"]["by_user_id"],
        json!(user(1).to_string())
    );
    // The cause names the login shown; the actor falls back to the author.
    assert_eq!(payloads[2]["cause"]["by_login"], "stranger-example");
    assert!(payloads[2]["cause"].get("by_handle").is_none());
}

#[tokio::test]
async fn a_draft_pull_request_starts_the_work_and_ready_for_review_reviews_it() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened_draft", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "in_progress");
    assert_eq!(g.only_link(&t).await.state, "draft");
    g.send("pr_ready_for_review", &[key(&t)], json!({"draft": false}))
        .await;
    assert_eq!(g.status(key(&t)).await, "in_review");
    assert_eq!(g.only_link(&t).await.state, "open");
    let states = g.payloads("tasks.code_link.state_changed").await;
    assert_eq!(
        (states[0]["from"].clone(), states[0]["to"].clone()),
        (json!("draft"), json!("open"))
    );
}

#[tokio::test]
async fn a_review_request_moves_a_task_in_progress_to_in_review() {
    let g = G::new().await;
    let t = g.task_in("Add widget", "in_progress").await;
    g.send("pr_review_requested", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "in_review");
    let status = g.payloads("tasks.task.status_changed").await;
    assert_eq!(status[0]["cause"]["event"], "review_requested");
}

#[tokio::test]
async fn a_merge_into_the_default_branch_completes_the_task() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send("pr_merged", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "done");
    assert_eq!(g.only_link(&t).await.state, "merged");
    let status = g.payloads("tasks.task.status_changed").await;
    assert_eq!(status.len(), 2);
    assert_eq!(status[1]["cause"]["rule"], "done");
    assert_eq!(status[1]["cause"]["event"], "merged");
}

#[tokio::test]
async fn a_merge_into_another_branch_does_not_complete_the_task() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send("pr_merged_release", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "in_review");
    assert_eq!(g.only_link(&t).await.state, "merged");
}

#[tokio::test]
async fn a_merge_does_not_complete_a_task_while_another_closing_pull_request_is_open() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send(
        "pr_opened",
        &[key(&t)],
        json!({"number": 419, "updated_at": "2026-10-27T10:02:00Z"}),
    )
    .await;
    g.send("pr_merged", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "in_review");
}

#[tokio::test]
async fn closing_without_merge_raises_the_notice_unless_another_pull_request_is_open() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send("pr_closed", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "in_review");
    let link = g.only_link(&t).await;
    assert_eq!((link.state.as_str(), link.attention), ("closed", true));
    let states = g.payloads("tasks.code_link.state_changed").await;
    assert_eq!(states.last().unwrap()["closed_unmerged_notice"], true);

    let u = g.task("Other").await;
    g.send("pr_opened", &[key(&u)], json!({"number": 500}))
        .await;
    g.send(
        "pr_opened",
        &[key(&u)],
        json!({"number": 501, "updated_at": "2026-10-27T10:02:00Z"}),
    )
    .await;
    g.send("pr_closed", &[key(&u)], json!({"number": 500}))
        .await;
    assert_eq!(g.status(key(&u)).await, "in_review");
    let closed = g
        .links(&u)
        .await
        .into_iter()
        .find(|l| l.number == Some(500))
        .unwrap();
    assert_eq!((closed.state.as_str(), closed.attention), ("closed", false));
    let states = g.payloads("tasks.code_link.state_changed").await;
    assert_eq!(states.last().unwrap()["closed_unmerged_notice"], false);
}

#[tokio::test]
async fn converting_to_draft_never_moves_a_task_backward() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send("pr_converted_to_draft", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "in_review");
    assert_eq!(g.only_link(&t).await.state, "draft");
}

#[tokio::test]
async fn synchronize_updates_the_link_and_applies_no_rule() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_synchronize", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "todo");
    assert_eq!(g.only_link(&t).await.state, "open");
}

#[tokio::test]
async fn editing_a_key_in_links_it_and_editing_it_out_tombstones_it() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[], json!({"title": "Add widget"}))
        .await;
    assert!(g.links(&t).await.is_empty());
    g.send(
        "pr_opened",
        &[key(&t)],
        json!({"action": "edited", "updated_at": "2026-10-27T10:05:00Z"}),
    )
    .await;
    assert_eq!(g.status(key(&t)).await, "todo", "an edit applies no rule");
    assert_eq!(g.only_link(&t).await.removed, None);
    g.send("pr_edited_without_key", &[], json!({})).await;
    let link = g.only_link(&t).await;
    assert_eq!(link.removed.as_deref(), Some("key_removed"));
    let removed = g.payloads("tasks.code_link.removed").await;
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0]["reason"], "key_removed");
}

#[tokio::test]
async fn a_tombstoned_link_ignores_older_items_and_is_revived_by_a_newer_one() {
    // Review M2.
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send("pr_edited_without_key", &[], json!({})).await;
    assert_eq!(
        g.only_link(&t).await.removed.as_deref(),
        Some("key_removed")
    );
    g.send(
        "pr_synchronize",
        &[key(&t)],
        json!({"updated_at": "2026-10-27T10:20:00Z"}),
    )
    .await;
    assert_eq!(
        g.only_link(&t).await.removed.as_deref(),
        Some("key_removed"),
        "an older item is stale"
    );
    g.send(
        "pr_synchronize",
        &[key(&t)],
        json!({"updated_at": "2026-10-27T10:40:00Z"}),
    )
    .await;
    assert_eq!(g.only_link(&t).await.removed, None);
    assert_eq!(g.payloads("tasks.code_link.added").await.len(), 2);
}

#[tokio::test]
async fn an_unlinked_tombstone_is_never_revived_by_detection_but_follows_the_state() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    sqlx::query(
        "UPDATE tasks.code_link SET removed_at=now(), removed_reason='unlinked' WHERE task_id=$1",
    )
    .bind(t.id.as_uuid())
    .execute(g.fx.test.admin())
    .await
    .unwrap();
    g.send("pr_merged", &[key(&t)], json!({})).await;
    let link = g.only_link(&t).await;
    assert_eq!(
        (link.removed.as_deref(), link.state.as_str()),
        (Some("unlinked"), "merged")
    );
    assert_eq!(
        g.status(key(&t)).await,
        "in_review",
        "removed links trigger nothing"
    );
    assert_eq!(g.payloads("tasks.code_link.added").await.len(), 1);
}

#[tokio::test]
async fn an_explicit_non_closing_link_is_never_made_closing_or_moved() {
    // Review M1.
    let g = G::new().await;
    let t = g.task("Add widget").await;
    sqlx::query("INSERT INTO tasks.code_link (id,task_id,repo_id,repo_full_name,kind,number,branch,url,title,state,closing,source,explicit,created_at,updated_at) VALUES ($1,$2,4242,'acme-example/app','pr',418,'maya/widget','https://github.example/acme-example/app/pull/418','Add widget','open',false,'api',true,now(),now())")
        .bind(uuid::Uuid::now_v7())
        .bind(t.id.as_uuid())
        .execute(g.fx.test.admin())
        .await
        .unwrap();
    g.send(
        "pr_opened",
        &[key(&t)],
        json!({"updated_at": "2026-10-27T10:00:00Z"}),
    )
    .await;
    let link = g.only_link(&t).await;
    assert_eq!(
        (link.closing, link.source.as_str(), link.explicit),
        (false, "api", true)
    );
    assert_eq!(g.status(key(&t)).await, "todo");
    g.send("pr_merged", &[key(&t)], json!({})).await;
    let link = g.only_link(&t).await;
    assert_eq!((link.closing, link.state.as_str()), (false, "merged"));
    assert_eq!(g.status(key(&t)).await, "todo");
    // Not tombstoned when the key leaves the title either.
    g.send(
        "pr_edited_without_key",
        &[],
        json!({"updated_at": "2026-10-27T10:50:00Z"}),
    )
    .await;
    assert_eq!(g.only_link(&t).await.removed, None);
}

#[tokio::test]
async fn a_branch_created_with_the_key_starts_the_work_and_deleting_it_updates_the_state() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("branch_created", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "in_progress");
    let link = g.only_link(&t).await;
    assert_eq!(
        (
            link.kind.as_str(),
            link.state.as_str(),
            link.closing,
            link.source.as_str()
        ),
        ("branch", "active", true, "branch_name")
    );
    let status = g.payloads("tasks.task.status_changed").await;
    assert_eq!(status[0]["cause"]["event"], "branch_created");
    assert_eq!(status[0]["cause"]["rule"], "started");
    g.send("branch_deleted", &[key(&t)], json!({})).await;
    assert_eq!(g.only_link(&t).await.state, "deleted");
    assert_eq!(g.status(key(&t)).await, "in_progress");
}

#[tokio::test]
async fn backfill_and_new_reconcile_links_never_move_tasks() {
    let g = G::new().await;
    let a = g.task("Backfilled").await;
    let b = g.task("Reconciled").await;
    g.send("pr_backfill", &[key(&a)], json!({})).await;
    assert_eq!(g.status(key(&a)).await, "todo");
    assert_eq!(g.only_link(&a).await.state, "open");
    g.send("pr_reconcile_merged", &[key(&b)], json!({"number": 777}))
        .await;
    assert_eq!(g.status(key(&b)).await, "todo");
    assert_eq!(g.only_link(&b).await.state, "merged");
}

#[tokio::test]
async fn reconcile_applies_a_transition_missed_on_a_known_link() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened_draft", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "in_progress");
    g.send("pr_reconcile_merged", &[key(&t)], json!({})).await;
    assert_eq!(g.status(key(&t)).await, "done");
    let status = g.payloads("tasks.task.status_changed").await;
    assert_eq!(status.last().unwrap()["cause"]["event"], "reconciled");
    assert_eq!(status.last().unwrap()["cause"]["rule"], "done");
}

#[tokio::test]
async fn a_stale_item_is_ignored() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send(
        "pr_converted_to_draft",
        &[key(&t)],
        json!({"updated_at": "2026-10-27T09:00:00Z"}),
    )
    .await;
    assert_eq!(g.only_link(&t).await.state, "open");
}

#[tokio::test]
async fn one_pull_request_can_link_and_move_two_tasks() {
    let g = G::new().await;
    let a = g.task("First").await;
    let b = g.task_in("Second", "in_progress").await;
    let title = format!("Fixes {}, {}", key(&a), key(&b));
    g.send("pr_opened", &[], json!({"title": title})).await;
    for t in [&a, &b] {
        assert_eq!(g.status(key(t)).await, "in_review");
        assert_eq!(g.only_link(t).await.number, Some(418));
    }
    assert_eq!(g.payloads("tasks.code_link.added").await.len(), 2);
}

#[tokio::test]
async fn suggested_done_and_canceled_tasks_are_linked_but_never_moved() {
    let g = G::new().await;
    let cx = wrapt_core::Ctx::system("meetings", g.fx.clock.clone());
    let mut input = crate::support::create("Suggested fictional task");
    input.mode = Some(Mode::Suggest);
    let suggested = g.fx.service.create(&cx, input).await.unwrap();
    let done = g.task_in("Finished", "done").await;
    let canceled = g.task_in("Dropped", "canceled").await;
    for (n, t) in [&suggested, &done, &canceled].into_iter().enumerate() {
        g.send(
            "pr_opened",
            &[key(t)],
            json!({"number": 600 + n, "updated_at": format!("2026-10-27T10:0{n}:00Z")}),
        )
        .await;
        assert_eq!(g.only_link(t).await.state, "open");
    }
    assert_eq!(g.status(key(&suggested)).await, "suggested");
    assert_eq!(g.status(key(&done)).await, "done");
    assert_eq!(g.status(key(&canceled)).await, "canceled");
}

#[tokio::test]
async fn switches_disable_rules_globally_and_per_repository() {
    let g = G::new().await;
    g.set_people(json!({"rules": {"in_review": false}})).await;
    let a = g.task("Global off").await;
    g.send("pr_opened", &[key(&a)], json!({})).await;
    assert_eq!(g.status(key(&a)).await, "todo");
    assert_eq!(g.only_link(&a).await.state, "open");
    g.set_people(json!({"repos": {"acme-example/app": {"rules": {"in_review": false}}}}))
        .await;
    let b = g.task("Repo off").await;
    g.send("pr_opened", &[key(&b)], json!({"number": 419}))
        .await;
    assert_eq!(g.status(key(&b)).await, "todo");
    g.set_people(json!({})).await;
    let c = g.task("On").await;
    g.send("pr_opened", &[key(&c)], json!({"number": 420}))
        .await;
    assert_eq!(g.status(key(&c)).await, "in_review");
}

#[tokio::test]
async fn activity_summaries_name_the_pull_request() {
    let g = G::new().await;
    g.set_people(json!({"people": {"maya-example": "@user1"}}))
        .await;
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    g.send("pr_merged", &[key(&t)], json!({})).await;
    g.send(
        "pr_edited_without_key",
        &[],
        json!({"updated_at": "2026-10-27T10:50:00Z"}),
    )
    .await;
    let describer = wrapt_tasks::module_events().describer.unwrap();
    let mut summaries = Vec::new();
    for kind in [
        "tasks.code_link.added",
        "tasks.task.updated",
        "tasks.code_link.state_changed",
        "tasks.code_link.removed",
    ] {
        for payload in g.payloads(kind).await {
            for entry in describer.describe(&envelope(kind, payload)) {
                summaries.push(entry.summary);
            }
        }
    }
    assert_eq!(
        summaries,
        [
            "Linked PR #418 in acme-example/app",
            "Moved to In review: PR #418 opened in acme-example/app by @user1",
            "Moved to Done: PR #418 merged in acme-example/app by mo-example",
            "PR #418 merged into main",
            "Unlinked PR #418 in acme-example/app",
        ]
    );
    // Only the three link events with activity produce entries; `updated` has none.
    let updated = g.payloads("tasks.code_link.updated").await;
    assert!(
        updated.is_empty()
            || describer
                .describe(&envelope("tasks.code_link.updated", updated[0].clone()))
                .is_empty()
    );
}

#[tokio::test]
async fn a_title_change_emits_an_updated_event_without_activity() {
    // Review M5.
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.send("pr_synchronize", &[key(&t)], json!({})).await;
    g.send(
        "pr_synchronize",
        &[key(&t)],
        json!({"title": format!("{} Add a better widget", key(&t)), "updated_at": "2026-10-27T10:30:00Z"}),
    )
    .await;
    let updated = g.payloads("tasks.code_link.updated").await;
    assert_eq!(updated.len(), 1);
    assert_eq!(
        updated[0]["changes"]["title"],
        format!("{} Add a better widget", key(&t))
    );
    assert!(g.payloads("tasks.code_link.state_changed").await.is_empty());
    let module = wrapt_tasks::module_events();
    let events = wrapt_events::Events::builder()
        .module(module)
        .build()
        .unwrap();
    let info = events
        .catalog()
        .into_iter()
        .find(|i| i.event_type == "tasks.code_link.updated")
        .unwrap();
    assert!(!info.activity);
}

#[tokio::test]
async fn a_merge_racing_a_manual_move_finishes_without_deadlock() {
    // Review M3.
    let g = G::new().await;
    for round in 0..4 {
        let t = g.task_in(&format!("Racing {round}"), "in_review").await;
        g.send(
            "pr_opened",
            &[key(&t)],
            json!({"number": 900 + round, "updated_at": "2026-10-27T10:00:00Z"}),
        )
        .await;
        g.emit(&G::item(
            "pr_merged",
            &[key(&t)],
            &json!({"number": 900 + round}),
        ))
        .await;
        let cx = g.fx.cx(member(1));
        let mover = g.fx.service.move_task(
            &cx,
            key(&t),
            wrapt_tasks_api::MoveTask {
                status: Some(wrapt_tasks_api::TaskStatus::InProgress),
                ..Default::default()
            },
            None,
        );
        let (_, moved) = tokio::join!(g.drain(), mover);
        moved.unwrap();
        let status = g.status(key(&t)).await;
        assert!(
            ["done", "in_progress"].contains(&status.as_str()),
            "{status}"
        );
        assert_eq!(g.only_link(&t).await.state, "merged");
    }
}

#[tokio::test]
async fn a_newer_write_between_the_first_read_and_the_lock_is_not_overwritten() {
    // Review M5: the freshness check also holds against the locked snapshot.
    let g = G::new().await;
    let t = g.task("Fresh").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    let pool = g.fx.test.admin().clone();
    let hook: std::sync::Arc<
        dyn Fn() -> futures_core::future::BoxFuture<'static, ()> + Send + Sync,
    > = std::sync::Arc::new(move || {
        let pool = pool.clone();
        Box::pin(async move {
            sqlx::query("UPDATE tasks.code_link SET state='merged', provider_updated_at='2026-10-27T12:00:00Z'")
                .execute(&pool)
                .await
                .unwrap();
        })
    });
    wrapt_tasks::set_after_first_read(Some(hook));
    // An older event (10:35) than the manual write (12:00) that lands mid-flight.
    g.send("pr_closed", &[key(&t)], json!({})).await;
    wrapt_tasks::set_after_first_read(None);
    let link = g.only_link(&t).await;
    assert_eq!(link.state, "merged");
    let mark: String = sqlx::query_scalar("SELECT provider_updated_at::text FROM tasks.code_link")
        .fetch_one(g.fx.test.admin())
        .await
        .unwrap();
    assert!(mark.starts_with("2026-10-27 12:00:00"), "{mark}");
}

// OB3: a person's own GitHub connection attributes the automation (plan D5/D6).

#[tokio::test]
async fn an_own_connection_attributes_the_actor_and_who_without_an_admin_mapping() {
    let g = G::new().await;
    g.fx.github.set_user("Maya-Example", user(4).into());
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    let rows = g.fx.events("tasks.task.status_changed").await;
    let actor: Value = rows[0].get("actor");
    assert_eq!(actor["user_id"], json!(user(4).to_string()));
    let cause = &g.payloads("tasks.task.status_changed").await[0]["cause"];
    assert_eq!(cause["by_user_id"], json!(user(4).to_string()));
    // The handle is the person's own, so "@handle" in the activity text stays right.
    assert_eq!(cause["by_handle"], "@user4");
}

#[tokio::test]
async fn when_both_mappings_disagree_the_own_connection_wins() {
    let g = G::new().await;
    g.set_people(json!({"people": {"maya-example": "@user5"}}))
        .await;
    g.fx.github.set_user("maya-example", user(4).into());
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    let cause = &g.payloads("tasks.task.status_changed").await[0]["cause"];
    assert_eq!(cause["by_user_id"], json!(user(4).to_string()));
    assert_eq!(cause["by_handle"], "@user4");
}

#[tokio::test]
async fn without_an_own_connection_the_admin_mapping_applies_as_before() {
    let g = G::new().await;
    g.set_people(json!({"people": {"maya-example": "@user5"}}))
        .await;
    // A connection of somebody else's login does not matter; an empty answer (revoked) too.
    g.fx.github.set_user("someone-else-example", user(4).into());
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    let cause = &g.payloads("tasks.task.status_changed").await[0]["cause"];
    assert_eq!(cause["by_user_id"], json!(user(5).to_string()));
    assert_eq!(cause["by_handle"], "@user5");
}

#[tokio::test]
async fn sender_and_author_are_read_in_one_batched_call_and_the_sender_wins() {
    let g = G::new().await;
    g.fx.github.set_user("mo-example", user(2).into());
    g.fx.github.set_user("maya-example", user(4).into());
    let t = g.task("Add widget").await;
    g.send(
        "pr_opened",
        &[key(&t)],
        json!({"sender_login": "mo-example", "author_login": "maya-example"}),
    )
    .await;
    let calls = g.fx.github.user_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].len(), 2);
    let rows = g.fx.events("tasks.task.status_changed").await;
    let actor: Value = rows[0].get("actor");
    assert_eq!(actor["user_id"], json!(user(2).to_string()));
}

#[tokio::test]
async fn a_failing_mapping_read_is_retried_and_then_attributes_correctly() {
    let g = G::new().await;
    g.fx.github.set_user("maya-example", user(4).into());
    g.fx.github.fail_users_next(2);
    let t = g.task("Add widget").await;
    g.send("pr_opened", &[key(&t)], json!({})).await;
    assert!(g.fx.github.user_calls().len() >= 3);
    let rows = g.fx.events("tasks.task.status_changed").await;
    let actor: Value = rows[0].get("actor");
    assert_eq!(actor["user_id"], json!(user(4).to_string()));
}
