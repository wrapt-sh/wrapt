//! The export and the restore end to end (OV4f Group D2, plan D4 to D6): a frozen source exports a
//! bundle, the parts go to a fresh claimed target through the protocol, and the target's real
//! pipeline restores it, verifies the keys and finishes. Needs `WRAPT_TEST_PG_BIN`.

use uuid::Uuid;

use crate::fx::World;
use crate::mv::{Dst, Upload, pg_bin, seat_key, seat_row, source, upload};

/// Exports the frozen source, uploads it with `how` and returns what the target made of it.
async fn restore_with(
    w: &World,
    dst: &Dst,
    attempt: Uuid,
    how: Upload,
) -> (String, Option<String>, Option<String>) {
    w.freeze(attempt).await;
    let bundle = w.t.app.export_move_bundle(attempt).await.unwrap();
    let connected = dst.connect(&w.t.app).await;
    let finished = upload(&w.t.app, dst, &connected, &bundle, how).await;
    assert!(finished.is_ok(), "{:?}", finished.error_code());
    dst.settle().await
}

async fn count(dst: &Dst, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(dst.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_bundle_from_a_newer_version_is_refused_before_the_database_is_touched() {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let dst = Dst::new(&bin, &[]).await;
    sqlx::query(
        "INSERT INTO settings._sqlx_migrations \
         (version, description, installed_on, success, checksum, execution_time) \
         VALUES (29991231235959, 'from the future', now(), true, '\\x01'::bytea, 1)",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let (state, reason, detail) = restore_with(&w, &dst, attempt, Upload::default()).await;
    assert_eq!(
        (state.as_str(), reason.as_deref()),
        ("failed", Some("bundle_newer"))
    );
    let detail = detail.unwrap();
    assert!(
        detail.contains("29991231235959") && detail.contains("settings"),
        "{detail}"
    );
    // Nothing was emptied: the target's own schemas and migrations are all there.
    assert_eq!(
        count(
            &dst,
            "SELECT count(*) FROM settings._sqlx_migrations WHERE version = 29991231235959"
        )
        .await,
        0
    );
    assert!(count(&dst, "SELECT count(*) FROM settings._sqlx_migrations").await > 0);
    assert_eq!(dst.mode().await, "receiving");
}

#[tokio::test]
async fn a_checksum_mismatch_is_refused_as_incompatible() {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let dst = Dst::new(&bin, &[]).await;
    sqlx::query(
        "UPDATE settings._sqlx_migrations SET checksum = '\\x02'::bytea \
         WHERE version = (SELECT min(version) FROM settings._sqlx_migrations)",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let (state, reason, _) = restore_with(&w, &dst, attempt, Upload::default()).await;
    assert_eq!(
        (state.as_str(), reason.as_deref()),
        ("failed", Some("bundle_incompatible"))
    );
    assert!(count(&dst, "SELECT count(*) FROM settings._sqlx_migrations").await > 0);
}

#[tokio::test]
async fn a_wrong_data_key_a_missing_last_part_and_a_substituted_part_are_corrupt() {
    let Some(bin) = pg_bin() else { return };
    for how in [
        Upload {
            wrong_dk: true,
            ..Upload::default()
        },
        Upload {
            only_first: Some(2),
            ..Upload::default()
        },
        Upload {
            substitute: Some((1, 2)),
            ..Upload::default()
        },
    ] {
        let (w, attempt) = source(&bin, &[]).await;
        let dst = Dst::new(&bin, &[]).await;
        let (state, reason, _) = restore_with(&w, &dst, attempt, how).await;
        assert_eq!(
            (state.as_str(), reason.as_deref()),
            ("failed", Some("bundle_corrupt"))
        );
    }
}

#[tokio::test]
async fn a_wrong_imported_seat_key_stops_the_restore_before_the_target_accepts_traffic() {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[("WRAPT__THREADS__SEAT_KEY", &seat_key(6))]).await;
    let dst = Dst::new(&bin, &[]).await;
    seat_row(&w, 6).await;
    w.freeze(attempt).await;
    let wrong = seat_key(7);
    let bundle =
        w.t.app
            .export_move_bundle_with(
                attempt,
                &move |request| {
                    for (name, value) in &mut request.key_values {
                        if name == "threads_seat_key" {
                            *value = wrapt_config::Secret::new(wrong.clone());
                        }
                    }
                },
                &|env| Box::new(env),
            )
            .await
            .unwrap();
    let connected = dst.connect(&w.t.app).await;
    let finished = upload(&w.t.app, &dst, &connected, &bundle, Upload::default()).await;
    assert!(finished.is_ok());
    let (state, reason, detail) = dst.settle().await;
    assert_eq!(
        (state.as_str(), reason.as_deref(), detail.as_deref()),
        ("failed", Some("key_mismatch"), Some("threads_seat_key"))
    );
    // Still fenced, and nobody was resumed or signed out of anything on the way.
    assert_eq!(dst.mode().await, "receiving");
}

#[tokio::test]
async fn empty_stores_pass_on_their_check_value_and_a_key_the_source_never_set_is_not_required() {
    let Some(bin) = pg_bin() else { return };
    // The source has a seat key but no row; the target has another seat key of its own and the
    // source's console CA key was never configured.
    let (w, attempt) = source(&bin, &[("WRAPT__THREADS__SEAT_KEY", &seat_key(6))]).await;
    let dst = Dst::new(&bin, &[("WRAPT__THREADS__SEAT_KEY", &seat_key(9))]).await;
    let (state, reason, detail) = restore_with(&w, &dst, attempt, Upload::default()).await;
    assert_eq!(state, "ready", "{reason:?} {detail:?}");
}

/// Every schema and every function of a database, each with its owner and who may use it.
async fn functions(pool: &sqlx::PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "WITH own AS (SELECT oid, nspname, nspowner, nspacl FROM pg_namespace \
           WHERE nspname NOT LIKE 'pg\\_%' \
             AND nspname NOT IN ('information_schema', 'public', 'relocation')), \
         listed AS ( \
           SELECT nspname::text AS name, nspowner AS owner, nspacl AS acl FROM own \
           UNION ALL \
           SELECT p.oid::regprocedure::text, p.proowner, p.proacl FROM pg_proc p \
             JOIN own ON own.oid = p.pronamespace) \
         SELECT name || ' of ' || pg_get_userbyid(owner) || ' for ' || coalesce( \
             (SELECT string_agg(a::text, ', ' ORDER BY a::text) FROM unnest(acl) a), 'all') \
         FROM listed ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_new_server_has_every_function_of_the_database() {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let before = functions(w.t.test.admin()).await;
    let dst = Dst::new(&bin, &[]).await;
    let (state, reason, detail) = restore_with(&w, &dst, attempt, Upload::default()).await;
    assert_eq!(state, "ready", "{reason:?} {detail:?}");
    let after = functions(dst.t.test.admin()).await;
    let lost: Vec<&String> = before.iter().filter(|f| !after.contains(f)).collect();
    assert_eq!(lost, Vec::<&String>::new());
    assert_eq!(after.len(), before.len());
}

#[tokio::test]
async fn an_unfinished_erasure_that_no_worker_can_finish_keeps_the_receive_failed() {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let dst = Dst::new(&bin, &[]).await;
    // The freeze finishes open erasures first, so the request is there after the freeze, as a
    // replay request the dump carries.
    w.freeze(attempt).await;
    let mut conn = w.t.test.admin().acquire().await.unwrap();
    let subject = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO privacy.subject (id, kind, identifiers, created_at, updated_at) \
         VALUES ($1, 'external_person', '{}', now(), now())",
    )
    .bind(subject)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO privacy.request (id, type, erase_mode, subject_id, source, status, received_at, \
         due_at, created_by, created_at, updated_at) \
         VALUES ($1, 'erasure', 'delete', $2, 'restore', 'in_progress', now(), now() + interval '30 days', \
         $3, now(), now())",
    )
    .bind(Uuid::now_v7())
    .bind(subject)
    .bind(crate::support::MAYA.as_uuid())
    .execute(&mut *conn)
    .await
    .unwrap();
    drop(conn);
    let bundle = w.t.app.export_move_bundle(attempt).await.unwrap();
    let connected = dst.connect(&w.t.app).await;
    assert!(
        upload(&w.t.app, &dst, &connected, &bundle, Upload::default())
            .await
            .is_ok()
    );
    let (state, reason, detail) = dst.settle().await;
    assert_eq!(
        (state.as_str(), reason.as_deref()),
        ("failed", Some("erasure_unfinished")),
        "{detail:?}"
    );
    assert_eq!(dst.mode().await, "receiving");
}
