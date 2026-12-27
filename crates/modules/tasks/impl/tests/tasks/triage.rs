//! Suggestion triage, merge privacy and thirty-day restoration.
use crate::support::{
    Fx, create, guest,
    http::{Api, ONE, TASKS},
    member, user,
};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Ctx;
use wrapt_tasks_api::*;
fn suggestion() -> CreateTask {
    let mut i = create("Fictional suggestion");
    i.mode = Some(Mode::Suggest);
    i
}

#[tokio::test]
async fn accept_applies_assignee_parent_workflow_and_top_rank_and_source_facets() {
    let fx = Fx::new().await;
    let producer = Ctx::system("meetings", fx.clock.clone());
    let cx = fx.cx(member(1));
    let parent = fx.service.create(&cx, create("Parent")).await.unwrap();
    let mut input = suggestion();
    input.source = Some(serde_json::from_value(json!({"ref":parent.key,"anchor":"#a1"})).unwrap());
    let task = fx.service.create(&producer, input).await.unwrap();
    let task = fx
        .service
        .accept(
            &cx,
            &task.key,
            AcceptSuggestion {
                status: None,
                assignee_id: Some(user(2)),
                parent: Some(parent.key.clone()),
            },
            Some(task.version),
        )
        .await
        .unwrap();
    assert_eq!(task.status, TaskStatus::Todo);
    assert_eq!(task.assignee_id, Some(user(2)));
    assert_eq!(task.parent, Some(parent.key.clone()));
    assert!(task.rank < parent.rank);
    assert_eq!(task.version.get(), 2);
    assert!(
        fx.service
            .get(&fx.cx(member(2)), &task.key)
            .await
            .unwrap()
            .subscribed
    );
    let events = fx.events("tasks.task.suggestion_accepted").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get::<Value, _>("facets")["source_ref"],
        parent.key
    );
    assert_eq!(events[0].get::<i64, _>("subject_version"), 2);
    assert_eq!(fx.events("tasks.task.assigned").await.len(), 1);
    assert!(matches!(
        fx.service
            .accept(&cx, &task.key, AcceptSuggestion::default(), None)
            .await,
        Err(TasksError::Invalid(_))
    ));
}

#[tokio::test]
async fn triage_refuses_guests_invalid_targets_and_suggestion_status_bypasses() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = suggestion();
    input.principals = vec![user(3).as_uuid()];
    let task = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(
        fx.service
            .accept(
                &fx.cx(guest(3)),
                &task.key,
                AcceptSuggestion::default(),
                None
            )
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    for status in [
        TaskStatus::Done,
        TaskStatus::InProgress,
        TaskStatus::Suggested,
    ] {
        assert!(matches!(
            fx.service
                .accept(
                    &cx,
                    &task.key,
                    AcceptSuggestion {
                        status: Some(status),
                        ..Default::default()
                    },
                    None
                )
                .await,
            Err(TasksError::Invalid(_))
        ));
    }
    assert!(matches!(
        fx.service
            .update(
                &cx,
                &task.key,
                TaskPatch {
                    status: Some(TaskStatus::Todo),
                    ..Default::default()
                },
                None
            )
            .await,
        Err(TasksError::Invalid(_))
    ));
    assert!(matches!(
        fx.service
            .move_task(
                &cx,
                &task.key,
                MoveTask {
                    status: Some(TaskStatus::Todo),
                    ..Default::default()
                },
                None
            )
            .await,
        Err(TasksError::Invalid(_))
    ));
    assert!(matches!(
        fx.service
            .dismiss(
                &cx,
                &task.key,
                DismissSuggestion {
                    reason: CancelReason::Stale,
                    merged_into: None
                },
                None
            )
            .await,
        Err(TasksError::Forbidden)
    ));
    assert!(matches!(
        fx.service
            .dismiss(
                &cx,
                &task.key,
                DismissSuggestion {
                    reason: CancelReason::Obsolete,
                    merged_into: None
                },
                None
            )
            .await,
        Err(TasksError::Invalid(_))
    ));
    let results = fx
        .service
        .batch_update(
            &cx,
            serde_json::from_value(json!({"items":[{"key":task.key,"patch":{"status":"todo"}}]}))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(results[0].status, 422);
}

#[tokio::test]
async fn dismiss_merge_emits_reason_only_and_conjunction_relation_and_source_link() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let producer = Ctx::system("meetings", fx.clock.clone());
    let source = fx.service.create(&cx, create("Source")).await.unwrap();
    let mut input = suggestion();
    input.source =
        Some(serde_json::from_value(json!({"ref":source.key,"anchor":"@01:40"})).unwrap());
    let task = fx.service.create(&producer, input).await.unwrap();
    let mut target = create("Restricted target");
    target.visibility = Some(TaskVisibility::Restricted);
    let target = fx.service.create(&cx, target).await.unwrap();
    let dismissed = fx
        .service
        .dismiss(
            &cx,
            &task.key,
            DismissSuggestion {
                reason: CancelReason::Dismissed,
                merged_into: Some(target.key.clone()),
            },
            Some(task.version),
        )
        .await
        .unwrap();
    assert_eq!(dismissed.status, TaskStatus::Canceled);
    assert_eq!(dismissed.cancel_reason, Some(CancelReason::Duplicate));
    assert_eq!(dismissed.archived_at, Some(cx.now()));
    let events = fx.events("tasks.task.suggestion_dismissed").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get::<Value, _>("payload"),
        json!({"reason":"duplicate"})
    );
    assert_eq!(
        events[0].get::<Value, _>("facets")["source_ref"],
        source.key
    );
    let relations = fx.events("tasks.relation.added").await;
    assert_eq!(relations.len(), 1);
    let acl: Value = relations[0].get("acl");
    assert_eq!(acl["visibility"], "restricted");
    assert_eq!(
        relations[0].get::<Value, _>("payload")["acl"],
        crate::support::without_project(acl.clone())
    );
    let edge: (uuid::Uuid, Value) = sqlx::query_as(
        "SELECT to_id,anchor FROM graph.link WHERE from_id=$1 AND kind='created_from'",
    )
    .bind(target.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(edge, (source.id.as_uuid(), json!({"t":100})));
    let relations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.relation WHERE from_id=$1 AND to_id=$2 AND kind='duplicate_of'",
    )
    .bind(task.id.as_uuid())
    .bind(target.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(relations, 1);
}

