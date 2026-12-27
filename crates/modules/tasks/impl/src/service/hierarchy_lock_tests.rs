//! The hierarchy lock is per task: disjoint trees do not wait, trees that share a task serialise,
//! and the old global key still excludes new writers (rolling deploy). No timings: waiters are
//! detected through `pg_stat_activity`, and timeouts are only hang guards.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use std::time::Duration;

const GUARD: Duration = Duration::from_secs(20);

async fn task(s: &Service, cx: &Ctx, title: &str) -> Task {
    s.create(cx, serde_json::from_value(json!({"title":title})).unwrap())
        .await
        .unwrap()
}

fn parent_patch(key: &str) -> TaskPatch {
    serde_json::from_value(json!({"parent":key})).unwrap()
}

async fn advisory_waiters(test: &wrapt_testkit::TestDb) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event='advisory'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap()
}

async fn wait_for_waiter(test: &wrapt_testkit::TestDb) {
    tokio::time::timeout(GUARD, async {
        while advisory_waiters(test).await == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("no writer is waiting on an advisory lock");
}

async fn parent_of(test: &wrapt_testkit::TestDb, task: &Task) -> Option<Uuid> {
    sqlx::query_scalar("SELECT parent_id FROM tasks.task WHERE id=$1")
        .bind(task.id.as_uuid())
        .fetch_one(test.admin())
        .await
        .unwrap()
}

fn refused(error: &Failure) -> bool {
    matches!(error, Failure::Error(TasksError::Invalid(_)))
}

#[tokio::test]
async fn reparenting_in_different_trees_does_not_wait() {
    let (test, s, cx) = super::tests::fixture().await;
    let [a, b, c, d] = [
        task(&s, &cx, "A").await,
        task(&s, &cx, "B").await,
        task(&s, &cx, "C").await,
        task(&s, &cx, "D").await,
    ];
    let mut held = s.begin(&cx).await.unwrap();
    s.update_in(
        &mut held,
        &cx,
        repo::Which::Id(a.id.as_uuid()),
        parent_patch(&b.key),
        None,
        None,
    )
    .await
    .unwrap();
    let second = tokio::time::timeout(
        GUARD,
        s.update_task(&cx, &c.key, parent_patch(&d.key), None, None),
    )
    .await;
    let waited = advisory_waiters(&test).await;
    held.commit().await.unwrap();
    assert!(
        second.is_ok() && waited == 0,
        "a re-parent in another tree waited for the first"
    );
    second.unwrap().unwrap();
    assert_eq!(parent_of(&test, &c).await, Some(d.id.as_uuid()));
    assert_eq!(parent_of(&test, &a).await, Some(b.id.as_uuid()));
}

#[tokio::test]
async fn reparenting_that_shares_a_task_waits() {
    let (test, s, cx) = super::tests::fixture().await;
    let [a, b, c] = [
        task(&s, &cx, "A").await,
        task(&s, &cx, "B").await,
        task(&s, &cx, "C").await,
    ];
    let mut held = s.begin(&cx).await.unwrap();
    s.update_in(
        &mut held,
        &cx,
        repo::Which::Id(a.id.as_uuid()),
        parent_patch(&b.key),
        None,
        None,
    )
    .await
    .unwrap();
    let (other, caller, key, parent) = (s.clone(), cx.clone(), b.key.clone(), c.key.clone());
    let waiting = tokio::spawn(async move {
        other
            .update_task(&caller, &key, parent_patch(&parent), None, None)
            .await
    });
    wait_for_waiter(&test).await;
    held.commit().await.unwrap();
    let error = tokio::time::timeout(GUARD, waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(refused(&error), "B has a child, so it cannot get a parent");
    assert_eq!(parent_of(&test, &b).await, None);
    assert_eq!(parent_of(&test, &a).await, Some(b.id.as_uuid()));
}

#[tokio::test]
async fn concurrent_moves_cannot_make_a_cycle() {
    let (test, s, cx) = super::tests::fixture().await;
    let [a, b] = [task(&s, &cx, "A").await, task(&s, &cx, "B").await];
    let spawn = |child: &Task, parent: &Task| {
        let (s, cx, key, parent) = (s.clone(), cx.clone(), child.key.clone(), parent.key.clone());
        tokio::spawn(async move {
            s.update_task(&cx, &key, parent_patch(&parent), None, None)
                .await
        })
    };
    let (first, second) = (spawn(&a, &b), spawn(&b, &a));
    let first = tokio::time::timeout(GUARD, first).await.unwrap().unwrap();
    let second = tokio::time::timeout(GUARD, second).await.unwrap().unwrap();
    assert_eq!(
        [first.is_ok(), second.is_ok()]
            .into_iter()
            .filter(|ok| *ok)
            .count(),
        1,
        "exactly one of the two opposite moves succeeds"
    );
    for error in [first, second].into_iter().filter_map(Result::err) {
        assert!(refused(&error));
    }
    let chains: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task c JOIN tasks.task p ON p.id=c.parent_id WHERE p.parent_id IS NOT NULL OR p.id=c.id",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(chains, 0);
}

#[tokio::test]
async fn create_under_a_parent_being_reparented_serialises() {
    let (test, s, cx) = super::tests::fixture().await;
    let [p, z] = [task(&s, &cx, "P").await, task(&s, &cx, "Z").await];
    let mut held = s.begin(&cx).await.unwrap();
    s.update_in(
        &mut held,
        &cx,
        repo::Which::Id(p.id.as_uuid()),
        parent_patch(&z.key),
        None,
        None,
    )
    .await
    .unwrap();
    let (other, caller, parent) = (s.clone(), cx.clone(), p.key.clone());
    let creating = tokio::spawn(async move {
        let input: CreateTask =
            serde_json::from_value(json!({"title":"Child","parent":parent})).unwrap();
        other.create_task(&caller, input, None, None).await
    });
    wait_for_waiter(&test).await;
    held.commit().await.unwrap();
    let error = tokio::time::timeout(GUARD, creating)
        .await
        .unwrap()
        .unwrap()
        .map(|_| ())
        .unwrap_err();
    assert!(
        refused(&error),
        "P is now a sub-task, so it cannot be a parent"
    );
}

#[tokio::test]
async fn batch_locks_the_union_in_one_order() {
    let (test, s, cx) = super::tests::fixture().await;
    let [a, b, c, d] = [
        task(&s, &cx, "A").await,
        task(&s, &cx, "B").await,
        task(&s, &cx, "C").await,
        task(&s, &cx, "D").await,
    ];
    let item = |task: &Task, parent: &Task| -> BatchUpdateItem {
        serde_json::from_value(json!({"key":task.key,"patch":{"parent":parent.key}})).unwrap()
    };
    let deadlocks = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT deadlocks FROM pg_stat_database WHERE datname=current_database()",
        )
        .fetch_one(test.admin())
        .await
        .unwrap()
    };
    let before = deadlocks().await;
    let forward = BatchUpdate {
        items: vec![item(&a, &b), item(&c, &d)],
        atomic: true,
    };
    let backward = BatchUpdate {
        items: vec![item(&c, &d), item(&a, &b)],
        atomic: true,
    };
    let (s1, cx1, s2, cx2) = (s.clone(), cx.clone(), s.clone(), cx.clone());
    let one = tokio::spawn(async move { s1.batch_command(&cx1, forward, None).await });
    let two = tokio::spawn(async move { s2.batch_command(&cx2, backward, None).await });
    for run in [one, two] {
        tokio::time::timeout(GUARD, run)
            .await
            .unwrap()
            .unwrap()
            .map(|_| ())
            .unwrap();
    }
    assert_eq!(
        deadlocks().await,
        before,
        "opposite-order batches deadlocked"
    );
    assert_eq!(parent_of(&test, &a).await, Some(b.id.as_uuid()));
    assert_eq!(parent_of(&test, &c).await, Some(d.id.as_uuid()));
}

#[tokio::test]
async fn old_style_exclusive_global_lock_still_excludes_new_writers() {
    let (test, s, cx) = super::tests::fixture().await;
    let [a, b] = [task(&s, &cx, "A").await, task(&s, &cx, "B").await];
    // An old binary: the one global key, exclusive.
    let mut old = test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('tasks.parents',0))")
        .execute(&mut *old)
        .await
        .unwrap();
    let (other, caller, key, parent) = (s.clone(), cx.clone(), a.key.clone(), b.key.clone());
    let waiting = tokio::spawn(async move {
        other
            .update_task(&caller, &key, parent_patch(&parent), None, None)
            .await
    });
    wait_for_waiter(&test).await;
    assert_eq!(parent_of(&test, &a).await, None);
    old.commit().await.unwrap();
    tokio::time::timeout(GUARD, waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(parent_of(&test, &a).await, Some(b.id.as_uuid()));
    // The other direction: a new writer holds the global key shared, so an old exclusive taker
    // cannot get it.
    let [c, d] = [task(&s, &cx, "C").await, task(&s, &cx, "D").await];
    let mut held = s.begin(&cx).await.unwrap();
    s.update_in(
        &mut held,
        &cx,
        repo::Which::Id(c.id.as_uuid()),
        parent_patch(&d.key),
        None,
        None,
    )
    .await
    .unwrap();
    let got: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended('tasks.parents',0))")
            .fetch_one(test.admin())
            .await
            .unwrap();
    held.commit().await.unwrap();
    assert!(!got, "an old exclusive writer ran beside a new writer");
}

