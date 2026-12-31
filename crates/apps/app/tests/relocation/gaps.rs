//! What a move must carry through (OV4f Group E2, plan D2 gaps and review B1, M5): object content
//! types, a moved file that downloads on the target and the files cleanup that runs there, an
//! erasure re-applied from the replay ledger before the target is ready, an integration credential
//! readable on the target with the imported key, `move reopen --target-never-served` with a real
//! erasure, and a target at another origin.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_app::relocation::host_cli::run_reopen;
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_jobs::JobDraft;

use crate::mv::pg_bin;
use crate::rig::Rig;
use crate::support::{MAYA, TOM, send};

const FILES: &str = "hns-test-files";
const JUNO_EMAIL: &str = "juno.park@client.example";
const JUNO_NAME: &str = "Juno Park";

// ------------------------------------------------------------------ content types

#[tokio::test]
async fn object_content_types_survive_the_move_for_a_single_put_and_a_multipart_object() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    let store = rig.w.t.app.platform.files.store.clone();
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    png.resize(20_000, 7);
    let mut pdf = b"%PDF-1.7\n".to_vec();
    pdf.resize(30_000, 9);
    // Over the single-put limit of the restore (32 MiB): written as a multipart upload.
    let big: Vec<u8> = (0..34 * 1024 * 1024u32)
        .map(|n| (n / 7).to_le_bytes()[0])
        .collect();
    for (key, content_type, bytes) in [
        ("a/picture.png", "image/png", png),
        ("a/report.pdf", "application/pdf", pdf),
        ("a/book.pdf", "application/pdf", big),
    ] {
        store
            .put_object(FILES, key, content_type, bytes)
            .await
            .unwrap();
    }
    // The source keeps the type it was given.
    assert_eq!(
        store
            .head(FILES, "a/picture.png")
            .await
            .unwrap()
            .unwrap()
            .content_type
            .as_deref(),
        Some("image/png")
    );

    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");
    for (key, content_type) in [
        ("a/picture.png", "image/png"),
        ("a/report.pdf", "application/pdf"),
        ("a/book.pdf", "application/pdf"),
    ] {
        let head = rig.dst.store.head(FILES, key).await.unwrap().unwrap();
        assert_eq!(head.content_type.as_deref(), Some(content_type), "{key}");
    }
    let book = rig
        .dst
        .store
        .head(FILES, "a/book.pdf")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(book.size, 34 * 1024 * 1024);
}

// ------------------------------------------------------------------ a moved file, the cleanup