#[tokio::test]
async fn dismiss_and_restore_routes_reopen_suggestions_only_within_thirty_days() {
    let api = Api::new().await;
    let created = api
        .create(
            "tok-ann",
            json!({"title":"Restore me","mode":"suggest","assignee_hint":user(2)}),
        )
        .await;
    assert_eq!(created.status, 201);
    let dismissed = api
        .call(
            "tok-bob",
            "POST",
            &format!("{ONE}:dismiss"),
            &format!("{TASKS}/T-1:dismiss"),
            &[],
            Some(json!({"reason":"dismissed"})),
        )
        .await;
    assert_eq!(dismissed.status, 200, "{}", dismissed.body);
    assert_eq!(dismissed.body["status"], "canceled");
    let restored = api
        .call(
            "tok-bob",
            "POST",
            &format!("{ONE}:restore"),
            &format!("{TASKS}/T-1:restore"),
            &[],
            None,
        )
        .await;
    assert_eq!(restored.status, 200, "{}", restored.body);
    assert_eq!(restored.body["status"], "suggested");
    assert!(restored.body["cancel_reason"].is_null() && restored.body["archived_at"].is_null());
    let events = api.fx.events("tasks.task.restored").await;
    assert_eq!(events[0].get::<Value, _>("payload")["status"], "suggested");
    assert_eq!(
        events[0].get::<Value, _>("payload")["assignee_hint"],
        json!(user(2))
    );
    let graph: String =
        sqlx::query_scalar("SELECT chip_state FROM graph.entity WHERE number=1 AND prefix='T'")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(graph, "suggested");
    let accepted = api
        .call(
            "tok-bob",
            "POST",
            &format!("{ONE}:accept"),
            &format!("{TASKS}/T-1:accept"),
            &[],
            Some(json!({"status":"backlog"})),
        )
        .await;
    assert_eq!(accepted.status, 200, "{}", accepted.body);
    assert_eq!(accepted.body["status"], "backlog");
    let other = api
        .create("tok-ann", json!({"title":"Expires","mode":"suggest"}))
        .await;
    assert_eq!(other.status, 201);
    api.fx
        .service
        .dismiss(
            &api.fx.cx(member(1)),
            "T-2",
            DismissSuggestion {
                reason: CancelReason::Dismissed,
                merged_into: None,
            },
            None,
        )
        .await
        .unwrap();
    api.fx
        .clock
        .advance(jiff::SignedDuration::from_secs(30 * 86400 + 1));
    assert_eq!(
        api.fx
            .service
            .restore(&api.fx.cx(member(1)), "T-2", None)
            .await
            .unwrap_err(),
        TasksError::NotFound
    );
}

#[tokio::test]
async fn merge_into_the_source_task_does_not_attempt_a_self_link() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let source = fx.service.create(&cx, create("Source task")).await.unwrap();
    let mut input = suggestion();
    input.source = Some(serde_json::from_value(json!({"ref":source.key})).unwrap());
    let task = fx
        .service
        .create(&Ctx::system("meetings", fx.clock.clone()), input)
        .await
        .unwrap();
    let dismissed = fx
        .service
        .dismiss(
            &cx,
            &task.key,
            DismissSuggestion {
                reason: CancelReason::Duplicate,
                merged_into: Some(source.key),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(dismissed.cancel_reason, Some(CancelReason::Duplicate));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.link WHERE from_id=to_id")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(fx.events("tasks.relation.added").await.len(), 1);
}

#[tokio::test]
async fn accepting_an_archived_suggestion_restores_it_to_the_target_column() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(&Ctx::system("meetings", fx.clock.clone()), suggestion())
        .await
        .unwrap();
    fx.service.archive(&cx, &task.key, None).await.unwrap();
    let accepted = fx
        .service
        .accept(&cx, &task.key, AcceptSuggestion::default(), None)
        .await
        .unwrap();
    assert!(accepted.archived_at.is_none());
    assert_eq!(accepted.status, TaskStatus::Todo);
    let state: String = sqlx::query_scalar("SELECT state FROM graph.entity WHERE id=$1")
        .bind(task.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "active");
}
