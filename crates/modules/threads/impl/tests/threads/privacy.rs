//! Threads' C15 privacy handler (SV7 G7, plan D3, D5, D6, D11 "threads"): text is redacted in the
//! thread, its events (monthly and default partitions), blobs, driver commands, approvals,
//! context notes and pooled acceptances; session archives and console recordings of
//! affected threads go; own records are deleted in `Delete` mode; held threads are retained; the
//! transcript rule expires old rows; empty old partitions are dropped; exports carry the thread's
//! ACL.

use super::support::*;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_privacy_api::{
    Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, LegalHolds, PrivacyCtx,
    PrivacyError, PrivacyHandler, RowVisibility, SubjectIdentifiers, SubjectKind,
};
use wrapt_threads::{ThreadsPrivacy, privacy_entry, sweeps};

pub(crate) const NAME: &str = "Rowan Vale";
pub(crate) const EMAIL: &str = "rowan.vale@wrapt.example";
const HANDLE: &str = "@rowan";
pub(crate) const DAY: i64 = 24 * 60 * 60;

pub(crate) fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s.emails = vec![EMAIL.to_owned()];
    s.names = vec![NAME.to_owned()];
    s.handles = vec![HANDLE.to_owned()];
    s.normalized()
}

pub(crate) fn handler(f: &Fx) -> ThreadsPrivacy {
    ThreadsPrivacy::new(f.deps.clone())
}

pub(crate) fn pcx(f: &Fx, holds: LegalHolds) -> PrivacyCtx {
    PrivacyCtx::system("threads", f.clock.clone(), holds, None)
}

pub(crate) fn cutoffs(f: &Fx, holds: LegalHolds) -> Cutoffs {
    let entry = privacy_entry(Arc::new(handler(f)));
    let now = f.now();
    Cutoffs {
        now,
        before: entry
            .retention
            .iter()
            .filter(|r| matches!(r.enforcement, Enforcement::Sweeper))
            .filter_map(|r| r.default.cutoff_from(now).map(|c| (r.key.to_owned(), c)))
            .collect(),
        holds,
    }
}

fn count_of(report: &EraseReport, store: &str, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .find(|e| e.store == store && &e.action == action)
        .map_or(0, |e| e.count)
}

fn held() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

pub(crate) fn ago(f: &Fx, days: i64) -> Timestamp {
    Timestamp::from_jiff(f.now().as_jiff() - jiff::SignedDuration::from_secs(days * DAY))
}

pub(crate) async fn thread_id(f: &Fx, key: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = $1")
        .bind(number_of(key))
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

pub(crate) async fn put_event(
    f: &Fx,
    thread: Uuid,
    seq: i64,
    at: Timestamp,
    kind: &str,
    actor: Option<Value>,
    payload: Value,
) {
    sqlx::query(
        "INSERT INTO threads.event (thread_id, seq, at, generation, origin, kind, actor, payload, event_id) \
         VALUES ($1, $2, $3, 1, 'chat', $4, $5, $6, $7)",
    )
    .bind(thread)
    .bind(seq)
    .bind(at)
    .bind(kind)
    .bind(actor)
    .bind(payload)
    .bind(Uuid::now_v7())
    .execute(f.test.admin())
    .await
    .unwrap();
}

pub(crate) async fn put_blob(f: &Fx, thread: Uuid, seq: i64, text: &str, at: Timestamp) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.event_blob (id, thread_id, seq, field, content, bytes, created_at) \
         VALUES ($1, $2, $3, 'output', $4, $5, $6)",
    )
    .bind(id)
    .bind(thread)
    .bind(seq)
    .bind(text.as_bytes())
    .bind(i64::try_from(text.len()).unwrap())
    .bind(at)
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

pub(crate) async fn put_command(
    f: &Fx,
    thread: Uuid,
    seq: i64,
    payload: Value,
    at: Timestamp,
    acked: bool,
) {
    sqlx::query(
        "INSERT INTO threads.driver_command (thread_id, seq, generation, kind, payload, created_at, acked_at) \
         VALUES ($1, $2, 1, 'send', $3, $4, CASE WHEN $5 THEN $4 END)",
    )
    .bind(thread)
    .bind(seq)
    .bind(payload)
    .bind(at)
    .bind(acked)
    .execute(f.test.admin())
    .await
    .unwrap();
}

pub(crate) async fn put_approval(
    f: &Fx,
    thread: Uuid,
    request: Value,
    message: &str,
    status: &str,
    at: Timestamp,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.approval (id, thread_id, generation, kind, tool, request, status, message, requested_at) \
         VALUES ($1, $2, 1, 'tool', 'Bash', $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(thread)
    .bind(request)
    .bind(status)
    .bind(message)
    .bind(at)
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

pub(crate) async fn put_archive(f: &Fx, thread: Uuid, tag: char, at: Timestamp) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.session_archive (id, thread_id, agent, session_id, path, sha256, content, created_at) \
         VALUES ($1, $2, 'claude', 'fictional-session', 'projects/fictional.jsonl', $3, '\\x1f8b0000'::bytea, $4)",
    )
    .bind(id)
    .bind(thread)
    .bind(tag.to_string().repeat(64))
    .bind(at)
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.session_archive_part (thread_id, archive_id, part, parts, agent, session_id, path, sha256, content, created_at) \
         VALUES ($1, $2, 0, 1, 'claude', 'fictional-session', 'projects/fictional.jsonl', $3, 'H4sI', $4)",
    )
    .bind(thread)
    .bind(Uuid::now_v7())
    .bind(tag.to_string().repeat(64))
    .bind(at)
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

