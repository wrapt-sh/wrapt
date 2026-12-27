//! The thread trash (retention plan D3, threads half): a thread that sat in the trash past the
//! horizon is hard-deleted with every child row and its graph entity, through the privacy
//! sweeper, so legal holds apply; a restored, held or still running thread stays.

use super::privacy::{
    EMAIL, NAME, ago, cutoffs, handler, n, pcx, put_approval, put_archive, put_blob, put_command,
    put_event, seat, subject, thread_id,
};
use super::support::*;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_privacy_api::{
    Cutoffs, Enforcement, EraseMode, ExpireReport, LegalHolds, PrivacyHandler, Retention,
};
use wrapt_threads::{privacy_entry, sweeps};

const RULE: &str = "threads.trash";

/// Every table that holds a `thread_id` foreign key to `threads.thread`.
const CHILDREN: [&str; 19] = [
    "thread_source",
    "thread_repo",
    "thread_member",
    "context_ref",
    "event",
    "event_receipt",
    "event_blob",
    "sandbox",
    "provision_step",
    "driver_command",
    "approval",
    "pr_link",
    "thread_usage",
    "thread_handover",
    "pool_lease",
    "session_archive",
    "session_archive_part",
    "thread_skill",
    "thread_harness",
];

/// The cutoffs of a sweep with a 30-day trash horizon.
fn trash_cutoffs(f: &Fx, holds: LegalHolds) -> Cutoffs {
    let mut c = cutoffs(f, holds);
    c.before.insert(RULE.to_owned(), ago(f, 30));
    c
}

async fn run(f: &Fx, holds: LegalHolds) -> ExpireReport {
    handler(f)
        .expire(&pcx(f, holds.clone()), &trash_cutoffs(f, holds))
        .await
        .unwrap()
}

fn purged_in(report: &ExpireReport) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| e.rule == RULE && e.store == "threads.thread")
        .map(|e| e.deleted)
        .sum()
}

/// A seat to hang leases on.
async fn bucket(f: &Fx) -> (Uuid, Uuid) {
    let bucket = seat(f, 4, "personal", "Trash seat", false).await;
    let credential =
        sqlx::query_scalar("SELECT id FROM threads.pool_credential WHERE bucket_id = $1")
            .bind(bucket)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    (bucket, credential)
}

/// A thread with at least one row in every child table, `deleted_days` in the trash (`None`:
/// live). `tag` keeps the unique keys apart between threads of one test.
async fn thread(f: &Fx, tag: i64, seat: (Uuid, Uuid), deleted_days: Option<i64>) -> Uuid {
    let started = f.start(&format!("Trash goal {tag}")).await;
    let t = thread_id(f, &started.summary.key).await;
    let db = f.test.admin();
    for source in ["notes", "tasks"] {
        sqlx::query(
            "INSERT INTO threads.thread_source (thread_id, source) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(t)
        .bind(source)
        .execute(db)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO threads.thread_repo (thread_id, repo, branch, base_branch) \
         VALUES ($1, 'wrapt-example/app', 'work', 'main') ON CONFLICT DO NOTHING",
    )
    .bind(t)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.thread_member (thread_id, user_id, role, added_by) \
         VALUES ($1, $2, 'owner', $2) ON CONFLICT DO NOTHING",
    )
    .bind(t)
    .bind(user(1).as_uuid())
    .execute(db)
    .await
    .unwrap();
    let entity = f.entity("T", 900 + tag, "Plan", "org", &[], None).await;
    sqlx::query(
        "INSERT INTO threads.context_ref (id, thread_id, ref, entity_id, added_by) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(t)
    .bind(format!("T-{}", 900 + tag))
    .bind(entity)
    .bind(user(1).as_uuid())
    .execute(db)
    .await
    .unwrap();
    // Events in the current month, in an older month and in the default partition.
    for (seq, at) in [(3001, f.now()), (3002, ago(f, 40)), (3003, ago(f, 2000))] {
        put_event(
            f,
            t,
            seq,
            at,
            "message.user",
            None,
            json!({"text": "fictional"}),
        )
        .await;
    }
    sqlx::query(
        "INSERT INTO threads.event_receipt (thread_id, event_id, seq) VALUES ($1, $2, 3001)",
    )
    .bind(t)
    .bind(Uuid::now_v7())
    .execute(db)
    .await
    .unwrap();
    put_blob(f, t, 3001, "fictional blob", f.now()).await;
    sqlx::query(
        "INSERT INTO threads.sandbox (id, thread_id, desired_state, state) \
         VALUES ($1, $2, 'purged', 'terminated') ON CONFLICT DO NOTHING",
    )
    .bind(format!("th-{}", 7000 + tag))
    .bind(t)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("UPDATE threads.sandbox SET desired_state = 'purged', state = 'terminated', grant_state = 'none' WHERE thread_id = $1")
        .bind(t)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO threads.provision_step (thread_id, generation, key, state) VALUES ($1, 1, 'clone', 'done')",
    )
    .bind(t)
    .execute(db)
    .await
    .unwrap();
    put_command(f, t, 700, json!({"t": "fictional"}), f.now(), true).await;
    put_approval(f, t, json!({}), "fictional", "resolved", f.now()).await;
    sqlx::query(
        "INSERT INTO threads.pr_link (id, thread_id, repo, number, url) \
         VALUES ($1, $2, 'wrapt-example/app', 12, 'https://git.example/pr/12')",
    )
    .bind(Uuid::now_v7())
    .bind(t)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.thread_usage (thread_id, model) VALUES ($1, 'fictional-model')",
    )
    .bind(t)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.thread_handover (id, thread_id, from_user, to_user, requested_by) \
         VALUES ($1, $2, $3, $4, $3)",
    )
    .bind(Uuid::now_v7())
    .bind(t)
    .bind(user(1).as_uuid())
    .bind(user(2).as_uuid())
    .execute(db)
    .await
    .unwrap();
    put_lease(f, t, seat, "released").await;
    put_archive(f, t, 'a', f.now()).await;
    let skill = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.skill (id, name, description, created_by, updated_by) \
         VALUES ($1, $2, 'A fictional skill', $3, $3)",
    )
    .bind(skill)
    .bind(format!("trash-skill-{tag}"))
    .bind(user(1).as_uuid())
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.thread_skill (thread_id, position, skill_id, name, version, digest) \
         VALUES ($1, 0, $2, $3, 1, $4)",
    )
    .bind(t)
    .bind(skill)
    .bind(format!("trash-skill-{tag}"))
    .bind("0".repeat(64))
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.thread_harness (thread_id, plugin_id, version, sha256, pinned_at) \
         VALUES ($1, 'fictional-harness', '1.0.0', $2, now())",
    )
    .bind(t)
    .bind("1".repeat(64))
    .execute(db)
    .await
    .unwrap();
    if let Some(days) = deleted_days {
        trash(f, t, days).await;
    }
    t
}

