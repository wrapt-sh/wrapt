//! Manual order and relations through the authorized service, on committed transactions.

use crate::support::{Fx, create, member, user};
use serde_json::Value;
use sqlx::Row;
use wrapt_events::AclSnapshot;
use wrapt_tasks_api::*;

#[tokio::test]
async fn concurrent_moves_use_the_current_neighbour_and_leave_room_for_a_third() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut tasks = Vec::new();
    for name in [
        "Bottom",
        "Anchor",
        "First mover",
        "Second mover",
        "Third mover",
    ] {
        tasks.push(fx.service.create(&cx, create(name)).await.unwrap());
    }
    let command = MoveTask {
        after: Some(tasks[1].key.clone()),
        ..Default::default()
    };
    let (a, b) = tokio::join!(
        fx.service
            .move_task(&cx, &tasks[2].key, command.clone(), None),
        fx.service.move_task(&cx, &tasks[3].key, command, None),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.rank, b.rank);
    let (first, second) = if a.rank < b.rank { (a, b) } else { (b, a) };
    assert!(tasks[1].rank < first.rank && second.rank < tasks[0].rank);
    let third = fx
        .service
        .move_task(
            &cx,
            &tasks[4].key,
            MoveTask {
                after: Some(first.key),
                before: Some(second.key),
                status: None,
            },
            None,
        )
        .await
        .unwrap();
    assert!(first.rank < third.rank && third.rank < second.rank);
    let ranks: Vec<String> = sqlx::query_scalar("SELECT rank FROM tasks.task ORDER BY rank")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(ranks.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(fx.events("tasks.task.updated").await.len(), 3);
}