async fn wait_for_row_waiter(test: &wrapt_testkit::TestDb) {
    tokio::time::timeout(GUARD, async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND wait_event IN ('transactionid','tuple'))",
            )
            .fetch_one(test.admin())
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("no writer is waiting on a row lock");
}

/// P is uncommitted while A's re-parent discovers its lock set, so discovery cannot lock P. A is
/// then paused on its row lock (after discovery, before the parent is validated), P commits, and
/// a second writer holds P under Q open (validated, uncommitted). When A resumes it must not
/// validate P against a lock set that misses P: it restarts, waits for P's lock, and is refused
/// once P has a parent. Without the fix A commits under P and P then goes under Q.
async fn parent_committing_after_discovery_restarts(batch: bool) {
    let (test, s, cx) = super::tests::fixture().await;
    let [a, q] = [task(&s, &cx, "A").await, task(&s, &cx, "Q").await];
    let mut creator = s.begin(&cx).await.unwrap();
    let p = s
        .create_in(
            &mut creator,
            &cx,
            serde_json::from_value(json!({"title":"P","status":"backlog"})).unwrap(),
            None,
            None,
        )
        .await
        .unwrap()
        .task;
    let mut pause = test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM tasks.task WHERE id=$1 FOR UPDATE")
        .bind(a.id.as_uuid())
        .execute(&mut *pause)
        .await
        .unwrap();
    let (other, caller, a_key, p_key) = (s.clone(), cx.clone(), a.key.clone(), p.key.clone());
    let moving = tokio::spawn(async move {
        if batch {
            let item: BatchUpdateItem =
                serde_json::from_value(json!({"key":a_key,"patch":{"parent":p_key}})).unwrap();
            other
                .batch_command(
                    &caller,
                    BatchUpdate {
                        items: vec![item],
                        atomic: true,
                    },
                    None,
                )
                .await
                .and_then(|done| {
                    // A refused item comes back as a 4xx result of an `Ok` batch.
                    match done.results.iter().find(|r| r.problem.is_some()) {
                        Some(r) if (400..500).contains(&r.status) => {
                            Err(Failure::Error(TasksError::Invalid(Vec::new())))
                        }
                        Some(r) => panic!("unexpected batch status {}", r.status),
                        None => Ok(()),
                    }
                })
        } else {
            other
                .update_task(&caller, &a_key, parent_patch(&p_key), None, None)
                .await
                .map(|_| ())
        }
    });
    wait_for_row_waiter(&test).await;
    creator.commit().await.unwrap();
    let mut mover = s.begin(&cx).await.unwrap();
    s.update_in(
        &mut mover,
        &cx,
        repo::Which::Id(p.id.as_uuid()),
        parent_patch(&q.key),
        None,
        None,
    )
    .await
    .unwrap();
    pause.commit().await.unwrap();
    tokio::time::timeout(GUARD, async {
        while advisory_waiters(&test).await == 0 && !moving.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        !moving.is_finished(),
        "A validated P without holding P's lock"
    );
    mover.commit().await.unwrap();
    let outcome = tokio::time::timeout(GUARD, moving).await.unwrap().unwrap();
    let error = outcome.expect_err("P is a sub-task, so A cannot go under it");
    assert!(refused(&error), "got {error:?}");
    let chains: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task c JOIN tasks.task p ON p.id=c.parent_id WHERE p.parent_id IS NOT NULL",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(chains, 0);
    assert_eq!(parent_of(&test, &a).await, None);
}

#[tokio::test]
async fn parent_committing_after_discovery_restarts_single() {
    Box::pin(parent_committing_after_discovery_restarts(false)).await;
}

#[tokio::test]
async fn parent_committing_after_discovery_restarts_batch() {
    Box::pin(parent_committing_after_discovery_restarts(true)).await;
}