async fn put_lease(f: &Fx, thread: Uuid, (bucket, credential): (Uuid, Uuid), state: &str) {
    let fence: i64 = n(
        f,
        "SELECT coalesce(max(fence), 0) + 1 FROM threads.pool_lease",
    )
    .await;
    sqlx::query(
        "INSERT INTO threads.pool_lease (id, state, fence, holder_kind, holder_ref, thread_id, bucket_id, credential_id) \
         VALUES ($1, $2, $3, 'thread', 'TH-9', $4, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(state)
    .bind(fence)
    .bind(thread)
    .bind(bucket)
    .bind(credential)
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn trash(f: &Fx, thread: Uuid, days: i64) {
    sqlx::query("UPDATE threads.thread SET deleted_at = $2 WHERE id = $1")
        .bind(thread)
        .bind(ago(f, days))
        .execute(f.test.admin())
        .await
        .unwrap();
}

/// The tables of `thread` that have no row.
async fn empty_children(f: &Fx, thread: Uuid) -> Vec<&'static str> {
    let mut empty = Vec::new();
    for table in CHILDREN {
        let rows = n(
            f,
            &format!("SELECT count(*) FROM threads.{table} WHERE thread_id = '{thread}'"),
        )
        .await;
        if rows == 0 {
            empty.push(table);
        }
    }
    empty
}

async fn exists(f: &Fx, thread: Uuid) -> bool {
    n(
        f,
        &format!("SELECT count(*) FROM threads.thread WHERE id = '{thread}'"),
    )
    .await
        == 1
}

async fn entity_state(f: &Fx, thread: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT state::text FROM graph.entity WHERE id = $1")
        .bind(thread)
        .fetch_optional(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_thread_deleted_past_the_horizon_goes_with_every_child_row_and_its_entity() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let old = thread(&f, 1, seat, Some(31)).await;
    assert_eq!(
        empty_children(&f, old).await,
        Vec::<&str>::new(),
        "fixture fills every table"
    );

    let report = run(&f, LegalHolds::empty()).await;

    assert!(!exists(&f, old).await, "the thread row is gone");
    assert_eq!(
        empty_children(&f, old).await,
        CHILDREN,
        "every child row is gone"
    );
    assert_eq!(entity_state(&f, old).await.as_deref(), Some("purged"));
    assert!(
        f.console.calls().iter().flatten().any(|id| *id == old),
        "its recordings were purged"
    );
    assert_eq!(purged_in(&report), 1, "{report:?}");
}

#[tokio::test]
async fn a_thread_deleted_inside_the_horizon_and_a_live_thread_stay() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let recent = thread(&f, 1, seat, Some(10)).await;
    let live = thread(&f, 2, seat, None).await;

    let report = run(&f, LegalHolds::empty()).await;

    for t in [recent, live] {
        assert!(exists(&f, t).await);
        assert_eq!(empty_children(&f, t).await, Vec::<&str>::new());
        assert_eq!(entity_state(&f, t).await.as_deref(), Some("active"));
    }
    assert_eq!(purged_in(&report), 0, "{report:?}");
}

#[tokio::test]
async fn a_thread_restored_before_the_purge_survives() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let t = thread(&f, 1, seat, Some(31)).await;
    let cutoffs = trash_cutoffs(&f, LegalHolds::empty());
    // The sweep computed its cutoff while the thread was in the trash; then it was restored.
    sqlx::query("UPDATE threads.thread SET deleted_at = NULL WHERE id = $1")
        .bind(t)
        .execute(f.test.admin())
        .await
        .unwrap();

    let report = handler(&f)
        .expire(&pcx(&f, LegalHolds::empty()), &cutoffs)
        .await
        .unwrap();

    assert!(exists(&f, t).await);
    assert_eq!(empty_children(&f, t).await, Vec::<&str>::new());
    assert_eq!(purged_in(&report), 0, "{report:?}");
}