#[tokio::test]
async fn move_validates_anchors_and_runs_workflow_graph_and_due_side_effects() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Moved work")).await.unwrap();
    let mut input = create("Other column");
    input.status = Some(TaskStatus::Backlog);
    let anchor = fx.service.create(&cx, input).await.unwrap();
    for command in [
        MoveTask {
            after: Some(anchor.key.clone()),
            ..Default::default()
        },
        MoveTask {
            before: Some("T-999".into()),
            ..Default::default()
        },
        MoveTask {
            after: Some(task.key.clone()),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            fx.service.move_task(&cx, &task.key, command, None).await,
            Err(TasksError::Invalid(_))
        ));
    }
    let mut private = create("Hidden anchor");
    private.visibility = Some(TaskVisibility::Restricted);
    let hidden = fx.service.create(&cx, private).await.unwrap();
    assert!(matches!(
        fx.service
            .move_task(
                &fx.cx(member(2)),
                &task.key,
                MoveTask {
                    after: Some(hidden.key),
                    ..Default::default()
                },
                None
            )
            .await,
        Err(TasksError::Invalid(_))
    ));
    sqlx::query(
        "UPDATE tasks.task SET due_date='2026-10-20',overdue_notified_for='2026-10-20' WHERE id=$1",
    )
    .bind(task.id.as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let moved = fx
        .service
        .move_task(
            &cx,
            &task.key,
            MoveTask {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(moved.status, TaskStatus::Done);
    assert_eq!(moved.completed_at, Some(cx.now()));
    assert_eq!(fx.events("tasks.task.status_changed").await.len(), 1);
    assert_eq!(fx.events("tasks.task.due_cleared").await.len(), 1);
    let changes: Value = fx.events("tasks.task.updated").await[0].get("payload");
    assert!(changes["changes"].get("rank").is_some());
    assert_eq!(changes["changes"]["status"]["to"], "done");
    let state: String = sqlx::query_scalar("SELECT chip_state FROM graph.entity WHERE id=$1")
        .bind(task.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "done");
    assert!(matches!(
        fx.service
            .move_task(
                &cx,
                &task.key,
                MoveTask {
                    status: Some(TaskStatus::Suggested),
                    ..Default::default()
                },
                None
            )
            .await,
        Err(TasksError::Invalid(_))
    ));
}

#[tokio::test]
async fn relation_kinds_mirror_graph_symmetric_once_duplicate_cancels_and_copies_subscribers() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Source");
    input.assignee_id = Some(user(2));
    let from = fx.service.create(&cx, input).await.unwrap();
    let to = fx.service.create(&cx, create("Target")).await.unwrap();
    let mut relations = Vec::new();
    for kind in [
        RelationKind::Blocks,
        RelationKind::RelatesTo,
        RelationKind::DuplicateOf,
    ] {
        relations.push(
            fx.service
                .add_relation(
                    &cx,
                    &from.key,
                    NewRelation {
                        kind,
                        target: to.key.clone(),
                    },
                    None,
                )
                .await
                .unwrap(),
        );
    }
    let reversed = fx
        .service
        .add_relation(
            &cx,
            &to.key,
            NewRelation {
                kind: RelationKind::RelatesTo,
                target: from.key.clone(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(reversed.id, relations[1].id);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.relation")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 3);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.link WHERE kind IN ('blocks','duplicate_of','relates_to')",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(count, 3);
    let source = fx.service.get(&cx, &from.key).await.unwrap();
    assert_eq!(source.status, TaskStatus::Canceled);
    assert_eq!(source.cancel_reason, Some(CancelReason::Duplicate));
    assert!(
        fx.service
            .get(&fx.cx(member(2)), &to.key)
            .await
            .unwrap()
            .subscribed
    );
    fx.service
        .remove_relation(&cx, &from.key, relations[0].id, None)
        .await
        .unwrap();
    assert_eq!(fx.events("tasks.relation.added").await.len(), 3);
    assert_eq!(fx.events("tasks.relation.removed").await.len(), 1);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.link WHERE kind='blocks'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn relation_events_and_activity_require_both_endpoints() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let from = fx
        .service
        .create(&cx, create("Public source"))
        .await
        .unwrap();
    let mut input = create("Private target");
    input.visibility = Some(TaskVisibility::Restricted);
    let to = fx.service.create(&cx, input).await.unwrap();
    let relation = fx
        .service
        .add_relation(
            &cx,
            &from.key,
            NewRelation {
                kind: RelationKind::Blocks,
                target: to.key.clone(),
            },
            None,
        )
        .await
        .unwrap();
    fx.service
        .remove_relation(&cx, &from.key, relation.id, None)
        .await
        .unwrap();
    for kind in ["tasks.relation.added", "tasks.relation.removed"] {
        let events = fx.events(kind).await;
        assert_eq!(events.len(), 1);
        let expected = AclSnapshot::conjunction(
            &AclSnapshot::org(),
            &AclSnapshot {
                project_id: Some(wrapt_projects_api::DEFAULT_PROJECT_ID),
                also_projects: Vec::new(),
                shared_projects: Vec::new(),
                contacts: Vec::new(),
                besides_contacts: None,
                data_classes: Vec::new(),
                visibility: wrapt_events::Visibility::Restricted,
                principals: to.principals.clone(),
                data_class: None,
            },
        );
        assert_eq!(
            events[0].get::<Value, _>("acl"),
            serde_json::to_value(&expected).unwrap()
        );
        assert_eq!(
            events[0].get::<Value, _>("payload")["acl"],
            crate::support::without_project(serde_json::to_value(expected).unwrap())
        );
    }
    let report = wrapt_testkit::events::drain(&fx.events, fx.test.db())
        .await
        .unwrap();
    assert!(report.parked.values().all(|n| *n == 0));
    // Use the platform's activity-feed Content predicate over the stored entries.
    let p = member(2);
    let predicate = wrapt_authz::visibility_predicate(
        &p,
        "a",
        wrapt_authz::Visible::Content,
        wrapt_authz::ModuleTerm::Fixed("tasks"),
    )
    .unwrap();
    let mut q = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "SELECT count(*) FROM events.activity a WHERE a.kind IN ('relation_added','relation_removed') AND ",
    );
    wrapt_db::fragment::push(&mut q, &predicate);
    let n: i64 = q
        .build_query_scalar()
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.activity WHERE kind IN ('relation_added','relation_removed')",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 2);
}
