//! The privacy schema (SV7 G1): constraints, the partial unique index on active holds, and the
//! privileges of the `harness_privacy` role.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{PgPool, query, query_scalar};
use uuid::Uuid;
use wrapt_testkit::TestDb;

fn sqlstate(e: &sqlx::Error) -> String {
    e.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default()
}

async fn user(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
         VALUES ($1, $2, $3, 'Rowan Vale', 'admin', 'active', now(), now())",
    )
    .bind(id)
    .bind(format!("{id}@wrapt.example"))
    .bind(format!("@u{}", &id.simple().to_string()[20..]))
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn entity(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) \
         VALUES ($1, $2, 'tasks', 'task', 'A task', 'org')",
    )
    .bind(id)
    .bind(format!("ext:{id}"))
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn subject(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO privacy.subject (id, kind, identifiers, created_at, updated_at) \
         VALUES ($1, 'staff', '{}', now(), now())",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn request(
    pool: &PgPool,
    subject: Uuid,
    by: Uuid,
    kind: &str,
    mode: Option<&str>,
    status: &str,
) -> Result<(), sqlx::Error> {
    query(
        "INSERT INTO privacy.request (id, type, erase_mode, subject_id, source, status, received_at, due_at, \
           created_by, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, 'admin', $5, now(), now() + interval '30 days', $6, now(), now())",
    )
    .bind(Uuid::now_v7())
    .bind(kind)
    .bind(mode)
    .bind(subject)
    .bind(status)
    .bind(by)
    .execute(pool)
    .await
    .map(|_| ())
}

#[tokio::test]
async fn the_eight_tables_exist() {
    let test = TestDb::new().await.unwrap();
    let tables: Vec<String> = query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'privacy' AND table_type = 'BASE TABLE' AND table_name <> '_sqlx_migrations' \
         ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "consent",
            "legal_hold",
            "request",
            "request_task",
            "retention_override",
            "subject",
            "sweep",
            "tombstone"
        ]
    );
}

#[tokio::test]
async fn erase_mode_is_set_if_and_only_if_the_request_is_an_erasure() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let (s, u) = (subject(pool).await, user(pool).await);
    request(pool, s, u, "erasure", Some("delete"), "received")
        .await
        .unwrap();
    request(pool, s, u, "erasure", Some("pseudonymize"), "received")
        .await
        .unwrap();
    request(pool, s, u, "access", None, "received")
        .await
        .unwrap();
    for (kind, mode) in [
        ("erasure", None),
        ("access", Some("delete")),
        ("erasure", Some("purge")),
    ] {
        let e = request(pool, s, u, kind, mode, "received")
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&e), "23514", "{kind} {mode:?}");
    }
}

#[tokio::test]
async fn request_type_status_and_source_are_checked() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let (s, u) = (subject(pool).await, user(pool).await);
    for status in [
        "received",
        "verified",
        "in_progress",
        "completed",
        "failed",
        "closed",
        "rejected",
    ] {
        request(pool, s, u, "access", None, status).await.unwrap();
    }
    let e = request(pool, s, u, "access", None, "done")
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
    let e = request(pool, s, u, "export", None, "received")
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
    let e = query(
        "INSERT INTO privacy.request (id, type, subject_id, source, status, received_at, due_at, created_by, created_at, updated_at) \
         VALUES ($1, 'access', $2, 'phone', 'received', now(), now(), $3, now(), now())",
    )
    .bind(Uuid::now_v7())
    .bind(s)
    .bind(u)
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
    // A request needs an existing subject.
    let e = request(pool, Uuid::now_v7(), u, "access", None, "received")
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&e), "23503");
}

