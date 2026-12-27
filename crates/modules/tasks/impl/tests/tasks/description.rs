//! Revision history, three-way merge, Markdown mentions and bounded revision-only events.
use crate::support::{Fx, create, member, user};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Actor;
use wrapt_tasks_api::*;

#[tokio::test]
async fn description_edits_support_revisions_above_i32_max() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Fictional revision history");
    input.description_md = Some("First paragraph.\n\nSecond paragraph.\n".into());
    let task = fx.service.create(&cx, input).await.unwrap();
    let base_rev = i64::from(i32::MAX) + 1;
    sqlx::query("UPDATE tasks.task SET description_rev = $2 WHERE id = $1")
        .bind(task.id.as_uuid())
        .bind(base_rev)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let current = fx.service.get(&cx, &task.key).await.unwrap();
    let first = fx
        .service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                base_rev: current.description_rev,
                markdown: "Updated first paragraph.\n\nSecond paragraph.\n".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(first.description_rev, base_rev + 1);
    let merged = fx
        .service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                base_rev: current.description_rev,
                markdown: "First paragraph.\n\nUpdated second paragraph.\n".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(merged.description_rev, base_rev + 2);
    assert_eq!(
        merged.description_md,
        "Updated first paragraph.\n\nUpdated second paragraph.\n"
    );
    let history: Vec<i64> = sqlx::query_scalar(
        "SELECT rev FROM tasks.description_history WHERE task_id = $1 ORDER BY rev",
    )
    .bind(task.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(history, [base_rev, base_rev + 1]);
    let events = fx.events("tasks.task.updated").await;
    assert_eq!(events.len(), 2);
    for (event, from_rev) in events.iter().zip([base_rev, base_rev + 1]) {
        let payload: Value = event.get("payload");
        let decoded: TaskUpdatedV1 = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), payload);
        assert_eq!(
            payload,
            json!({"changes":{"description":{"from_rev":from_rev,"to_rev":from_rev + 1}}})
        );
    }
}

#[tokio::test]
async fn description_fast_path_keeps_history_and_clean_merge_preserves_both_edits() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Description");
    input.description_md = Some("First paragraph.\n\nSecond paragraph.\n".into());
    let task = fx.service.create(&cx, input).await.unwrap();
    let first = fx
        .service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                base_rev: 0,
                markdown: "Updated first paragraph.\n\nSecond paragraph.\n".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(first.description_rev, 1);
    assert_eq!(first.version.get(), 2);
    let second = fx
        .service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                base_rev: 0,
                markdown: "First paragraph.\n\nUpdated second paragraph.\n".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        second.description_md,
        "Updated first paragraph.\n\nUpdated second paragraph.\n"
    );
    assert_eq!(second.description_rev, 2);
    let history: Vec<(i64, String)> = sqlx::query_as(
        "SELECT rev,markdown FROM tasks.description_history WHERE task_id=$1 ORDER BY rev",
    )
    .bind(task.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        history,
        vec![(0, task.description_md), (1, first.description_md)]
    );
    let events = fx.events("tasks.task.updated").await;
    assert_eq!(events.len(), 2);
    for e in events {
        let payload: Value = e.get("payload");
        assert_eq!(payload["changes"].as_object().unwrap().len(), 1);
        assert_eq!(
            payload["changes"]["description"].as_object().unwrap().len(),
            2
        );
        assert!(!payload.to_string().contains("paragraph"));
    }
}

#[tokio::test]
async fn description_size_is_bytes_and_expired_history_cannot_be_used_as_a_base() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Bounded")).await.unwrap();
    let large = fx
        .service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                base_rev: 0,
                markdown: "🦀".repeat(25600),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(large.description_md.len(), 102400);
    assert!(matches!(
        fx.service
            .edit_description(
                &cx,
                &task.key,
                EditDescription {
                    base_rev: 1,
                    markdown: "🦀".repeat(25601)
                },
                None
            )
            .await,
        Err(TasksError::Invalid(_))
    ));
    fx.clock
        .advance(jiff::SignedDuration::from_secs(90 * 86400 + 1));
    assert!(matches!(
        fx.service
            .edit_description(
                &cx,
                &task.key,
                EditDescription {
                    base_rev: 0,
                    markdown: "Expired base".into()
                },
                None
            )
            .await,
        Err(TasksError::VersionConflict { .. })
    ));
    let next = fx
        .service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                base_rev: 1,
                markdown: "Current base".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(next.description_rev, 2);
    let revs: Vec<i64> = sqlx::query_scalar(
        "SELECT rev FROM tasks.description_history WHERE task_id=$1 ORDER BY rev",
    )
    .bind(task.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(revs, vec![1]);
}

#[tokio::test]
async fn description_syncs_entity_and_user_mentions_as_the_viewer_on_every_save() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Mentioning")).await.unwrap();
    let target = fx.service.create(&cx, create("Mentioned")).await.unwrap();
    let mut private = create("Hidden");
    private.visibility = Some(TaskVisibility::Restricted);
    let hidden = fx.service.create(&fx.cx(member(2)), private).await.unwrap();
    fx.service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                base_rev: 0,
                markdown: format!(
                    "[[{}]] [[{}]] @user2 `@user3` fictional@wrapt.example",
                    target.key, hidden.key
                ),
            },
            None,
        )
        .await
        .unwrap();
    let links: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT to_id FROM graph.link WHERE from_id=$1 AND source='mention:description'",
    )
    .bind(task.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(links, vec![target.id.as_uuid()]);
    let events = fx.events("graph.user.mentioned").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get::<Value, _>("payload")["user_id"],
        json!(user(2))
    );
    fx.service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                base_rev: 1,
                markdown: "No mentions".into(),
            },
            None,
        )
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.link WHERE from_id=$1 AND source='mention:description'",
    )
    .bind(task.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(count, 0);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM graph.user_mention WHERE entity_id=$1")
            .bind(task.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn description_person_edit_marks_suggestion_but_producer_and_agent_do_not() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(&cx, create("Suggestion fixture"))
        .await
        .unwrap();
    let producer = Actor::User { user_id: user(1) };
    let suggestion = json!({"v":1,"suggested_by":producer,"assignee_hint":null,"owner_hint":null,"confidence":null,"duplicates":[],"edited_by_person":false,"reminded_at":null,"escalated_at":null});
    sqlx::query("UPDATE tasks.task SET status='suggested',suggestion=$2 WHERE id=$1")
        .bind(task.id.as_uuid())
        .bind(suggestion)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let producer_edit = fx
        .service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                base_rev: 0,
                markdown: "Producer revision".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(!producer_edit.suggestion.unwrap().edited_by_person);
    let agent_edit = fx
        .service
        .edit_description(
            &fx.agent_cx(true),
            &task.key,
            EditDescription {
                base_rev: 1,
                markdown: "Agent revision".into(),
            },
            Some(producer_edit.version),
        )
        .await
        .unwrap();
    assert!(!agent_edit.suggestion.unwrap().edited_by_person);
    let person_edit = fx
        .service
        .edit_description(
            &fx.cx(member(2)),
            &task.key,
            EditDescription {
                base_rev: 2,
                markdown: "Person revision".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(person_edit.suggestion.unwrap().edited_by_person);
}
