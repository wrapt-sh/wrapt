//! `changed_since` serves digests: visible rows only, newest first, bounded, live work only.
use crate::support::{Fx, create, member};
use jiff::SignedDuration;
use wrapt_core::Clock;
use wrapt_tasks_api::*;

fn query(fx: &Fx, hours_ago: i64, limit: u32) -> ChangedSince {
    ChangedSince {
        since: fx
            .clock
            .now()
            .as_jiff()
            .checked_sub(SignedDuration::from_hours(hours_ago))
            .unwrap()
            .into(),
        limit,
    }
}

#[tokio::test]
async fn returns_only_rows_the_caller_can_read() {
    let fx = Fx::new().await;
    let owner = fx.cx(member(1));
    let other = fx.cx(member(2));
    fx.service
        .create(&owner, create("Shared work"))
        .await
        .unwrap();
    let mut private = create("Private work");
    private.visibility = Some(TaskVisibility::Restricted);
    let private = fx.service.create(&owner, private).await.unwrap();
    let mine = fx
        .service
        .changed_since(&owner, query(&fx, 1, 50))
        .await
        .unwrap();
    assert_eq!(mine.len(), 2);
    let theirs = fx
        .service
        .changed_since(&other, query(&fx, 1, 50))
        .await
        .unwrap();
    assert_eq!(theirs.len(), 1);
    assert!(theirs.iter().all(|c| c.key != private.key));
    assert_eq!(theirs[0].visibility, TaskVisibility::Org);
    assert_eq!(theirs[0].title, "Shared work");
}

#[tokio::test]
async fn orders_newest_first_and_bounds_the_result() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut keys = Vec::new();
    for n in 0..5 {
        fx.clock.advance(SignedDuration::from_mins(1));
        keys.push(
            fx.service
                .create(&cx, create(&format!("Task {n}")))
                .await
                .unwrap()
                .key,
        );
    }
    let all = fx
        .service
        .changed_since(&cx, query(&fx, 1, 200))
        .await
        .unwrap();
    let got: Vec<_> = all.iter().map(|c| c.key.clone()).collect();
    let mut expected = keys.clone();
    expected.reverse();
    assert_eq!(got, expected);
    let two = fx
        .service
        .changed_since(&cx, query(&fx, 1, 2))
        .await
        .unwrap();
    assert_eq!(
        two.iter().map(|c| c.key.clone()).collect::<Vec<_>>(),
        expected[..2]
    );
    // An edit moves a task to the front and the window excludes older rows.
    fx.clock.advance(SignedDuration::from_mins(1));
    let first = fx.service.get(&cx, &keys[0]).await.unwrap();
    let edited = fx
        .service
        .update(
            &cx,
            &keys[0],
            TaskPatch {
                priority: Some(Priority::High),
                ..Default::default()
            },
            Some(first.version),
        )
        .await
        .unwrap();
    let after = fx
        .service
        .changed_since(&cx, query(&fx, 1, 200))
        .await
        .unwrap();
    assert_eq!(after[0].key, keys[0]);
    assert_eq!(after[0].updated_at, edited.updated_at);
    let narrow = ChangedSince {
        since: edited.updated_at,
        limit: 200,
    };
    let recent = fx.service.changed_since(&cx, narrow).await.unwrap();
    assert_eq!(recent.len(), 1);
}

#[tokio::test]
async fn rejects_a_limit_outside_one_to_two_hundred() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for limit in [0, 201] {
        let error = fx
            .service
            .changed_since(&cx, query(&fx, 1, limit))
            .await
            .unwrap_err();
        assert!(matches!(error, TasksError::Invalid(_)), "{error:?}");
    }
}

#[tokio::test]
async fn skips_archived_deleted_and_suggested_work() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let live = fx.service.create(&cx, create("Live")).await.unwrap();
    let archived = fx.service.create(&cx, create("Archived")).await.unwrap();
    let deleted = fx.service.create(&cx, create("Deleted")).await.unwrap();
    fx.service.archive(&cx, &archived.key, None).await.unwrap();
    fx.service.delete(&cx, &deleted.key, None).await.unwrap();
    let mut suggestion = create("Suggested");
    suggestion.mode = Some(Mode::Suggest);
    fx.service.create(&cx, suggestion).await.unwrap();
    let rows = fx
        .service
        .changed_since(&cx, query(&fx, 1, 50))
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|c| c.key.clone()).collect::<Vec<_>>(),
        vec![live.key]
    );
}

#[tokio::test]
async fn reports_done_work_with_its_category_and_marker() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let made = fx.service.create(&cx, create("Finish it")).await.unwrap();
    let patch = TaskPatch {
        status: Some(TaskStatus::Done),
        ..Default::default()
    };
    fx.service
        .update(&cx, &made.key, patch, Some(made.version))
        .await
        .unwrap();
    let rows = fx
        .service
        .changed_since(&cx, query(&fx, 1, 50))
        .await
        .unwrap();
    assert_eq!(rows[0].status, TaskStatus::Done);
    assert_eq!(rows[0].status_category, StatusCategory::Completed);
    assert!(rows[0].completed_at.is_some());
}

#[tokio::test]
async fn the_kill_switch_refuses_it() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.gate(false).await;
    let error = fx
        .service
        .changed_since(&cx, query(&fx, 1, 50))
        .await
        .unwrap_err();
    assert_eq!(error, TasksError::Disabled);
}
