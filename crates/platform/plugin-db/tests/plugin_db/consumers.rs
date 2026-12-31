//! Consumers of a plugin: the events it may read, and its tries to reach others.

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support::*;

/// Puts published events into the feed; returns their positions.
async fn feed(w: &World, types: &[&str]) -> Vec<i64> {
    let mut seqs = Vec::new();
    for event_type in types {
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO events.outbox (id, type, schema_version, occurred_at, actor, subject_ref, \
             subject_id, payload, acl, correlation_id, module, feed_seq, published_at) \
             VALUES (gen_random_uuid(), $1, 1, now(), '{}', 'T-1', gen_random_uuid(), \
             '{\"secret\": true}', '{}', gen_random_uuid(), split_part($1, '.', 1), \
             (SELECT COALESCE(max(feed_seq), 0) + 1 FROM events.outbox), now()) RETURNING feed_seq",
        )
        .bind(event_type)
        .fetch_one(w.db.admin())
        .await
        .unwrap();
        seqs.push(seq);
    }
    seqs
}

async fn open(pool: &PgPool, consumer: &str, from_now: bool) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT wrapt_api_v1.consumer_open($1, $2)")
        .bind(consumer)
        .bind(from_now)
        .execute(pool)
        .await
        .map(drop)
}

async fn batch(
    pool: &PgPool,
    consumer: &str,
    types: Option<&[&str]>,
    modules: Option<&[&str]>,
) -> Result<(i64, String, i64, Vec<i64>, i64), sqlx::Error> {
    let owned =
        |l: Option<&[&str]>| l.map(|l| l.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>());
    sqlx::query_as(
        "SELECT last_feed_seq, state, head, seqs, scanned FROM wrapt_api_v1.consumer_batch($1, $2, $3, 100)",
    )
    .bind(consumer)
    .bind(owned(types))
    .bind(owned(modules))
    .fetch_one(pool)
    .await
}

const MINE: &str = "tasks.github";
const APPROVED: &str = "comments.comment.created";

#[tokio::test]
async fn a_plugin_reads_its_own_and_the_approved_events() {
    let w = world().await;
    let s = feed(
        &w,
        &[
            "tasks.task.created",
            "notes.note.created",
            APPROVED,
            "crm.company.merged",
        ],
    )
    .await;
    open(&w.tasks, MINE, false).await.unwrap();
    open(&w.tasks, MINE, true).await.unwrap(); // It has a cursor: nothing happens.
    let (cursor, state, head, seqs, scanned) = batch(
        &w.tasks,
        MINE,
        Some(&[APPROVED, "tasks.task.created"]),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        (cursor, state.as_str(), head, scanned),
        (0, "active", s[3], 4)
    );
    assert_eq!(seqs, [s[0], s[2]]);
    let own = batch(&w.tasks, MINE, None, Some(&["tasks"])).await.unwrap();
    assert_eq!(own.3, [s[0]]);

    // It asks for all positions: only what it may read comes back.
    let read: Vec<(i64, String)> =
        sqlx::query_as("SELECT feed_seq, event_type FROM wrapt_api_v1.consumer_events($1)")
            .bind(&s)
            .fetch_all(&w.tasks)
            .await
            .unwrap();
    assert_eq!(
        read,
        [(s[0], "tasks.task.created".into()), (s[2], APPROVED.into())]
    );
}

#[tokio::test]
async fn a_plugin_cannot_subscribe_to_what_was_not_approved() {
    let w = world().await;
    open(&w.tasks, MINE, false).await.unwrap();
    for (types, modules) in [
        (Some(&["crm.company.merged"][..]), None),
        (Some(&[APPROVED, "crm.company.merged"][..]), None),
        (Some(&["tasks.task.created"][..]), Some(&["notes"][..])),
        (None, Some(&["comments"][..])),
        (None, None),
    ] {
        assert_eq!(
            code(batch(&w.tasks, MINE, types, modules).await),
            REFUSED,
            "{types:?} {modules:?}"
        );
    }
}