/// A loop through the real route.
async fn draft_loop(rig: &Rig, name: &str, instructions: &str) {
    let maya = rig.maya_again().await;
    let (status, body) = rig
        .call_as(
            &maya,
            "POST",
            "/api/v1/loops",
            Some(json!({"name": name, "definition": {"instructions": instructions}})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// What owns the file of these tests: a task, or a loop on a build without our plugins. A loop
/// takes no files, so nobody may download from it.
async fn file_owner(rig: &Rig) -> (Uuid, String, String) {
    let name = "Plan the move";
    if cfg!(not(feature = "bundled-plugins")) {
        draft_loop(rig, name, "Collect the reports.").await;
        let (id, key): (Uuid, String) =
            sqlx::query_as("SELECT id, 'L-' || number::text FROM loops.loop WHERE name = $1")
                .bind(name)
                .fetch_one(rig.w.t.test.admin())
                .await
                .unwrap();
        return (id, key, format!("loops/loop/{id}/"));
    }
    let maya = rig.maya_again().await;
    let (status, body) = rig
        .call_as(&maya, "POST", "/api/v1/tasks", Some(json!({"title": name})))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (id, key): (Uuid, String) =
        sqlx::query_as("SELECT id, 'T-' || number::text FROM tasks.task WHERE title = $1")
            .bind(name)
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    (id, key, format!("tasks/task/{id}/"))
}

/// A file row, with its bytes in the store; returns the file id and its key.
async fn seed_file(rig: &Rig, bytes: &[u8]) -> (Uuid, String) {
    let (owner, owner_key, prefix) = file_owner(rig).await;
    let file = Uuid::now_v7();
    let key = format!("{prefix}{file}/v1");
    rig.w
        .t
        .app
        .platform
        .files
        .store
        .put_object(FILES, &key, "application/pdf", bytes.to_vec())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, purpose, \
            filename, content_type, size_bytes, status, created_by, created_at, updated_at, ready_at) \
         VALUES ($1, $2, $3, $4, $5, $6, 'attachment', 'report.pdf', 'application/pdf', $7, \
            'ready', $8, now(), now(), now())",
    )
    .bind(file)
    .bind(FILES)
    .bind(&key)
    .bind(owner_key)
    .bind(owner)
    .bind(prefix)
    .bind(i64::try_from(bytes.len()).unwrap())
    .bind(MAYA.as_uuid())
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();
    (file, key)
}

/// Waits until the target's gate is open (its mode watcher saw the commit).
async fn wait_serving(rig: &Rig) {
    let app = rig.dst.wire.0.lock().unwrap().clone();
    for _ in 0..400 {
        let response = send(
            &app,
            axum::http::Request::builder()
                .uri("/auth/options")
                .body(axum::body::Body::empty())
                .unwrap(),
            Some("203.0.113.5"),
        )
        .await;
        if response.status() != StatusCode::SERVICE_UNAVAILABLE {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the target never served");
}

#[tokio::test]
async fn a_moved_file_downloads_on_the_target_and_the_files_cleanup_runs_there() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    let bytes: Vec<u8> = (0..70_000u32).map(|n| (n % 251) as u8).collect();
    let (file, key) = seed_file(&rig, &bytes).await;
    // An abandoned upload's key waits in the cleanup ledger, due long ago.
    let orphan = "orphan/abandoned.bin";
    rig.w
        .t
        .app
        .platform
        .files
        .store
        .put_object(
            FILES,
            orphan,
            "application/octet-stream",
            b"left over".to_vec(),
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO files.cleanup (bucket, key, object_id, multipart_id, not_before, reason) \
         VALUES ($1, $2, NULL, NULL, '2020-01-01T00:00:00Z', 'expired')",
    )
    .bind(FILES)
    .bind(orphan)
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();

    rig.ready().await;
    rig.switch(true).await;
    wait_serving(&rig).await;

    if cfg!(feature = "bundled-plugins") {
        // Download through the files service's route on the target: a redirect to the store with
        // the row's content type.
        let http = rig.dst.wire.0.lock().unwrap().clone();
        let maya = crate::fx::browser(&rig.dst.t, &http, MAYA).await;
        let response = send(
            &http,
            maya.req("GET", &format!("/api/v1/files/{file}/content"), None),
            Some("203.0.113.5"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response.headers()["location"].to_str().unwrap().to_owned();
        assert!(location.contains(&key), "{location}");
        assert!(
            location.contains("response-content-type=application/pdf"),
            "{location}"
        );
    }
    // The bytes the target holds are the file's.
    let held = rig
        .dst
        .store
        .read_range(FILES, &key, 0..u64::MAX)
        .await
        .unwrap();
    assert_eq!(held, bytes, "the moved file's bytes are intact");
    assert!(rig.dst.store.head(FILES, orphan).await.unwrap().is_some());

    // The files cleanup runs on the target: the abandoned key is deleted and its row goes.
    let cx = Ctx::system("relocation.tests", rig.dst.t.clock.clone());
    let jobs = rig.dst.t.app.platform.late_jobs.get().unwrap();
    let mut tx = wrapt_db::Tx::begin(rig.dst.t.test.db(), wrapt_files::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new("files.sweep", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for _ in 0..3 {
        wrapt_testkit::jobs::drain_until_idle(
            &rig.dst.t.app.jobs,
            rig.dst.t.test.db(),
            wrapt_testkit::jobs::DrainOptions::new()
                .with_clock(rig.dst.t.clock.clone())
                .with_guard(Arc::new(rig.dst.t.app.actor_guard())),
        )
        .await
        .unwrap();
        rig.dst
            .t
            .clock
            .advance(jiff::SignedDuration::from_secs(2 * 3600));
    }
    assert!(
        rig.dst.store.head(FILES, orphan).await.unwrap().is_none(),
        "the cleanup deleted the abandoned object on the target"
    );
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM files.cleanup WHERE key = $1")
        .bind(orphan)
        .fetch_one(rig.dst.t.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0);
    // The file itself is untouched by the cleanup.
    assert!(rig.dst.store.head(FILES, &key).await.unwrap().is_some());
}

// ------------------------------------------------------------------ an integration credential

#[tokio::test]
async fn an_integration_credential_is_readable_on_the_target_with_the_imported_key() {
    use base64::Engine as _;
    let Some(bin) = pg_bin() else { return };
    // A master key that is not the development default, only the source has it.
    let master = base64::engine::general_purpose::STANDARD.encode([0x5au8; 32].map(|b| b ^ 0x11));
    let rig = Rig::with(
        &bin,
        &[("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", &master)],
        &[],
    )
    .await;
    let admin = wrapt_testkit::ctx_for(
        Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
        rig.w.t.clock.clone(),
    );
    let secret = "ghp_fictional_runner_secret_0002_klmnopqrst";
    rig.w
        .t
        .app
        .platform
        .runner_secrets()
        .set(&admin, "mac-mini", "repo_token", secret.to_owned().into())
        .await
        .unwrap();
    let system = Ctx::system("relocation.tests", rig.w.t.clock.clone());
    let own = rig
        .w
        .t
        .app
        .platform
        .runner_secrets()
        .open(&system, "mac-mini", "repo_token")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(own.expose(), secret);

    rig.ready().await;
    rig.switch(true).await;

    // Without the imported key the target cannot open it (it has a key of its own)...
    let plain = rig.dst.source.make(false, None).await;
    let system = Ctx::system("relocation.tests", plain.platform.clock.clone());
    let without = plain
        .platform
        .runner_secrets()
        .open(&system, "mac-mini", "repo_token")
        .await;
    assert!(
        !matches!(&without, Ok(Some(v)) if v.expose() == secret),
        "the target's own key does not open the source's secret"
    );
    // ...with the overlay a restart applies it does.
    let overlaid = rig.dst.source.make(true, None).await;
    let system = Ctx::system("relocation.tests", overlaid.platform.clock.clone());
    let opened = overlaid
        .platform
        .runner_secrets()
        .open(&system, "mac-mini", "repo_token")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.expose(), secret);
}

// ------------------------------------------------------------------ erasures

/// Erases an external person through the admin routes and waits for the erasure to complete:
/// the ledger and the sealed replay record are written to the store.
async fn erase_juno(rig: &Rig) -> Uuid {
    let (status, made) = rig
        .post(
            "/api/v1/admin/privacy/requests",
            Some(json!({
                "request_type": "erasure",
                "subject_kind": "external_person",
                "erase_mode": "delete",
                "identifiers": {"emails": [JUNO_EMAIL], "names": [JUNO_NAME]},
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let id: Uuid = made["id"].as_str().unwrap().parse().unwrap();
    let (status, verified) = rig
        .post(&format!("/api/v1/admin/privacy/requests/{id}:verify"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    for _ in 0..12 {
        rig.w.drain().await;
        let status: String = sqlx::query_scalar("SELECT status FROM privacy.request WHERE id = $1")
            .bind(id)
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
        if status == "completed" {
            return id;
        }
        rig.w
            .t
            .clock
            .advance(jiff::SignedDuration::from_secs(86_400));
    }
    panic!("the erasure did not complete");
}

/// What a backup from before the erasure holds: the privacy tables are empty again (the ledger
/// and the replay records outside Postgres still know the erasure), and text naming the person is
/// back.
async fn restore_from_an_earlier_backup(rig: &Rig) {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'privacy' AND table_type = 'BASE TABLE' \
           AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(rig.w.t.test.admin())
    .await
    .unwrap();
    let list = tables
        .iter()
        .map(|t| format!("privacy.\"{t}\""))
        .collect::<Vec<_>>()
        .join(", ");
    sqlx::query(sqlx::AssertSqlSafe(format!("TRUNCATE {list} CASCADE")))
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
    let text = format!("Write to {JUNO_EMAIL}; {JUNO_NAME} is the buyer.");
    draft_loop(rig, "Renewal call", &text).await;
}

async fn names_juno(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM loops.loop_version WHERE instructions LIKE '%' || $1 || '%' \
         OR instructions LIKE '%' || $2 || '%'",
    )
    .bind(JUNO_EMAIL)
    .bind(JUNO_NAME)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_erasure_the_bundle_does_not_show_as_completed_is_re_applied_before_the_target_is_ready()
{
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    erase_juno(&rig).await;
    restore_from_an_earlier_backup(&rig).await;
    assert_eq!(
        names_juno(rig.w.t.test.admin()).await,
        1,
        "the source's data names her"
    );

    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");
    // Before the target was ready its replay erased her from the restored data, and its
    // tombstones are back so that she cannot be ingested again.
    assert_eq!(names_juno(rig.dst.t.test.admin()).await, 0);
    let (applied, tombstones): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM privacy.request WHERE source = 'restore' \
                 AND status = 'completed' AND reapply_of IS NOT NULL), \
                (SELECT count(*) FROM privacy.tombstone)",
    )
    .fetch_one(rig.dst.t.test.admin())
    .await
    .unwrap();
    assert_eq!(applied, 1);
    assert!(tombstones >= 1);
    // The frozen source is exactly as it was: the copy it keeps still names her.
    assert_eq!(names_juno(rig.w.t.test.admin()).await, 1);
    // Another person's text is untouched.
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM loops.loop WHERE name = 'Renewal call'")
            .fetch_one(rig.dst.t.test.admin())
            .await
            .unwrap();
    assert_eq!(kept, 1);
}

#[tokio::test]
async fn an_erasure_left_unfinished_by_file_bytes_is_finished_by_the_restricted_worker_before_ready()
 {
    let Some(bin) = pg_bin() else { return };
    let logs = crate::proof::LogBuffer::install();
    // The target gives the erasures a minute (its manual clock moves on below), and its store
    // loses the answers of deletes until a few seconds into its finish.
    let target_store = Arc::new(wrapt_files::store::memory::MemoryStore::new());
    let dst = crate::mv::Dst::build(
        &bin,
        &[("WRAPT__RELOCATION__FREEZE_TIMEOUT_S", "60")],
        target_store.clone(),
        crate::mv::PFX,
    )
    .await;
    let rig = Rig::over(&bin, &[], dst).await;
    erase_juno(&rig).await;
    restore_from_an_earlier_backup(&rig).await;
    // The backup also holds a file whose owner entity is erased and whose bytes are still in the
    // store: the replay's files task purges it, and its bytes wait in the cleanup ledger for
    // `files.sweep`.
    let (file, key) = seed_file(&rig, b"bytes of an erased owner").await;
    sqlx::query(
        "UPDATE graph.entity SET state = 'erased', title = '' \
         WHERE id = (SELECT owner_id FROM files.object WHERE id = $1)",
    )
    .bind(file)
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();
    // The file is an upload in progress whose presigned URL is valid for another hour on the
    // target's clock: its key can still be written, so the purge tracks it until the URL and the
    // settle delay have passed, and the erasure waits for `files.sweep`.
    sqlx::query("UPDATE files.object SET status = 'pending', ready_at = NULL WHERE id = $1")
        .bind(file)
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO files.upload (object_id, mode, declared_size, declared_content_type, \
            part_size, part_count, expires_at, url_expires_at) \
         VALUES ($1, 'single', 24, 'application/pdf', 24, 1, '2026-10-20T14:00:00Z', \
            '2026-10-20T14:00:00Z')",
    )
    .bind(file)
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();
    // The target's store applies deletes but loses their answers, so the bytes are not confirmed
    // gone: the files task waits (the deadline is in the future), and the restricted worker
    // finishes it once the answers come back. Time passes on the target after that.
    target_store.lose_delete_acks(true);
    let store = target_store.clone();
    let admin = rig.dst.t.test.admin().clone();
    let clock = rig.dst.t.clock.clone();
    let ticker = tokio::spawn(async move {
        // Event driven: once the replay left the files task waiting, the answers come back and
        // time passes beyond the cleanup's deadline, once; the worker finishes the task.
        for _ in 0..4800 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM privacy.request_task \
                 WHERE module = 'files' AND status = 'waiting'",
            )
            .fetch_one(&admin)
            .await
            .unwrap_or(0);
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        store.lose_delete_acks(false);
        loop {
            clock.advance(jiff::SignedDuration::from_secs(3 * 3600));
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    let ready = rig.ready().await;
    ticker.abort();
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");

    let jobs: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT kind, state::text, count(*) FROM jobs.job GROUP BY 1, 2 ORDER BY 1, 2",
    )
    .fetch_all(rig.dst.t.test.admin())
    .await
    .unwrap();
    let _ = jobs;
    // The first round found the erasure unfinished; a later one, after the worker ran, did not.
    let log = String::from_utf8_lossy(&logs.text()).into_owned();
    let rounds: u32 = log
        .lines()
        .filter(|l| l.contains("the erasures are finished"))
        .filter_map(|l| l.split("tombstone_rounds=").nth(1))
        .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .max()
        .expect("the finish step logged its rounds");
    assert!(
        rounds >= 2,
        "the worker had to finish the erasure: {rounds} round(s)"
    );
    // Everything was finished before ready: her text, the file's bytes, the request.
    assert_eq!(names_juno(rig.dst.t.test.admin()).await, 0);
    assert!(
        rig.dst.store.head(FILES, &key).await.unwrap().is_none(),
        "the erased owner's file bytes are gone from the target"
    );
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM privacy.request WHERE source = 'restore' \
         AND status NOT IN ('completed', 'closed', 'rejected')",
    )
    .fetch_one(rig.dst.t.test.admin())
    .await
    .unwrap();
    assert_eq!(open, 0);
    // The source still holds the bytes (the frozen copy is untouched).
    assert!(
        rig.w
            .t
            .app
            .platform
            .files
            .store
            .head(FILES, &key)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn reopen_with_the_target_never_served_replays_an_erasure_the_database_does_not_show() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    erase_juno(&rig).await;
    restore_from_an_earlier_backup(&rig).await;
    rig.ready().await;
    // The commit never reaches the new server, which is then destroyed before it served anyone.
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    rig.switch(true).await;
    rig.faults.down.store(true, Ordering::SeqCst);
    assert_eq!(rig.w.mode().await, "moved");
    assert_eq!(names_juno(rig.w.t.test.admin()).await, 1);

    let lines = run_reopen(&rig.w.t.app, &rig.transports(), true)
        .await
        .unwrap();
    assert!(
        lines.iter().any(|l| l.starts_with("1 erasure(s) replayed")),
        "{lines:?}"
    );
    // She is erased again before the source serves.
    assert_eq!(names_juno(rig.w.t.test.admin()).await, 0);
    assert_eq!(rig.w.mode().await, "normal");
    draft_loop(&rig, "back home", "Say hello.").await;
}

#[tokio::test]
async fn reopen_does_not_return_to_normal_until_an_erasure_left_unfinished_by_file_bytes_is_finished()
 {
    use wrapt_core::time::Clock as _;
    use wrapt_files::ObjectStore as _;
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::with(&bin, &[("WRAPT__RELOCATION__FREEZE_TIMEOUT_S", "20")], &[]).await;
    erase_juno(&rig).await;
    restore_from_an_earlier_backup(&rig).await;
    // The backup also holds a file of an erased owner, an upload whose URL is valid for another
    // hour: its erasure waits for the bytes to be confirmed gone.
    let (file, key) = seed_file(&rig, b"bytes of an erased owner").await;
    sqlx::query(
        "UPDATE graph.entity SET state = 'erased', title = '' \
         WHERE id = (SELECT owner_id FROM files.object WHERE id = $1)",
    )
    .bind(file)
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE files.object SET status = 'pending', ready_at = NULL WHERE id = $1")
        .bind(file)
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
    let valid_until = rig
        .w
        .t
        .clock
        .now()
        .as_jiff()
        .checked_add(jiff::SignedDuration::from_secs(3600))
        .unwrap()
        .to_string();
    sqlx::query(
        "INSERT INTO files.upload (object_id, mode, declared_size, declared_content_type, \
            part_size, part_count, expires_at, url_expires_at) \
         VALUES ($1, 'single', 24, 'application/pdf', 24, 1, $2::timestamptz, $2::timestamptz)",
    )
    .bind(file)
    .bind(&valid_until)
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();

    rig.ready().await;
    // The commit never reaches the new server, which is then destroyed before it served anyone.
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    rig.switch(true).await;
    rig.faults.down.store(true, Ordering::SeqCst);

    // The store here loses the answers of deletes: the erasure cannot be finished, so the source
    // stays moved and the command says what is unfinished.
    rig.w.store.lose_delete_acks(true);
    let refused = run_reopen(&rig.w.t.app, &rig.transports(), true)
        .await
        .unwrap_err();
    assert!(refused.contains("unfinished"), "{refused}");
    assert_eq!(rig.w.mode().await, "moved");
    assert_eq!(
        names_juno(rig.w.t.test.admin()).await,
        0,
        "the text is erased already"
    );

    // The answers come back and time passes: the same command finishes and reopens.
    rig.w.store.lose_delete_acks(false);
    rig.w
        .t
        .clock
        .advance(jiff::SignedDuration::from_secs(3 * 3600));
    let lines = run_reopen(&rig.w.t.app, &rig.transports(), true)
        .await
        .unwrap();
    assert!(lines.iter().any(|l| l.contains("erasure(s)")), "{lines:?}");
    assert_eq!(rig.w.mode().await, "normal");
    assert!(
        rig.w.store.head(FILES, &key).await.unwrap().is_none(),
        "the erased owner's bytes are gone before the source serves"
    );
}

// ------------------------------------------------------------------ distinct origins

const NEW_ORIGIN: &str = "https://new.wrapt.example";

async fn passkey_only(rig: &Rig, user: Uuid) {
    sqlx::query("DELETE FROM identity.credential WHERE user_id = $1 AND kind = 'password'")
        .bind(user)
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO identity.passkey (id, user_id, name, credential_id, credential, created_at) \
         VALUES ($1, $2, 'laptop', $3, '{}'::jsonb, now())",
    )
    .bind(Uuid::now_v7())
    .bind(user)
    .bind(Uuid::now_v7().as_bytes().to_vec())
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();
}

fn person<'a>(checks: &'a Value, name: &str) -> &'a Value {
    checks["sign_in"]["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("{name} is not in {checks}"))
}

#[tokio::test]
async fn at_another_origin_a_passkey_only_person_needs_a_one_time_link_at_the_targets_origin() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::with(
        &bin,
        &[],
        &[
            ("WRAPT__IDENTITY__PUBLIC_ORIGIN", NEW_ORIGIN),
            ("WRAPT__HTTP__APP_ORIGIN", NEW_ORIGIN),
        ],
    )
    .await;
    assert_eq!(rig.target_origin(), NEW_ORIGIN);
    assert_ne!(
        rig.w
            .t
            .app
            .platform
            .identity
            .config()
            .public_origin
            .as_str()
            .trim_end_matches('/'),
        NEW_ORIGIN,
        "the two servers are at different origins"
    );
    passkey_only(&rig, TOM.as_uuid()).await;

    rig.connect().await;
    let (status, checks) = rig.get("/api/v1/admin/move/checks").await;
    assert_eq!(status, StatusCode::OK, "{checks}");
    // A passkey is bound to the old host: it does not work at the new address, so Tom needs a
    // one-time link (the target has password sign-in on) and Maya's password keeps working.
    assert_eq!(
        person(&checks, "Tom Becker")["way_in"],
        "one_time_link",
        "{checks}"
    );
    assert_eq!(
        person(&checks, "Maya Lind")["way_in"],
        "keeps_working",
        "{checks}"
    );
    assert_eq!(checks["passes"], true, "{checks}");

    rig.until(&["draft"]).await;
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ready = rig.until(&["ready", "failed"]).await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");
    let (status, links) = rig.get("/api/v1/admin/move/links").await;
    assert_eq!(status, StatusCode::OK, "{links}");
    let links = links["links"].as_array().unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0]["user"]["name"], "Tom Becker");
    let url = links[0]["url"].as_str().unwrap();
    assert!(
        url.starts_with(NEW_ORIGIN),
        "the link carries the target's origin: {url}"
    );
    // The link works at the target: it is for Tom, issued by the target in its own database.
    let issued: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.link WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(rig.dst.t.test.admin())
        .await
        .unwrap();
    assert_eq!(issued, 1);
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["moved_to"], NEW_ORIGIN);
}

#[tokio::test]
async fn at_another_origin_with_password_sign_in_off_a_passkey_only_person_is_blocked_until_deactivated()
 {
    let Some(bin) = pg_bin() else { return };
    // Password sign-in is off at the target: nobody can use a password after the move, and a
    // passkey does not cross origins.
    let rig = Rig::with(
        &bin,
        &[],
        &[
            ("WRAPT__IDENTITY__PUBLIC_ORIGIN", NEW_ORIGIN),
            ("WRAPT__HTTP__APP_ORIGIN", NEW_ORIGIN),
            ("WRAPT__IDENTITY__PASSWORD__ENABLED", "false"),
        ],
    )
    .await;
    passkey_only(&rig, TOM.as_uuid()).await;
    rig.connect().await;
    let (status, checks) = rig.get("/api/v1/admin/move/checks").await;
    assert_eq!(status, StatusCode::OK, "{checks}");
    assert_eq!(
        person(&checks, "Tom Becker")["way_in"],
        "blocked",
        "{checks}"
    );
    assert_eq!(checks["passes"], false, "{checks}");
    // Start is refused until it is resolved.
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    // Deactivating Tom resolves it.
    let tom_id = person(&checks, "Tom Becker")["user_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, done) = rig
        .post(
            &format!("/api/v1/admin/move/people/{tom_id}:deactivate"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let (_, checks) = rig.get("/api/v1/admin/move/checks").await;
    assert!(
        checks["sign_in"]["people"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["name"] != "Tom Becker"),
        "{checks}"
    );
}