#[tokio::test]
async fn a_held_thread_in_the_trash_stays_with_everything() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let held = thread(&f, 1, seat, Some(31)).await;
    let free = thread(&f, 2, seat, Some(31)).await;

    let report = run(&f, LegalHolds::new([held])).await;

    assert!(exists(&f, held).await);
    assert_eq!(empty_children(&f, held).await, Vec::<&str>::new());
    assert!(!exists(&f, free).await, "the unheld thread still goes");
    assert_eq!(purged_in(&report), 1, "{report:?}");
}

#[tokio::test]
async fn a_thread_with_live_runtime_stays_until_it_stops() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let leased = thread(&f, 1, seat, Some(31)).await;
    put_lease(&f, leased, seat, "active").await;
    let granted = thread(&f, 2, seat, Some(31)).await;
    sqlx::query("UPDATE threads.sandbox SET grant_state = 'live' WHERE thread_id = $1")
        .bind(granted)
        .execute(f.test.admin())
        .await
        .unwrap();
    let running = thread(&f, 3, seat, Some(31)).await;
    sqlx::query("UPDATE threads.sandbox SET state = 'ready' WHERE thread_id = $1")
        .bind(running)
        .execute(f.test.admin())
        .await
        .unwrap();

    let report = run(&f, LegalHolds::empty()).await;

    for t in [leased, granted, running] {
        assert!(exists(&f, t).await);
        assert_eq!(empty_children(&f, t).await, Vec::<&str>::new());
    }
    assert_eq!(purged_in(&report), 0, "{report:?}");

    // Once the runtime has stopped, the next sweep takes them.
    sqlx::query("UPDATE threads.pool_lease SET state = 'released'")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE threads.sandbox SET state = 'terminated', grant_state = 'none'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let again = run(&f, LegalHolds::empty()).await;
    assert_eq!(purged_in(&again), 3, "{again:?}");
}

#[tokio::test]
async fn erasure_redacts_a_thread_in_the_trash_and_still_completes_after_its_purge() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let t = thread(&f, 1, seat, Some(10)).await;
    sqlx::query("UPDATE threads.thread SET goal = $2, owner_id = $3 WHERE id = $1")
        .bind(t)
        .bind(format!("Ask {NAME} at {EMAIL}"))
        .bind(user(2).as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let h = handler(&f);
    let cx = pcx(&f, LegalHolds::empty());

    h.erase(&cx, &subject(2), EraseMode::Pseudonymize)
        .await
        .unwrap();
    let goal: String = sqlx::query_scalar("SELECT goal FROM threads.thread WHERE id = $1")
        .bind(t)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(!goal.contains(NAME) && !goal.contains(EMAIL), "{goal}");

    trash(&f, t, 31).await;
    run(&f, LegalHolds::empty()).await;
    assert!(!exists(&f, t).await);

    let after = h
        .erase(&cx, &subject(2), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(after.total_retained(), 0, "{after:?}");
    assert!(!after.has_pending(), "{after:?}");
}

#[tokio::test]
async fn without_a_trash_horizon_nothing_is_purged() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let t = thread(&f, 1, seat, Some(400)).await;

    // The default entry carries no horizon, so the sweep has no cutoff for the rule.
    let c = cutoffs(&f, LegalHolds::empty());
    assert!(c.cutoff(RULE).is_none());
    let report = handler(&f)
        .expire(&pcx(&f, LegalHolds::empty()), &c)
        .await
        .unwrap();

    assert!(exists(&f, t).await);
    assert_eq!(empty_children(&f, t).await, Vec::<&str>::new());
    assert_eq!(purged_in(&report), 0, "{report:?}");
}