pub(crate) async fn n(f: &Fx, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn payload_of(f: &Fx, thread: Uuid, seq: i64) -> (Option<Value>, Value) {
    sqlx::query_as("SELECT actor, payload FROM threads.event WHERE thread_id = $1 AND seq = $2")
        .bind(thread)
        .bind(seq)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn events_and_blobs_are_redacted_in_every_partition_and_other_rows_are_left_alone() {
    let f = Fx::new().await;
    assert_eq!(
        sweeps::event_partitions(f.test.admin(), f.now())
            .await
            .unwrap(),
        3
    );
    let a = f.start("Plain goal").await;
    let other = f.start("Another plain goal").await;
    let (a, other) = (
        thread_id(&f, &a.summary.key).await,
        thread_id(&f, &other.summary.key).await,
    );
    let old = ago(&f, 2000);
    put_event(
        &f,
        a,
        1001,
        f.now(),
        "message.user",
        Some(json!({"name": NAME})),
        json!({"text": format!("Ask {NAME} ({EMAIL})"), "by": user(1), "refs": [HANDLE]}),
    )
    .await;
    put_event(
        &f,
        a,
        1002,
        old,
        "tool.result",
        None,
        json!({"output": {"lines": [format!("from {HANDLE}")], "n": 3}}),
    )
    .await;
    put_event(
        &f,
        other,
        1001,
        f.now(),
        "message.user",
        None,
        json!({"text": "Nothing personal"}),
    )
    .await;
    // The first event is in the current month's partition, the second in the default one.
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT tableoid::regclass::text, count(*) FROM threads.event WHERE seq >= 1001 \
         GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert!(
        rows.iter().any(|(t, _)| t == "threads.event_p202610")
            && rows.iter().any(|(t, _)| t == "threads.event_default"),
        "{rows:?}"
    );
    let big = put_blob(
        &f,
        a,
        1001,
        &format!("log line by {NAME}\n{EMAIL}"),
        f.now(),
    )
    .await;
    let other_blob = put_blob(&f, other, 1001, "plain output", f.now()).await;

    let report = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();

    let (actor, payload) = payload_of(&f, a, 1001).await;
    assert_eq!(actor, Some(json!({"name": "[erased]"})));
    assert_eq!(
        payload,
        json!({"text": "Ask [erased] ([erased])", "by": user(1), "refs": ["[erased]"]})
    );
    assert_eq!(
        payload_of(&f, a, 1002).await.1,
        json!({"output": {"lines": ["from [erased]"], "n": 3}})
    );
    assert_eq!(
        payload_of(&f, other, 1001).await.1,
        json!({"text": "Nothing personal"})
    );
    let (content, bytes): (Vec<u8>, i64) =
        sqlx::query_as("SELECT content, bytes FROM threads.event_blob WHERE id = $1")
            .bind(big)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(content, b"log line by [erased]\n[erased]");
    assert_eq!(bytes, i64::try_from(content.len()).unwrap());
    let kept: Vec<u8> = sqlx::query_scalar("SELECT content FROM threads.event_blob WHERE id = $1")
        .bind(other_blob)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(kept, b"plain output");
    assert_eq!(
        count_of(&report, "threads.event", &EraseAction::Redacted),
        2
    );
    assert_eq!(
        count_of(&report, "threads.event_blob", &EraseAction::Redacted),
        1
    );
    // A re-run finds nothing.
    let again = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
}

#[tokio::test]
async fn thread_text_commands_approvals_context_and_acceptances_are_redacted() {
    let f = Fx::new().await;
    let t = f.start("Plain goal").await;
    let id = thread_id(&f, &t.summary.key).await;
    let plain = f.start("Another plain goal").await;
    let plain_id = thread_id(&f, &plain.summary.key).await;
    sqlx::query(
        "UPDATE threads.thread SET title = $2, goal = $3, result = $4, failure_detail = $5, \
         context_text = $6, first_input_draft = $7 WHERE id = $1",
    )
    .bind(id)
    .bind(format!("Call {NAME}"))
    .bind(format!("Ask {HANDLE} about it"))
    .bind(format!("Done for {EMAIL}"))
    .bind(format!("{NAME} was unreachable"))
    .bind(format!("Context from {NAME}"))
    // A first message held for its files (TC6) is free text too.
    .bind(format!("Held for {NAME}"))
    .execute(f.test.admin())
    .await
    .unwrap();
    let version: i64 = n(
        &f,
        &format!("SELECT version FROM threads.thread WHERE id = '{id}'"),
    )
    .await;
    put_command(
        &f,
        id,
        500,
        json!({"text": format!("hello {NAME}"), "refs": []}),
        f.now(),
        true,
    )
    .await;
    let approval = put_approval(
        &f,
        id,
        json!({"command": format!("mail {EMAIL}")}),
        &format!("{NAME} approved"),
        "resolved",
        f.now(),
    )
    .await;
    let entity = f.entity("T", 205, "Plan", "org", &[], None).await;
    sqlx::query(
        "INSERT INTO threads.context_ref (id, thread_id, ref, entity_id, note, added_by) \
         VALUES ($1, $2, 'T-205', $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(entity)
    .bind(format!("see {NAME}"))
    .bind(user(1).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.pooled_acceptance (id, accepted_by, note, reference) VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(user(1).as_uuid())
    .bind(format!("accepted by {NAME}"))
    .bind(format!("ticket {EMAIL}"))
    .execute(f.test.admin())
    .await
    .unwrap();
    let before_events: i64 = n(&f, "SELECT count(*) FROM events.outbox").await;
    let plain_version: i64 = n(
        &f,
        &format!("SELECT version FROM threads.thread WHERE id = '{plain_id}'"),
    )
    .await;

    let report = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();

    let row = sqlx::query(
        "SELECT title, goal, result, failure_detail, context_text, first_input_draft, version \
         FROM threads.thread WHERE id = $1",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        row.get::<Option<String>, _>("first_input_draft").as_deref(),
        Some("Held for [erased]")
    );
    assert_eq!(row.get::<String, _>("title"), "Call [erased]");
    assert_eq!(row.get::<String, _>("goal"), "Ask [erased] about it");
    assert_eq!(
        row.get::<Option<String>, _>("result").as_deref(),
        Some("Done for [erased]")
    );
    assert_eq!(
        row.get::<Option<String>, _>("failure_detail").as_deref(),
        Some("[erased] was unreachable")
    );
    assert_eq!(
        row.get::<String, _>("context_text"),
        "Context from [erased]"
    );
    assert_eq!(row.get::<i64, _>("version"), version + 1);
    let graph_title: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(graph_title, "Call [erased]");
    let untouched: i64 = n(
        &f,
        &format!("SELECT version FROM threads.thread WHERE id = '{plain_id}'"),
    )
    .await;
    assert_eq!(untouched, plain_version);
    let command: Value = sqlx::query_scalar(
        "SELECT payload FROM threads.driver_command WHERE thread_id = $1 AND seq = 500",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(command, json!({"text": "hello [erased]", "refs": []}));
    let (request, message): (Value, String) =
        sqlx::query_as("SELECT request, message FROM threads.approval WHERE id = $1")
            .bind(approval)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(request, json!({"command": "mail [erased]"}));
    assert_eq!(message, "[erased] approved");
    let note: String =
        sqlx::query_scalar("SELECT note FROM threads.context_ref WHERE thread_id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(note, "see [erased]");
    let (note, reference): (String, String) =
        sqlx::query_as("SELECT note, reference FROM threads.pooled_acceptance")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        (note.as_str(), reference.as_str()),
        ("accepted by [erased]", "ticket [erased]")
    );
    // No event is emitted: an event diff would carry the old text again.
    assert_eq!(
        n(&f, "SELECT count(*) FROM events.outbox").await,
        before_events
    );
    assert_eq!(
        count_of(&report, "threads.thread", &EraseAction::Redacted),
        1
    );
    assert_eq!(
        count_of(&report, "threads.driver_command", &EraseAction::Redacted),
        1
    );
    assert_eq!(
        count_of(&report, "threads.approval", &EraseAction::Redacted),
        1
    );
    assert_eq!(
        count_of(&report, "threads.context_ref", &EraseAction::Redacted),
        1
    );
    assert_eq!(
        count_of(&report, "threads.pooled_acceptance", &EraseAction::Redacted),
        1
    );
}

#[tokio::test]
async fn session_archives_and_console_recordings_of_affected_threads_are_deleted() {
    let f = Fx::new().await;
    let mentioned = f.start("Plain goal").await;
    let owned = f
        .service
        .create(&f.cx(member(2)), start_input("Subject's own thread"))
        .await
        .unwrap();
    let unrelated = f.start("Unrelated goal").await;
    let (mentioned, owned, unrelated) = (
        thread_id(&f, &mentioned.summary.key).await,
        thread_id(&f, &owned.summary.key).await,
        thread_id(&f, &unrelated.summary.key).await,
    );
    sqlx::query("UPDATE threads.thread SET goal = $2 WHERE id = $1")
        .bind(mentioned)
        .bind(format!("Ask {NAME}"))
        .execute(f.test.admin())
        .await
        .unwrap();
    for (thread, tag) in [(mentioned, 'a'), (owned, 'b'), (unrelated, 'c')] {
        put_archive(&f, thread, tag, f.now()).await;
    }

    let report = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();

    let left: Vec<Uuid> =
        sqlx::query_scalar("SELECT thread_id FROM threads.session_archive ORDER BY 1")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(left, [unrelated]);
    assert_eq!(
        n(&f, "SELECT count(*) FROM threads.session_archive_part").await,
        1
    );
    assert_eq!(
        count_of(&report, "threads.session_archive", &EraseAction::Deleted),
        2
    );
    let calls = f.console.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let mut asked = calls[0].clone();
    asked.sort();
    let mut expected = vec![mentioned, owned];
    expected.sort();
    assert_eq!(asked, expected, "only the affected threads");
    assert_eq!(
        count_of(&report, "console.recordings", &EraseAction::Deleted),
        2
    );
}

/// Review M3: the purge targets are found before anything is redacted, so a failed recording
/// purge is retried for the same threads, including one the subject does not own whose only
/// mention is an event payload.
#[tokio::test]
async fn a_failed_recording_purge_is_retried_for_the_same_threads() {
    let f = Fx::new().await;
    let foreign = f.start("Plain goal").await;
    let foreign = thread_id(&f, &foreign.summary.key).await;
    put_event(
        &f,
        foreign,
        1,
        f.now(),
        "message",
        None,
        json!({"text": format!("Ask {NAME}")}),
    )
    .await;
    put_archive(&f, foreign, 'a', f.now()).await;
    f.console
        .fail_next
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let h = handler(&f);
    let first = h
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await;
    assert!(
        matches!(first, Err(PrivacyError::Unavailable(_))),
        "{first:?}"
    );

    let report = h
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    let calls = f.console.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[1], [foreign], "the retry names the same thread");
    assert_eq!(
        n(&f, "SELECT count(*) FROM threads.session_archive").await,
        0
    );
    let (_, payload) = payload_of(&f, foreign, 1).await;
    assert!(!payload.to_string().contains("Rowan"), "{payload}");
    assert_eq!(
        count_of(&report, "console.recordings", &EraseAction::Deleted),
        1
    );
}

#[tokio::test]
async fn a_held_thread_is_retained_in_every_store_and_reported() {
    let f = Fx::new().await;
    let t = f.start("Plain goal").await;
    let id = thread_id(&f, &t.summary.key).await;
    sqlx::query("UPDATE threads.thread SET goal = $2 WHERE id = $1")
        .bind(id)
        .bind(format!("Ask {NAME}"))
        .execute(f.test.admin())
        .await
        .unwrap();
    put_event(
        &f,
        id,
        1001,
        f.now(),
        "message.user",
        None,
        json!({"text": NAME}),
    )
    .await;
    put_blob(&f, id, 1001, NAME, f.now()).await;
    put_archive(&f, id, 'a', f.now()).await;
    put_command(&f, id, 500, json!({"text": NAME}), f.now(), true).await;
    put_approval(&f, id, json!({"c": NAME}), "ok", "resolved", f.now()).await;

    let report = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::new([id])),
            &subject(2),
            EraseMode::Delete,
        )
        .await
        .unwrap();

    let goal: String = sqlx::query_scalar("SELECT goal FROM threads.thread WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(goal, format!("Ask {NAME}"));
    assert_eq!(payload_of(&f, id, 1001).await.1, json!({"text": NAME}));
    assert_eq!(
        n(&f, "SELECT count(*) FROM threads.session_archive").await,
        1
    );
    assert!(
        f.console.calls().is_empty(),
        "a held thread's recordings stay"
    );
    assert_eq!(count_of(&report, "threads.session_archive", &held()), 1);
    for store in [
        "threads.thread",
        "threads.event",
        "threads.event_blob",
        "threads.driver_command",
        "threads.approval",
    ] {
        assert_eq!(count_of(&report, store, &held()), 1, "{store}");
        assert_eq!(
            count_of(&report, store, &EraseAction::Redacted),
            0,
            "{store}"
        );
    }
}

#[tokio::test]
async fn delete_removes_the_personal_seat_freeze_and_handovers_but_pseudonymize_keeps_them() {
    for mode in [EraseMode::Delete, EraseMode::Pseudonymize] {
        let f = Fx::new().await;
        let t = f.start("Plain goal").await;
        let id = thread_id(&f, &t.summary.key).await;
        let mine = seat(&f, 2, "personal", "Rowan seat", true).await;
        let theirs = seat(&f, 4, "personal", "Other seat", true).await;
        let org = seat(&f, 2, "org_seat", "Org seat", false).await;
        sqlx::query(
            "INSERT INTO threads.user_freeze (user_id, frozen_by) VALUES ($1, $2), ($3, $2)",
        )
        .bind(user(2).as_uuid())
        .bind(user(1).as_uuid())
        .bind(user(4).as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
        for (from, to) in [(2, 3), (4, 3), (5, 2)] {
            sqlx::query(
                "INSERT INTO threads.thread_handover (id, thread_id, from_user, to_user, requested_by, phase) \
                 VALUES ($1, $2, $3, $4, $3, 'completed')",
            )
            .bind(Uuid::now_v7())
            .bind(id)
            .bind(user(from).as_uuid())
            .bind(user(to).as_uuid())
            .execute(f.test.admin())
            .await
            .unwrap();
        }

        let report = handler(&f)
            .erase(&pcx(&f, LegalHolds::empty()), &subject(2), mode)
            .await
            .unwrap();

        let buckets: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM threads.capacity_bucket ORDER BY label")
                .fetch_all(f.test.admin())
                .await
                .unwrap();
        let freezes = n(&f, "SELECT count(*) FROM threads.user_freeze").await;
        let handovers = n(&f, "SELECT count(*) FROM threads.thread_handover").await;
        if mode == EraseMode::Delete {
            assert!(!buckets.contains(&mine), "the personal seat is gone");
            assert!(buckets.contains(&theirs) && buckets.contains(&org));
            assert_eq!(
                n(
                    &f,
                    &format!(
                        "SELECT count(*) FROM threads.pool_credential WHERE bucket_id = '{mine}'"
                    )
                )
                .await,
                0
            );
            assert_eq!(
                n(&f, "SELECT count(*) FROM threads.pool_credential").await,
                2
            );
            assert_eq!(
                n(
                    &f,
                    &format!("SELECT count(*) FROM threads.pool_usage WHERE bucket_id = '{mine}'")
                )
                .await,
                0
            );
            assert_eq!(n(&f, "SELECT count(*) FROM threads.pool_lease").await, 1);
            assert_eq!(freezes, 1);
            assert_eq!(handovers, 1);
            assert_eq!(
                count_of(&report, "threads.capacity_bucket", &EraseAction::Deleted),
                1
            );
            assert_eq!(
                count_of(&report, "threads.pool_credential", &EraseAction::Deleted),
                1
            );
            assert_eq!(
                count_of(&report, "threads.user_freeze", &EraseAction::Deleted),
                1
            );
            assert_eq!(
                count_of(&report, "threads.thread_handover", &EraseAction::Deleted),
                2
            );
            assert!(!report.has_pending());
        } else {
            assert_eq!(buckets.len(), 3);
            assert_eq!((freezes, handovers), (2, 3));
            assert_eq!(report.total_changed(), 0, "{report:?}");
        }
    }
}

/// A seat held by `holder` with a credential, usage and (for `leased`) a released lease.
pub(crate) async fn seat(f: &Fx, holder: u128, sharing: &str, label: &str, leased: bool) -> Uuid {
    let bucket = Uuid::now_v7();
    let credential = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.capacity_bucket (id, label, provider, plan, sharing, holder_id, slots, status, created_by) \
         VALUES ($1, $2, 'anthropic', '', $3, $4, 1, 'ok', $4)",
    )
    .bind(bucket)
    .bind(label)
    .bind(sharing)
    .bind(user(holder).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.pool_credential (id, bucket_id, credential_type, ciphertext, nonce, key_id, fingerprint, created_by) \
         VALUES ($1, $2, 'claude_oauth_token', '\\x00', '\\x00', 'k1', 'abcd1234', $3)",
    )
    .bind(credential)
    .bind(bucket)
    .bind(user(holder).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.pool_usage (bucket_id, window_kind, used_pct, source) VALUES ($1, 'five_hour', 10, 'probe')",
    )
    .bind(bucket)
    .execute(f.test.admin())
    .await
    .unwrap();
    if leased {
        lease(f, bucket, credential, "released").await;
    }
    bucket
}

pub(crate) async fn lease(f: &Fx, bucket: Uuid, credential: Uuid, state: &str) {
    let fence: i64 = n(
        f,
        "SELECT coalesce(max(fence), 0) + 1 FROM threads.pool_lease",
    )
    .await;
    sqlx::query(
        "INSERT INTO threads.pool_lease (id, state, fence, holder_kind, holder_ref, bucket_id, credential_id) \
         VALUES ($1, $2, $3, 'thread', 'TH-9', $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(state)
    .bind(fence)
    .bind(bucket)
    .bind(credential)
    .execute(f.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_seat_with_a_live_lease_is_pending_until_the_lease_is_released() {
    let f = Fx::new().await;
    let bucket = seat(&f, 2, "personal", "Rowan seat", false).await;
    let credential: Uuid =
        sqlx::query_scalar("SELECT id FROM threads.pool_credential WHERE bucket_id = $1")
            .bind(bucket)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    lease(&f, bucket, credential, "active").await;
    let h = handler(&f);
    let cx = pcx(&f, LegalHolds::empty());

    let first = h.erase(&cx, &subject(2), EraseMode::Delete).await.unwrap();
    assert!(first.has_pending(), "{first:?}");
    assert_eq!(first.pending[0].store, "threads.capacity_bucket");
    assert_eq!(
        n(&f, "SELECT count(*) FROM threads.capacity_bucket").await,
        1
    );

    sqlx::query("UPDATE threads.pool_lease SET state = 'released'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let second = h.erase(&cx, &subject(2), EraseMode::Delete).await.unwrap();
    assert!(!second.has_pending(), "{second:?}");
    assert_eq!(
        n(&f, "SELECT count(*) FROM threads.capacity_bucket").await,
        0
    );
    assert_eq!(
        n(&f, "SELECT count(*) FROM threads.pool_credential").await,
        0
    );
}

#[tokio::test]
async fn expire_deletes_transcript_rows_older_than_twelve_months_except_held_threads() {
    let f = Fx::new().await;
    let a = f.start("Old and new").await;
    let kept = f.start("Held thread").await;
    let (a, kept) = (
        thread_id(&f, &a.summary.key).await,
        thread_id(&f, &kept.summary.key).await,
    );
    let old = ago(&f, 400);
    let fresh = ago(&f, 60);
    for thread in [a, kept] {
        put_event(
            &f,
            thread,
            2001,
            old,
            "message.user",
            None,
            json!({"text": "old"}),
        )
        .await;
        put_event(
            &f,
            thread,
            2002,
            fresh,
            "message.user",
            None,
            json!({"text": "new"}),
        )
        .await;
        put_blob(&f, thread, 2001, "old blob", old).await;
        put_blob(&f, thread, 2002, "new blob", fresh).await;
        sqlx::query(
            "INSERT INTO threads.event_receipt (thread_id, event_id, seq, received_at) VALUES ($1, $2, 2001, $3), ($1, $4, 2002, $5)",
        )
        .bind(thread)
        .bind(Uuid::now_v7())
        .bind(old)
        .bind(Uuid::now_v7())
        .bind(fresh)
        .execute(f.test.admin())
        .await
        .unwrap();
        put_command(&f, thread, 600, json!({"t": "old"}), old, true).await;
        put_command(
            &f,
            thread,
            601,
            json!({"t": "old but not acked"}),
            old,
            false,
        )
        .await;
        put_command(&f, thread, 602, json!({"t": "new"}), fresh, true).await;
        put_approval(&f, thread, json!({}), "old", "resolved", old).await;
        put_approval(&f, thread, json!({}), "old pending", "pending", old).await;
        put_approval(&f, thread, json!({}), "new", "resolved", fresh).await;
        put_archive(&f, thread, 'a', old).await;
        put_archive(&f, thread, 'b', fresh).await;
    }

    let report = handler(&f)
        .expire(
            &pcx(&f, LegalHolds::new([kept])),
            &cutoffs(&f, LegalHolds::new([kept])),
        )
        .await
        .unwrap();

    // Rows of the fixture only: the threads' own start-up rows are fresh and not counted.
    let per_thread = |table: &'static str, filter: &'static str, thread: Uuid| {
        let f = &f;
        async move {
            n(
                f,
                &format!("SELECT count(*) FROM {table} WHERE thread_id = '{thread}' AND {filter}"),
            )
            .await
        }
    };
    // The unheld thread keeps only what is newer than the cutoff (and what must stay: a command
    // not yet acknowledged, an approval still pending); the held thread keeps everything.
    for (table, filter, left_for_a, left_for_held) in [
        ("threads.event", "seq >= 2001", 1, 2),
        ("threads.event_blob", "seq >= 2001", 1, 2),
        ("threads.event_receipt", "seq >= 2001", 1, 2),
        ("threads.driver_command", "seq >= 600", 2, 3),
        ("threads.approval", "true", 2, 3),
        ("threads.session_archive", "true", 1, 2),
        ("threads.session_archive_part", "true", 1, 2),
    ] {
        assert_eq!(per_thread(table, filter, a).await, left_for_a, "{table}");
        assert_eq!(
            per_thread(table, filter, kept).await,
            left_for_held,
            "{table}"
        );
    }
    let rule = "threads.transcripts";
    assert_eq!(
        report
            .entries
            .iter()
            .filter(|e| e.rule == rule && e.store == "threads.event")
            .map(|e| e.deleted)
            .sum::<u64>(),
        1
    );
    assert_eq!(report.total_deleted(), 7, "{report:?}");
    // A re-run deletes nothing.
    let again = handler(&f)
        .expire(
            &pcx(&f, LegalHolds::new([kept])),
            &cutoffs(&f, LegalHolds::new([kept])),
        )
        .await
        .unwrap();
    assert_eq!(again.total_deleted(), 0, "{again:?}");
}

#[tokio::test]
async fn event_partitions_drops_only_empty_partitions_older_than_the_cutoff() {
    let f = Fx::new().await;
    let t = f.start("Partitions").await;
    let id = thread_id(&f, &t.summary.key).await;
    // Partitions of January to March 2024, created the way the job creates them.
    let early = Timestamp::from_jiff("2024-01-15T00:00:00Z".parse::<jiff::Timestamp>().unwrap());
    assert_eq!(
        sweeps::event_partitions(f.test.admin(), early)
            .await
            .unwrap(),
        3
    );
    // February holds a row (for instance a held thread's), so it must stay.
    put_event(
        &f,
        id,
        3001,
        Timestamp::from_jiff("2024-02-10T00:00:00Z".parse::<jiff::Timestamp>().unwrap()),
        "message.user",
        None,
        json!({"text": "kept"}),
    )
    .await;
    // Today (October 2026): the cutoff is October 2025, so all three are older.
    sweeps::event_partitions(f.test.admin(), f.now())
        .await
        .unwrap();
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
         WHERE i.inhparent = 'threads.event'::regclass ORDER BY 1",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        names,
        [
            "event_default",
            "event_p202402",
            "event_p202610",
            "event_p202611",
            "event_p202612"
        ],
        "empty old partitions are dropped, the one with a row and the recent ones stay"
    );
    // Once the row is gone the partition goes with the next run; recent empty ones never do.
    sqlx::query("DELETE FROM threads.event WHERE seq = 3001")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        sweeps::drop_expired_partitions(f.test.admin(), f.now())
            .await
            .unwrap(),
        1
    );
    let left: i64 = n(
        &f,
        "SELECT count(*) FROM pg_inherits WHERE inhparent = 'threads.event'::regclass",
    )
    .await;
    assert_eq!(left, 4);
}

#[tokio::test]
async fn export_lists_owned_threads_and_sent_messages_with_the_threads_acl() {
    let f = Fx::new().await;
    let owned = f
        .service
        .create(&f.cx(member(2)), start_input("Subject's thread"))
        .await
        .unwrap();
    let classed = f
        .service
        .create(&f.cx(member(2)), start_input("Subject's classed thread"))
        .await
        .unwrap();
    let other = f.start("Not theirs").await;
    let (owned_id, classed_id, other_id) = (
        thread_id(&f, &owned.summary.key).await,
        thread_id(&f, &classed.summary.key).await,
        thread_id(&f, &other.summary.key).await,
    );
    sqlx::query(
        "UPDATE graph.entity SET data_class = 'revenue', data_classes = ARRAY['revenue', 'crm.pii'], \
         visibility = 'restricted', acl_principals = ARRAY[$2::uuid] WHERE id = $1",
    )
    .bind(classed_id)
    .bind(user(2).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    put_event(
        &f,
        owned_id,
        1001,
        f.now(),
        "message.user",
        None,
        json!({"text": "Hello from two", "by": user(2).as_uuid()}),
    )
    .await;
    put_event(
        &f,
        other_id,
        1001,
        f.now(),
        "message.user",
        None,
        json!({"text": "Two also writes here", "by": user(2).as_uuid()}),
    )
    .await;
    put_event(
        &f,
        other_id,
        1002,
        f.now(),
        "message.user",
        None,
        json!({"text": "Written by one", "by": user(1).as_uuid()}),
    )
    .await;

    let bundle = handler(&f)
        .export(&pcx(&f, LegalHolds::empty()), &subject(2))
        .await
        .unwrap();
    assert_eq!(bundle.module, "threads");
    let threads = bundle
        .sections
        .iter()
        .find(|s| s.store == "threads.thread")
        .unwrap();
    assert_eq!(threads.rows.len(), 2);
    let row = |key: &str| {
        threads
            .rows
            .iter()
            .find(|r| r.data["ref"] == key)
            .unwrap_or_else(|| panic!("no row for {key}"))
    };
    let plain = row(&owned.summary.key);
    assert_eq!(plain.data["title"], "Subject's thread");
    assert_eq!(plain.data["relation"], "owner");
    assert!(plain.data["created_at"].is_string() && plain.data["updated_at"].is_string());
    assert_eq!(plain.acl.as_ref().unwrap().visibility, RowVisibility::Org);
    let acl = row(&classed.summary.key).acl.as_ref().unwrap();
    assert_eq!(acl.visibility, RowVisibility::Restricted);
    assert!(acl.principals.contains(&user(2).as_uuid()));
    let mut classes: Vec<&str> = acl.data_classes.iter().map(|c| c.as_str()).collect();
    classes.sort_unstable();
    assert_eq!(classes, ["crm.pii", "revenue"]);
    let messages = bundle
        .sections
        .iter()
        .find(|s| s.store == "threads.event")
        .unwrap();
    let texts: Vec<&str> = messages
        .rows
        .iter()
        .map(|r| r.data["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["Hello from two", "Two also writes here"]);
    assert!(messages.rows.iter().all(|r| r.acl.is_some()));
    // The text of other people's messages never appears.
    assert!(
        !serde_json::to_string(&bundle)
            .unwrap()
            .contains("Written by one")
    );
}

#[tokio::test]
async fn find_counts_the_subjects_rows() {
    let f = Fx::new().await;
    let owned = f
        .service
        .create(&f.cx(member(2)), start_input(&format!("Talk to {NAME}")))
        .await
        .unwrap();
    let id = thread_id(&f, &owned.summary.key).await;
    put_event(
        &f,
        id,
        1001,
        f.now(),
        "message.user",
        None,
        json!({"text": EMAIL}),
    )
    .await;
    seat(&f, 2, "personal", "Rowan seat", false).await;
    let found = handler(&f)
        .find(&pcx(&f, LegalHolds::empty()), &subject(2))
        .await
        .unwrap();
    let get = |store: &str, relation: &str| {
        found
            .iter()
            .find(|x| x.store == store && x.relation == relation)
            .map_or(0, |x| x.count)
    };
    assert_eq!(get("threads.thread", "owner"), 1);
    assert_eq!(get("threads.thread", "text"), 1);
    assert!(get("threads.event", "text") >= 1);
    assert_eq!(get("threads.capacity_bucket", "holder"), 1);
    assert_eq!(get("threads.thread_member", "member"), 1);
}

#[tokio::test]
async fn a_non_system_caller_is_refused() {
    let f = Fx::new().await;
    let h = handler(&f);
    let cx = PrivacyCtx {
        ctx: f.cx(member(1)),
        holds: LegalHolds::empty(),
        request: None,
    };
    let s = subject(2);
    assert_eq!(h.find(&cx, &s).await.unwrap_err(), PrivacyError::Forbidden);
    assert_eq!(
        h.export(&cx, &s).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.erase(&cx, &s, EraseMode::Delete).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.expire(&cx, &cutoffs(&f, LegalHolds::empty()))
            .await
            .unwrap_err(),
        PrivacyError::Forbidden
    );
}

#[tokio::test]
async fn the_entry_lists_every_table_once_and_the_transcript_rule() {
    let f = Fx::new().await;
    let entry = privacy_entry(Arc::new(handler(&f)));
    let stores: Vec<&str> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter().copied())
        .chain(entry.not_personal.iter().copied())
        .collect();
    // The partitioned parent stands for its monthly partitions.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT 'threads.' || c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'threads' AND c.relkind IN ('r', 'p') AND NOT c.relispartition AND c.relname NOT LIKE '\\_%' ORDER BY 1",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    for table in tables
        .iter()
        .map(String::as_str)
        .chain(["threads.event_default"])
    {
        assert_eq!(
            stores.iter().filter(|s| **s == table).count(),
            1,
            "{table} is listed exactly once"
        );
    }
    let rule = entry
        .retention
        .iter()
        .find(|r| r.key == "threads.transcripts")
        .unwrap();
    assert!(matches!(rule.enforcement, Enforcement::Sweeper));
    assert_eq!(
        rule.default.cutoff_from(f.now()),
        wrapt_privacy_api::Retention::Months(12).cutoff_from(f.now())
    );
    assert!(matches!(
        entry
            .retention
            .iter()
            .find(|r| r.key == "threads.snapshots")
            .unwrap()
            .enforcement,
        Enforcement::ModuleJob("threads.tiering")
    ));
}

/// A company seat carrying a subject's email in its account email and its generated label.
async fn emailed_seat(f: &Fx, label: &str, email: Option<&str>, auto: bool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.capacity_bucket (id, label, provider, plan, sharing, slots, status, created_by, \
             account_email, plan_source, label_auto) \
         VALUES ($1, $2, 'anthropic', 'Claude Max', 'pooled', 2, 'ok', $3, $4, 'credential', $5)",
    )
    .bind(id)
    .bind(label)
    .bind(user(4).as_uuid())
    .bind(email)
    .bind(auto)
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

fn email_only_subject() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.emails = vec![EMAIL.to_owned()];
    s.normalized()
}

#[tokio::test]
async fn an_email_only_subject_is_found_exported_and_erased_from_company_seats() {
    let f = Fx::new().await;
    let mine = emailed_seat(&f, &format!("Claude Max · {EMAIL}"), Some(EMAIL), true).await;
    let typed = emailed_seat(&f, &format!("seat of {EMAIL}"), None, false).await;
    let other = emailed_seat(
        &f,
        "Claude Max · other@wrapt.example",
        Some("other@wrapt.example"),
        true,
    )
    .await;
    let h = handler(&f);
    let cx = pcx(&f, LegalHolds::empty());
    let s = email_only_subject();

    let found = h.find(&cx, &s).await.unwrap();
    let hits = found
        .iter()
        .find(|x| x.store == "threads.capacity_bucket" && x.relation == "text")
        .map_or(0, |x| x.count);
    assert_eq!(hits, 2, "{found:?}");

    let bundle = h.export(&cx, &s).await.unwrap();
    let section = bundle
        .sections
        .iter()
        .find(|x| x.store == "threads.capacity_bucket")
        .expect("seats are exported");
    assert_eq!(section.rows.len(), 2);
    assert!(
        section
            .rows
            .iter()
            .all(|r| r.data.to_string().contains(EMAIL))
    );

    let report = h.erase(&cx, &s, EraseMode::Delete).await.unwrap();
    assert_eq!(
        count_of(&report, "threads.capacity_bucket", &EraseAction::Redacted),
        2,
        "{report:?}"
    );
    let row = |id: Uuid| {
        let f = &f;
        async move {
            sqlx::query_as::<_, (String, Option<String>)>(
                "SELECT label, account_email FROM threads.capacity_bucket WHERE id = $1",
            )
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap()
        }
    };
    let (label, email) = row(mine).await;
    assert_eq!((label.as_str(), email), ("Claude Max", None));
    let (label, email) = row(typed).await;
    assert!(
        !label.contains('@') && label.starts_with("Claude "),
        "{label}"
    );
    assert_eq!(email, None);
    let (label, email) = row(other).await;
    assert_eq!(label, "Claude Max · other@wrapt.example");
    assert_eq!(email.as_deref(), Some("other@wrapt.example"));
    assert!(
        h.find(&cx, &s)
            .await
            .unwrap()
            .iter()
            .all(|x| x.store != "threads.capacity_bucket")
    );
}