#[tokio::test]
async fn task_phase_and_status_are_checked_and_follow_the_request() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let (s, u) = (subject(pool).await, user(pool).await);
    request(pool, s, u, "access", None, "received")
        .await
        .unwrap();
    let request_id: Uuid = query_scalar("SELECT id FROM privacy.request")
        .fetch_one(pool)
        .await
        .unwrap();
    let task = |module: &'static str, phase: i32, status: &'static str| {
        let pool = pool.clone();
        async move {
            query(
                "INSERT INTO privacy.request_task (request_id, module, phase, status, updated_at) VALUES ($1, $2, $3, $4, now())",
            )
            .bind(request_id)
            .bind(module)
            .bind(phase)
            .bind(status)
            .execute(&pool)
            .await
        }
    };
    task("tasks", 1, "pending").await.unwrap();
    task("events", 2, "waiting").await.unwrap();
    assert_eq!(
        sqlstate(&task("tasks", 1, "pending").await.unwrap_err()),
        "23505"
    );
    assert_eq!(
        sqlstate(&task("notes", 3, "pending").await.unwrap_err()),
        "23514"
    );
    assert_eq!(
        sqlstate(&task("notes", 1, "queued").await.unwrap_err()),
        "23514"
    );
    query("DELETE FROM privacy.request WHERE id = $1")
        .bind(request_id)
        .execute(pool)
        .await
        .unwrap();
    let left: i64 = query_scalar("SELECT count(*) FROM privacy.request_task")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(left, 0, "tasks cascade with their request");
}

#[tokio::test]
async fn only_one_active_hold_per_entity() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let (e, u) = (entity(pool).await, user(pool).await);
    let hold = |released: bool| {
        let pool = pool.clone();
        async move {
            query(
                "INSERT INTO privacy.legal_hold (id, entity_id, entity_ref, reason, placed_by, placed_at, released_by, released_at, release_reason) \
                 VALUES ($1, $2, 'T-1', 'litigation', $3, now(), \
                   CASE WHEN $4 THEN $3 END, CASE WHEN $4 THEN now() END, CASE WHEN $4 THEN 'closed' END)",
            )
            .bind(Uuid::now_v7())
            .bind(e)
            .bind(u)
            .bind(released)
            .execute(&pool)
            .await
        }
    };
    hold(false).await.unwrap();
    assert_eq!(sqlstate(&hold(false).await.unwrap_err()), "23505");
    // Released holds do not count, so history can pile up and a new hold can follow.
    query("UPDATE privacy.legal_hold SET released_at = now(), released_by = $1, release_reason = 'done'")
        .bind(u)
        .execute(pool)
        .await
        .unwrap();
    hold(true).await.unwrap();
    hold(false).await.unwrap();
    // A hold needs an existing entity.
    let e = query(
        "INSERT INTO privacy.legal_hold (id, entity_id, entity_ref, reason, placed_by, placed_at) \
         VALUES ($1, $2, 'T-9', 'x', $3, now())",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(u)
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&e), "23503");
}

#[tokio::test]
async fn consent_override_tombstone_and_sweep_are_checked() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let u = user(pool).await;
    let consent = |purpose: &'static str, state: &'static str| {
        let pool = pool.clone();
        async move {
            query(
                "INSERT INTO privacy.consent (id, subject_ref, purpose, state, source, recorded_at, created_at) \
                 VALUES ($1, 'zoe.orsted@guest.example', $2, $3, 'meeting.invite', now(), now())",
            )
            .bind(Uuid::now_v7())
            .bind(purpose)
            .bind(state)
            .execute(&pool)
            .await
        }
    };
    consent("meeting_recording", "notice_given").await.unwrap();
    consent("marketing", "objected").await.unwrap();
    // ML1a: the purpose of granting Wrapt the right to send from a person's Gmail.
    consent("mail_send", "granted").await.unwrap();
    assert_eq!(
        sqlstate(&consent("tracking", "granted").await.unwrap_err()),
        "23514"
    );
    assert_eq!(
        sqlstate(&consent("marketing", "maybe").await.unwrap_err()),
        "23514"
    );

    let over = |days: i32| {
        let pool = pool.clone();
        async move {
            query(
                "INSERT INTO privacy.retention_override (rule, days, reason, set_by, set_at) \
                 VALUES ($1, $2, 'shorter', $3, now())",
            )
            .bind(format!("shell.rule{days}"))
            .bind(days)
            .bind(u)
            .execute(&pool)
            .await
        }
    };
    over(30).await.unwrap();
    assert_eq!(sqlstate(&over(0).await.unwrap_err()), "23514");
    assert_eq!(sqlstate(&over(-5).await.unwrap_err()), "23514");

    let tomb = |kind: &'static str, hash: &'static [u8]| {
        let pool = pool.clone();
        async move {
            query("INSERT INTO privacy.tombstone (id_hash, kind, request_id, erased_at) VALUES ($1, $2, $3, now())")
                .bind(hash)
                .bind(kind)
                .bind(Uuid::now_v7())
                .execute(&pool)
                .await
        }
    };
    tomb("email", b"hash-1").await.unwrap();
    assert_eq!(
        sqlstate(&tomb("email", b"hash-1").await.unwrap_err()),
        "23505"
    );
    assert_eq!(
        sqlstate(&tomb("phone", b"hash-2").await.unwrap_err()),
        "23514"
    );

    let sweep = |status: &'static str| {
        let pool = pool.clone();
        async move {
            query("INSERT INTO privacy.sweep (run_id, module, status, created_at) VALUES ($1, 'tasks', $2, now())")
                .bind(Uuid::now_v7())
                .bind(status)
                .execute(&pool)
                .await
        }
    };
    sweep("done").await.unwrap();
    assert_eq!(sqlstate(&sweep("waiting").await.unwrap_err()), "23514");

    let s = Uuid::now_v7();
    let e = query("INSERT INTO privacy.subject (id, kind, identifiers, created_at, updated_at) VALUES ($1, 'robot', '{}', now(), now())")
        .bind(s)
        .execute(pool)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
}