#[tokio::test]
async fn the_entry_carries_the_trash_horizon_as_a_sweeper_rule() {
    let f = Fx::new().await;
    let rule = |days: Option<u32>| {
        let h = match days {
            Some(d) => handler(&f).with_trash_days(d),
            None => handler(&f),
        };
        privacy_entry(Arc::new(h))
            .retention
            .into_iter()
            .find(|r| r.key == RULE)
            .unwrap()
    };
    let thirty = rule(Some(30));
    assert!(matches!(thirty.enforcement, Enforcement::Sweeper));
    assert!(matches!(thirty.default, Retention::Days(30)));
    assert!(matches!(rule(Some(0)).default, Retention::Indefinite));
    assert!(matches!(rule(None).default, Retention::Indefinite));
}

#[tokio::test]
async fn a_thread_whose_entity_is_already_deleted_is_purged_too() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let t = thread(&f, 1, seat, Some(31)).await;
    // What a real delete leaves: the entity is deleted through the graph, in the module's schema.
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, wrapt_threads::SCHEMA, &f.system_cx())
        .await
        .unwrap();
    f.graph.delete(&mut tx, t).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(entity_state(&f, t).await.as_deref(), Some("deleted"));

    let report = run(&f, LegalHolds::empty()).await;

    assert!(!exists(&f, t).await);
    assert_eq!(empty_children(&f, t).await, CHILDREN);
    assert_eq!(entity_state(&f, t).await.as_deref(), Some("purged"));
    assert_eq!(purged_in(&report), 1, "{report:?}");
}

#[tokio::test]
async fn a_thread_whose_sandbox_still_references_storage_stays_until_it_is_cleaned_up() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let workspace = thread(&f, 1, seat, Some(31)).await;
    let snapshot = thread(&f, 2, seat, Some(31)).await;
    sqlx::query("UPDATE threads.sandbox SET workspace_ref = 'vol-fictional' WHERE thread_id = $1")
        .bind(workspace)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE threads.sandbox SET snapshot_ref = 'snap-fictional' WHERE thread_id = $1")
        .bind(snapshot)
        .execute(f.test.admin())
        .await
        .unwrap();

    let report = run(&f, LegalHolds::empty()).await;

    for t in [workspace, snapshot] {
        assert!(exists(&f, t).await);
        assert_eq!(empty_children(&f, t).await, Vec::<&str>::new());
    }
    assert_eq!(purged_in(&report), 0, "{report:?}");

    // Once the storage is cleaned up, the next sweep takes them.
    sqlx::query("UPDATE threads.sandbox SET workspace_ref = NULL, snapshot_ref = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    let again = run(&f, LegalHolds::empty()).await;
    assert_eq!(purged_in(&again), 2, "{again:?}");
}

#[tokio::test]
async fn a_restore_that_lands_before_the_lock_keeps_the_thread_and_its_recordings() {
    let f = Fx::new().await;
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let seat = bucket(&f).await;
    let t = thread(&f, 1, seat, Some(31)).await;

    // A restore holds the row lock, uncommitted.
    let mut restore = f.test.admin().begin().await.unwrap();
    sqlx::query("UPDATE threads.thread SET deleted_at = NULL WHERE id = $1")
        .bind(t)
        .execute(&mut *restore)
        .await
        .unwrap();

    let h = handler(&f);
    let cx = pcx(&f, LegalHolds::empty());
    let c = trash_cutoffs(&f, LegalHolds::empty());
    let sweep = tokio::spawn(async move { h.expire(&cx, &c).await });

    // Wait (bounded) until the purge is blocked on that row.
    let mut blocked = false;
    for _ in 0..100 {
        let waiting = n(
            &f,
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND datname = current_database()",
        )
        .await;
        if waiting > 0 {
            blocked = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(blocked, "the purge never reached the row lock");
    restore.commit().await.unwrap();
    let report = sweep.await.unwrap().unwrap();

    assert!(exists(&f, t).await);
    assert_eq!(empty_children(&f, t).await, Vec::<&str>::new());
    assert_eq!(purged_in(&report), 0, "{report:?}");
    assert!(
        !f.console.calls().iter().flatten().any(|id| *id == t),
        "no recordings were purged for a restored thread"
    );
}
