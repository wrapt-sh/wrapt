//! A9: archive rules and the `ab.tasks` and `ab.meetings` consumers (plan D3, D16).

use sqlx::Row;
use uuid::Uuid;
use wrapt_ab_api::{AbError, ArchiveExperiment, ExperimentStatus};
use wrapt_core::refs::Prefix;
use wrapt_graph::Access;

use crate::registry::errors;
use crate::support::{Fx, admin, guest, member, number_of};

fn waive(reason: &str) -> ArchiveExperiment {
    ArchiveExperiment {
        waive_reason: Some(reason.into()),
    }
}

async fn decided(fx: &Fx) -> String {
    let key = fx.running().await;
    fx.sql(&key, "status = 'decided'").await;
    key
}

#[tokio::test]
async fn archive_needs_a_closed_removal_task_or_a_waiver() {
    let fx = Fx::new().await;
    let key = decided(&fx).await;
    let cx = fx.cx(member(1));
    // Neither a removal task nor a waiver.
    let e = errors(
        fx.service
            .archive(&cx, &key, ArchiveExperiment::default(), None)
            .await
            .unwrap_err(),
    );
    assert_eq!(e[0].pointer, "/waive_reason");
    // An open removal task blocks it.
    let removal = fx.task("todo").await;
    fx.sql(&key, &format!("removal_task_key = '{removal}'"))
        .await;
    let e = errors(
        fx.service
            .archive(&cx, &key, ArchiveExperiment::default(), None)
            .await
            .unwrap_err(),
    );
    assert_eq!(e[0].pointer, "/removal_task");
    // A waiver (with its reason) is enough.
    assert_eq!(
        errors(
            fx.service
                .archive(&cx, &key, waive("  "), None)
                .await
                .unwrap_err()
        )[0]
        .pointer,
        "/waive_reason"
    );
    // Closing the task is enough too.
    fx.tasks.set_status(&removal, "done");
    let e = fx
        .service
        .archive(&cx, &key, ArchiveExperiment::default(), None)
        .await
        .unwrap();
    assert_eq!(e.status, ExperimentStatus::Archived);
    assert!(e.archived_at.is_some());
    assert_eq!(fx.outbox("ab.experiment.archived").await.len(), 1);
    assert_eq!(fx.activity(&key, "ab.experiment.archived").await, 1);
    let chip: Option<String> = sqlx::query_scalar(
        "SELECT chip_state FROM graph.entity WHERE prefix = 'AB' AND number = $1",
    )
    .bind(number_of(&key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(chip.as_deref(), Some("archived"));
    // Archived is final.
    assert_eq!(
        fx.service
            .archive(&cx, &key, waive("again"), None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );

    let key = decided(&fx).await;
    fx.service
        .archive(&cx, &key, waive("Flag is shared with AB-3"), None)
        .await
        .unwrap();
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT removal_waived_reason FROM experiments.experiment WHERE number = $1",
    )
    .bind(number_of(&key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(reason.as_deref(), Some("Flag is shared with AB-3"));
}

#[tokio::test]
async fn archive_is_for_decided_tests_and_for_the_owner_a_reviewer_or_an_admin() {
    let fx = Fx::new().await;
    let key = decided(&fx).await;
    let running = fx.running().await;
    assert_eq!(
        fx.service
            .archive(&fx.cx(member(1)), &running, waive("x"), None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    for cx in [fx.cx(member(2)), fx.cx(guest(3))] {
        assert!(matches!(
            fx.service
                .archive(&cx, &key, waive("x"), None)
                .await
                .unwrap_err(),
            AbError::Forbidden | AbError::NotFound
        ));
    }
    fx.service
        .archive(&fx.cx(admin(4)), &key, waive("Cleanup"), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_daily_job_archives_decided_tests_thirty_days_after_their_flag_was_archived() {
    let fx = Fx::new().await;
    let old = decided(&fx).await;
    let recent = decided(&fx).await;
    let running = fx.running().await;
    for (key, days) in [(&old, 31), (&recent, 10), (&running, 40)] {
        sqlx::query("UPDATE experiments.flag SET state = 'archived', archived_at = $2 WHERE id = (SELECT flag_id FROM experiments.experiment WHERE number = $1)")
            .bind(number_of(key)).bind(fx.in_days(-days)).execute(fx.test.admin()).await.unwrap();
    }
    fx.enqueue("ab.archive_due", serde_json::json!({})).await;
    fx.run_jobs(false).await;
    assert_eq!(fx.status(&old).await, "archived");
    assert_eq!(fx.status(&recent).await, "decided");
    assert_eq!(
        fx.status(&running).await,
        "running",
        "only decided tests archive"
    );
    assert_eq!(fx.outbox("ab.experiment.archived").await.len(), 1);
    // A second run changes nothing.
    fx.enqueue("ab.archive_due", serde_json::json!({})).await;
    fx.run_jobs(false).await;
    assert_eq!(fx.outbox("ab.experiment.archived").await.len(), 1);
}

async fn origin(fx: &Fx, key: &str) -> (Uuid, String) {
    let r = sqlx::query(
        "SELECT origin_task_id, origin_task_key FROM experiments.experiment WHERE number = $1",
    )
    .bind(number_of(key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    (r.get(0), r.get(1))
}

#[tokio::test]
async fn deleting_the_origin_task_archives_drafts_and_reviews_and_running_tests_keep_a_tombstone() {
    let fx = Fx::new().await;
    let draft = fx.ready().await;
    let review = fx.ready().await;
    fx.service
        .submit(&fx.cx(member(1)), &review, None)
        .await
        .unwrap();
    let running = fx.running().await;
    let untouched = fx.ready().await;
    for key in [&draft, &review, &running] {
        let (id, task) = origin(&fx, key).await;
        fx.inject("tasks.task.deleted", "tasks", &task, id).await;
    }
    fx.drain().await;
    assert_eq!(fx.status(&draft).await, "archived");
    assert_eq!(fx.status(&review).await, "archived");
    assert_eq!(fx.status(&running).await, "running");
    assert_eq!(fx.status(&untouched).await, "draft");
    let tomb = |key: String| {
        let fx = &fx;
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT tombstone_origin_ref FROM experiments.experiment WHERE number = $1",
            )
            .bind(number_of(&key))
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
        }
    };
    let (_, running_task) = origin(&fx, &running).await;
    assert_eq!(
        tomb(running.clone()).await.as_deref(),
        Some(running_task.as_str())
    );
    assert_eq!(tomb(untouched).await, None);
    assert_eq!(
        fx.get(&running).await.tombstone_origin_ref.as_deref(),
        Some(running_task.as_str())
    );
    // Archiving a draft is an `archived` event with activity.
    assert_eq!(fx.outbox("ab.experiment.archived").await.len(), 2);
    assert_eq!(fx.activity(&draft, "ab.experiment.archived").await, 1);
    // Replaying the consumer from the start changes nothing.
    let versions = |fx: &Fx| {
        let fx = fx.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT sum(version)::bigint FROM experiments.experiment")
                .fetch_one(&fx)
                .await
                .unwrap()
        }
    };
    let before = versions(&fx).await;
    wrapt_testkit::events::replay(&fx.events, fx.test.db(), wrapt_ab::TASKS_CONSUMER)
        .await
        .unwrap();
    assert_eq!(versions(&fx).await, before);
    assert_eq!(fx.outbox("ab.experiment.archived").await.len(), 2);
}

#[tokio::test]
async fn a_summarized_meeting_that_mentions_a_test_gets_discussed_in() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let other = fx.ready().await;
    let (meeting, number) = fx.register(Prefix::new("M"), "Pricing sync").await;
    let ab_id: Uuid = sqlx::query_scalar("SELECT id FROM experiments.experiment WHERE number = $1")
        .bind(number_of(&key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    // The meeting mentions the test (the meetings module writes this link).
    let mut tx = wrapt_db::Tx::begin(fx.test.db(), wrapt_db::Schema::new("meetings"), &fx.cx)
        .await
        .unwrap();
    fx.graph
        .sync_mentions(
            &mut tx,
            Access::System,
            meeting,
            "summary",
            &[key.parse().unwrap()],
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let count = |fx: &Fx, from: Uuid| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM graph.link WHERE kind = 'discussed_in' AND from_id = $1 AND to_id = $2")
                .bind(from).bind(meeting).fetch_one(&pool).await.unwrap()
        }
    };
    assert_eq!(count(&fx, ab_id).await, 0);
    fx.inject(
        "meetings.meeting.summarized",
        "meetings",
        &format!("M-{number}"),
        meeting,
    )
    .await;
    fx.drain().await;
    assert_eq!(count(&fx, ab_id).await, 1);
    // The other test is not linked.
    let other_id: Uuid =
        sqlx::query_scalar("SELECT id FROM experiments.experiment WHERE number = $1")
            .bind(number_of(&other))
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(count(&fx, other_id).await, 0);
    // A second summary and a replay add nothing.
    fx.inject(
        "meetings.meeting.summarized",
        "meetings",
        &format!("M-{number}"),
        meeting,
    )
    .await;
    fx.drain().await;
    wrapt_testkit::events::replay(&fx.events, fx.test.db(), wrapt_ab::MEETINGS_CONSUMER)
        .await
        .unwrap();
    assert_eq!(count(&fx, ab_id).await, 1);
}