#[tokio::test]
async fn the_privacy_role_can_select_insert_update_and_delete() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let (u, e) = (user(pool).await, entity(pool).await);
    let mut tx = test.db().pool().begin().await.unwrap();
    query("SET LOCAL ROLE harness_privacy")
        .execute(&mut *tx)
        .await
        .unwrap();
    let role: String = query_scalar("SELECT current_user::text")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(role, "harness_privacy");

    let subject = Uuid::now_v7();
    let request = Uuid::now_v7();
    query("INSERT INTO privacy.subject (id, kind, identifiers, created_at, updated_at) VALUES ($1, 'staff', '{}', now(), now())")
        .bind(subject).execute(&mut *tx).await.unwrap();
    query(
        "INSERT INTO privacy.request (id, type, erase_mode, subject_id, source, status, received_at, due_at, created_by, created_at, updated_at) \
         VALUES ($1, 'erasure', 'delete', $2, 'admin', 'received', now(), now(), $3, now(), now())",
    ).bind(request).bind(subject).bind(u).execute(&mut *tx).await.unwrap();
    query("INSERT INTO privacy.request_task (request_id, module, phase, status, updated_at) VALUES ($1, 'tasks', 1, 'pending', now())")
        .bind(request).execute(&mut *tx).await.unwrap();
    query("INSERT INTO privacy.tombstone (id_hash, kind, request_id, erased_at) VALUES ('\\x01', 'email', $1, now())")
        .bind(request).execute(&mut *tx).await.unwrap();
    query("INSERT INTO privacy.sweep (run_id, module, status, created_at) VALUES ($1, 'tasks', 'pending', now())")
        .bind(Uuid::now_v7()).execute(&mut *tx).await.unwrap();
    query("INSERT INTO privacy.legal_hold (id, entity_id, entity_ref, reason, placed_by, placed_at) VALUES ($1, $2, 'T-1', 'x', $3, now())")
        .bind(Uuid::now_v7()).bind(e).bind(u).execute(&mut *tx).await.unwrap();
    query("INSERT INTO privacy.retention_override (rule, days, reason, set_by, set_at) VALUES ('shell.x', 10, 'x', $1, now())")
        .bind(u).execute(&mut *tx).await.unwrap();
    query("INSERT INTO privacy.consent (id, subject_ref, purpose, state, source, recorded_at, created_at) VALUES ($1, 'a@b.example', 'marketing', 'granted', 's', now(), now())")
        .bind(Uuid::now_v7()).execute(&mut *tx).await.unwrap();

    let n: i64 = query_scalar("SELECT count(*) FROM privacy.request WHERE status = 'received'")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(n, 1);
    let updated = query("UPDATE privacy.request SET status = 'verified' WHERE id = $1")
        .bind(request)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(updated.rows_affected(), 1);
    let updated = query("UPDATE privacy.legal_hold SET released_at = now() WHERE entity_id = $1")
        .bind(e)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(updated.rows_affected(), 1);
    for table in [
        "request_task",
        "tombstone",
        "sweep",
        "retention_override",
        "consent",
        "legal_hold",
    ] {
        let deleted = query(sqlx::AssertSqlSafe(format!("DELETE FROM privacy.{table}")))
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(deleted.rows_affected(), 1, "{table}");
    }
    query("DELETE FROM privacy.request")
        .execute(&mut *tx)
        .await
        .unwrap();
    query("DELETE FROM privacy.subject")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
}