#[tokio::test]
async fn the_cursor_moves_once_and_a_failed_event_is_set_aside() {
    let w = world().await;
    let s = feed(
        &w,
        &[
            "tasks.task.created",
            "tasks.task.created",
            "tasks.task.created",
        ],
    )
    .await;
    open(&w.tasks, MINE, false).await.unwrap();
    let done = |from: i64, to: i64| {
        sqlx::query_scalar::<_, bool>("SELECT wrapt_api_v1.consumer_done($1, $2, $3)")
            .bind(MINE)
            .bind(from)
            .bind(to)
            .fetch_one(&w.tasks)
    };
    assert!(done(0, s[0]).await.unwrap());
    assert!(!done(0, s[0]).await.unwrap(), "somebody else moved it");

    let event: Uuid = sqlx::query_scalar("SELECT id FROM events.outbox WHERE feed_seq = $1")
        .bind(s[1])
        .fetch_one(w.db.admin())
        .await
        .unwrap();
    for moved in [true, false] {
        let parked: bool = sqlx::query_scalar(
            "SELECT wrapt_api_v1.consumer_park($1, $2, $3, $4, 'unsupported', 'no', 1)",
        )
        .bind(MINE)
        .bind(s[0])
        .bind(s[1])
        .bind(event)
        .fetch_one(&w.tasks)
        .await
        .unwrap();
        assert_eq!(parked, moved);
    }
    let waiting = || {
        sqlx::query_as::<_, (Uuid, Uuid, i64)>(
            "SELECT * FROM wrapt_api_v1.consumer_parked($1, 'unsupported', NULL)",
        )
        .bind(MINE)
        .fetch_all(&w.tasks)
    };
    let parked = waiting().await.unwrap();
    assert_eq!((parked.len(), parked[0].1, parked[0].2), (1, event, s[1]));

    for (error, settled) in [(Some("again"), true), (None, true), (None, false)] {
        let told: bool =
            sqlx::query_scalar("SELECT wrapt_api_v1.consumer_retried($1, 'unsupported', $2, 2)")
                .bind(parked[0].0)
                .bind(error)
                .fetch_one(&w.tasks)
                .await
                .unwrap();
        assert_eq!(told, settled);
    }
    assert!(waiting().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_blocked_consumer_goes_on_when_its_program_knows_the_event() {
    let w = world().await;
    let s = feed(&w, &["tasks.task.created", "tasks.task.moved"]).await;
    open(&w.tasks, MINE, false).await.unwrap();
    let blocked: bool =
        sqlx::query_scalar("SELECT wrapt_api_v1.consumer_block($1, 0, $2, 'unsupported', 'no')")
            .bind(MINE)
            .bind(s[0])
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert!(blocked);
    let (cursor, state, blocking): (i64, String, Option<i64>) = sqlx::query_as(
        "SELECT last_feed_seq, state, blocking \
         FROM wrapt_api_v1.consumer_batch($1, ARRAY['tasks.task.created'], NULL, 100)",
    )
    .bind(MINE)
    .fetch_one(&w.tasks)
    .await
    .unwrap();
    assert_eq!(
        (cursor, state.as_str(), blocking),
        (s[0], "blocked", Some(s[1]))
    );
    for resumed in [true, false] {
        let on: bool = sqlx::query_scalar("SELECT wrapt_api_v1.consumer_resume($1, $2, $3)")
            .bind(MINE)
            .bind(s[0])
            .bind(s[1])
            .fetch_one(&w.tasks)
            .await
            .unwrap();
        assert_eq!(on, resumed);
    }
}

#[tokio::test]
async fn an_expired_range_is_reported_once_in_the_audit_trail() {
    let w = world().await;
    open(&w.tasks, MINE, false).await.unwrap();
    sqlx::query("INSERT INTO events.consumer_gap (consumer, from_feed_seq, through_feed_seq) VALUES ($1, 1, 9)")
        .bind(MINE)
        .execute(w.db.admin())
        .await
        .unwrap();
    // It cannot use the call to write another line than this one.
    let entry = json!({"actor": {"type": "system"}, "action": "identity.user.deleted", "category": "domain_write",
        "outcome": "denied", "subject_ref": "T-1"});
    for first in [true, false] {
        let told: bool = sqlx::query_scalar("SELECT wrapt_api_v1.consumer_gap($1, 1, 9, $2)")
            .bind(MINE)
            .bind(&entry)
            .fetch_one(&w.tasks)
            .await
            .unwrap();
        assert_eq!(told, first);
    }
    let lines: Vec<(String, String, Option<String>, Value)> =
        sqlx::query_as("SELECT action, category, subject_ref, details FROM audit.entry")
            .fetch_all(w.db.admin())
            .await
            .unwrap();
    let details = json!({"consumer": MINE, "from_feed_seq": 1, "through_feed_seq": 9});
    assert_eq!(
        lines,
        [(
            "events.consumer.gap".into(),
            "security".into(),
            None,
            details
        )]
    );
}

#[tokio::test]
async fn a_plugin_cannot_touch_the_consumer_of_another_module() {
    let w = world().await;
    let s = feed(&w, &["notes.note.created"]).await;
    open(&w.notes, "notes.mentions", false).await.unwrap();
    let parked: bool = sqlx::query_scalar(
        "SELECT wrapt_api_v1.consumer_park('notes.mentions', 0, $1, gen_random_uuid(), 'failed', 'secret', 1)",
    )
    .bind(s[0])
    .fetch_one(&w.notes)
    .await
    .unwrap();
    assert!(parked);
    let letter: Uuid = sqlx::query_scalar("SELECT id FROM events.dead_letter")
        .fetch_one(w.db.admin())
        .await
        .unwrap();
    let state = "SELECT jsonb_build_array((SELECT jsonb_agg(c) FROM events.consumer c), (SELECT jsonb_agg(d) FROM events.dead_letter d))";
    let before: Value = sqlx::query_scalar(state)
        .fetch_one(w.db.admin())
        .await
        .unwrap();

    for consumer in ["notes.mentions", "events.activity", "search.index"] {
        assert_eq!(code(open(&w.tasks, consumer, false).await), REFUSED);
        assert_eq!(
            code(batch(&w.tasks, consumer, Some(&["tasks.task.created"]), None).await),
            REFUSED
        );
        for call in [
            "consumer_done($1, 1, 0)",
            "consumer_park($1, 1, 2, gen_random_uuid(), 'failed', 'x', 1)",
            "consumer_block($1, 1, 1, 'failed', 'x')",
            "consumer_resume($1, 1, 2)",
            "consumer_gap($1, 1, 2, '{}')",
            "consumer_parked($1, NULL, NULL)",
        ] {
            let tried = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT wrapt_api_v1.{call}")))
                .bind(consumer)
                .execute(&w.tasks)
                .await;
            assert_eq!(code(tried), REFUSED, "{consumer}: {call}");
        }
    }
    let tried = sqlx::query("SELECT wrapt_api_v1.consumer_retried($1, 'failed', NULL, 1)")
        .bind(letter)
        .execute(&w.tasks)
        .await;
    assert_eq!(code(tried), REFUSED);
    let after: Value = sqlx::query_scalar(state)
        .fetch_one(w.db.admin())
        .await
        .unwrap();
    assert_eq!(after, before);
}

/// People mentioned: who may be told is up to the owner of the record.
#[tokio::test]
async fn a_plugin_reads_the_mentions_that_start_in_its_own_records() {
    const MENTIONED: &str = "graph.user.mentioned";
    let w = world().await;
    sqlx::query("INSERT INTO wrapt_foundation_v1.plugin_right VALUES ('tasks', 'event', $1)")
        .bind(MENTIONED)
        .execute(w.db.admin())
        .await
        .unwrap();
    let s = feed(&w, &[MENTIONED, MENTIONED]).await;
    let task = record(&w.tasks, "T", "Plan the launch").await;
    let note = record(&w.notes, "N", "Secret").await;
    for (seq, subject) in [(s[0], note), (s[1], task)] {
        sqlx::query("UPDATE events.outbox SET subject_id = $2 WHERE feed_seq = $1")
            .bind(seq)
            .bind(subject)
            .execute(w.db.admin())
            .await
            .unwrap();
    }
    open(&w.tasks, MINE, false).await.unwrap();
    let (.., seqs, _) = batch(&w.tasks, MINE, Some(&[MENTIONED]), None)
        .await
        .unwrap();
    assert_eq!(seqs, [s[1]]);
    let read: Vec<Uuid> =
        sqlx::query_scalar("SELECT subject_id FROM wrapt_api_v1.consumer_events($1)")
            .bind(&s)
            .fetch_all(&w.tasks)
            .await
            .unwrap();
    assert_eq!(read, [task]);
}
