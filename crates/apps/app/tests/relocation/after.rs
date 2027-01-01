//! What a restored copy does before it is ready, how a discard empties it, the one-time links and
//! the interrupted step (OV4f Group D2, plan D6 steps 9 and 10, D7, the failure matrix).

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde_json::json;
use uuid::Uuid;
use wrapt_app::relocation::host_cli::run_accept;
use wrapt_core::time::Clock as _;
use wrapt_files::store::memory::MemoryStore;
use wrapt_relocation::client::{Retry, SeqStore as _};
use wrapt_relocation::protocol::{SourceAnswer, SourceProbe};
use wrapt_relocation::target::mark_interrupted;
use wrapt_relocation::wire::receive_path;
use wrapt_relocation_api::protocol::{CommitRequestV1, DiscardRequestV1, DiscardThen};

use crate::freeze::published_loop;
use crate::mv::{Dst, PFX, Upload, pg_bin, row, source, upload};
use crate::support::MAYA;

async fn n(dst: &Dst, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(dst.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_copy_is_cut_off_from_the_old_computer_and_resumes_exactly_what_the_move_paused() {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let dst = Dst::new(&bin, &[]).await;
    // A worktree runner on the old computer, the managed local runner switched on, a loop and a
    // queue an admin paused before the move.
    sqlx::query("INSERT INTO threads.runner_profile (name, kind, enabled) VALUES ('worktree-mac', 'host', true)")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_at) VALUES ('threads.local_runner', $1, 1, now())",
    )
    .bind(json!({
        "enabled": true, "stopping": false, "profile": "managed-local",
        "service_account_id": Uuid::now_v7(), "acknowledged_by": Uuid::now_v7(),
        "acknowledged_at": "2026-12-01T10:00:00Z"
    }))
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let loop_key = published_loop(&w, "Weekly digest").await;
    let cx = crate::mv::cx(&w.t);
    w.t.app
        .jobs
        .pause_queue(w.t.test.db(), &cx, "maintenance")
        .await
        .unwrap();
    let sessions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM identity.session WHERE revoked_at IS NULL")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert!(sessions > 0, "the source has a signed-in browser");
    row(&w, "A task that moves").await;

    w.freeze(attempt).await;
    let bundle = w.t.app.export_move_bundle(attempt).await.unwrap();
    let connected = dst.connect(&w.t.app).await;
    assert!(
        upload(&w.t.app, &dst, &connected, &bundle, Upload::default())
            .await
            .is_ok()
    );
    let (state, reason, detail) = dst.settle().await;
    assert_eq!(state, "ready", "{reason:?} {detail:?}");

    assert_eq!(
        n(
            &dst,
            "SELECT count(*) FROM threads.runner_profile WHERE kind = 'host' AND enabled"
        )
        .await,
        0
    );
    assert_eq!(
        n(&dst, "SELECT count(*) FROM settings.value WHERE key = 'threads.local_runner' AND (value->>'enabled')::boolean").await,
        0
    );
    assert_eq!(
        n(
            &dst,
            "SELECT count(*) FROM identity.session WHERE revoked_at IS NULL"
        )
        .await,
        0
    );
    let paused: Vec<String> =
        sqlx::query_scalar("SELECT name FROM jobs.queue WHERE paused ORDER BY name")
            .fetch_all(dst.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        paused,
        ["maintenance"],
        "only the queue paused before the move stays paused"
    );
    let (status, cause): (String, Option<String>) =
        sqlx::query_as("SELECT status, paused_cause FROM loops.loop WHERE number = $1")
            .bind(loop_key.trim_start_matches("L-").parse::<i64>().unwrap())
            .fetch_one(dst.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        (status.as_str(), cause),
        ("active", None),
        "the loop the move paused is running again"
    );
}

#[tokio::test]
async fn a_restore_that_fails_midway_through_the_plugin_files_leaves_none_behind_after_a_discard() {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let dst = Dst::new(&bin, &[]).await;
    row(&w, "A task that moves").await;
    // Two plugin files on the source, in this order: the first restores, the second cannot.
    let plugins = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(plugins.path().join("by-hash/aa")).unwrap();
    std::fs::create_dir_all(plugins.path().join("by-hash/bb")).unwrap();
    std::fs::write(plugins.path().join("by-hash/aa/one.bin"), b"one").unwrap();
    std::fs::write(plugins.path().join("by-hash/bb/two.bin"), b"two").unwrap();
    let cx = crate::mv::cx(&w.t);
    w.t.app
        .platform
        .settings
        .update(
            &cx,
            "plugins.store_dir",
            wrapt_settings::SettingPatch::Merge(json!(plugins.path().to_str().unwrap())),
            None,
        )
        .await
        .unwrap();
    // The target's own plugin directory holds a directory where the second file must go.
    let own = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(own.path().join("by-hash/bb/two.bin")).unwrap();
    dst.t
        .app
        .platform
        .settings
        .update(
            &crate::mv::cx(&dst.t),
            "plugins.store_dir",
            wrapt_settings::SettingPatch::Merge(json!(own.path().to_str().unwrap())),
            None,
        )
        .await
        .unwrap();

    w.freeze(attempt).await;
    let bundle = w.t.app.export_move_bundle(attempt).await.unwrap();
    let connected = dst.connect(&w.t.app).await;
    assert!(
        upload(&w.t.app, &dst, &connected, &bundle, Upload::default())
            .await
            .is_ok()
    );
    let (state, reason, _) = dst.settle().await;
    assert_eq!(state, "failed", "{reason:?}");
    assert!(
        own.path().join("by-hash/aa/one.bin").exists(),
        "the first plugin file was written before the failure"
    );

    let c = dst.client(&connected);
    let reply = c
        .write(
            "POST",
            &wrapt_relocation::wire::receive_path(&connected.receive_id.to_string(), ":discard"),
            bytes::Bytes::from(
                serde_json::to_vec(&DiscardRequestV1 {
                    then: DiscardThen::Retry,
                })
                .unwrap(),
            ),
            &[],
        )
        .await
        .unwrap();
    assert!(reply.is_ok());
    assert!(
        !own.path().join("by-hash/aa/one.bin").exists(),
        "a discard removes every plugin file the interrupted restore wrote"
    );
}

#[tokio::test]
async fn a_discard_empties_the_database_and_the_stores_a_retry_restores_again_and_release_leaves_a_fresh_instance()
 {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let dst = Dst::new(&bin, &[]).await;
    row(&w, "A task that moves").await;
    let store = w.t.app.platform.files.store.clone();
    store
        .put_object(
            &format!("{PFX}-files"),
            "a/report.txt",
            "text/plain",
            b"numbers".to_vec(),
        )
        .await
        .unwrap();
    let plugins = tempfile::tempdir().unwrap();
    let cx = crate::mv::cx(&w.t);
    std::fs::create_dir_all(plugins.path().join("by-hash")).unwrap();
    std::fs::write(plugins.path().join("by-hash/p.bin"), b"p").unwrap();
    w.t.app
        .platform
        .settings
        .update(
            &cx,
            "plugins.store_dir",
            wrapt_settings::SettingPatch::Merge(json!(plugins.path().to_str().unwrap())),
            None,
        )
        .await
        .unwrap();
    // The target's own plugin directory is another one: the restore keeps it.
    let own = tempfile::tempdir().unwrap();
    let dcx = crate::mv::cx(&dst.t);
    dst.t
        .app
        .platform
        .settings
        .update(
            &dcx,
            "plugins.store_dir",
            wrapt_settings::SettingPatch::Merge(json!(own.path().to_str().unwrap())),
            None,
        )
        .await
        .unwrap();

    w.freeze(attempt).await;
    let bundle = w.t.app.export_move_bundle(attempt).await.unwrap();
    let connected = dst.connect(&w.t.app).await;
    assert!(
        upload(&w.t.app, &dst, &connected, &bundle, Upload::default())
            .await
            .is_ok()
    );
    assert_eq!(dst.settle().await.0, "ready");
    assert_eq!(n(&dst, "SELECT count(*) FROM shell.saved_view").await, 1);
    assert!(
        own.path().join("by-hash/p.bin").exists(),
        "the plugin file went into the target's own directory"
    );
    let kept: String = sqlx::query_scalar(
        "SELECT value #>> '{}' FROM settings.value WHERE key = 'plugins.store_dir'",
    )
    .fetch_one(dst.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        kept,
        own.path().to_str().unwrap(),
        "plugins.store_dir is the target's own"
    );

    // Retry: the target is emptied and goes back to `claimed` in the same session.
    let c = dst.client(&connected);
    let discard = |then| {
        let c = &c;
        let id = connected.receive_id.to_string();
        async move {
            c.write(
                "POST",
                &wrapt_relocation::wire::receive_path(&id, ":discard"),
                bytes::Bytes::from(serde_json::to_vec(&DiscardRequestV1 { then }).unwrap()),
                &[],
            )
            .await
            .unwrap()
        }
    };
    assert!(discard(DiscardThen::Retry).await.is_ok());
    assert_eq!(n(&dst, "SELECT count(*) FROM shell.saved_view").await, 0);
    assert_eq!(n(&dst, "SELECT count(*) FROM relocation.key").await, 0);
    assert!(
        !own.path().join("by-hash/p.bin").exists(),
        "the plugin files the restore wrote are gone"
    );
    assert!(
        dst.store
            .list_keys(&format!("{PFX}-files"), "")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(dst.receive().await.0, "claimed");
    // A new bundle restores into the emptied target.
    let again = w.t.app.export_move_bundle(attempt).await.unwrap();
    assert!(
        upload(&w.t.app, &dst, &connected, &again, Upload::default())
            .await
            .is_ok()
    );
    assert_eq!(dst.settle().await.0, "ready");
    assert_eq!(n(&dst, "SELECT count(*) FROM shell.saved_view").await, 1);

    // Release: a fresh instance again, migrated and empty.
    assert!(discard(DiscardThen::Release).await.is_ok());
    assert_eq!(dst.receive().await.0, "released");
    assert_eq!(dst.mode().await, "normal");
    assert_eq!(n(&dst, "SELECT count(*) FROM shell.saved_view").await, 0);
    assert!(n(&dst, "SELECT count(*) FROM settings._sqlx_migrations").await > 0);
    // And it starts: the move's own schema stays, so its rights on the others are given again.
    let platform = &dst.t.app.platform;
    platform
        .events
        .check_database(&platform.db, &[wrapt_relocation::SCHEMA])
        .await
        .unwrap();
}

/// The old server is gone.
struct Gone;

#[async_trait::async_trait]
impl SourceProbe for Gone {
    async fn probe(&self, _origin: &str) -> SourceAnswer {
        SourceAnswer::Unreachable
    }
}

#[tokio::test]
async fn a_copy_that_lost_a_file_to_an_emptying_is_never_taken_into_use() {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let files = Arc::new(MemoryStore::new());
    let dst = Dst::build(&bin, &[], files.clone(), PFX).await;
    row(&w, "A task that moves").await;
    let bucket = format!("{PFX}-files");
    for name in ["a/report.txt", "b/report.txt"] {
        let store = &w.t.app.platform.files.store;
        store
            .put_object(&bucket, name, "text/plain", b"numbers".to_vec())
            .await
            .unwrap();
    }
    w.freeze(attempt).await;
    let connected = dst.connect(&w.t.app).await;
    let client = dst.client(&connected).with_retry(Retry {
        attempts: 1,
        backoff: Duration::from_millis(1),
    });
    let path = |action| receive_path(&connected.receive_id.to_string(), action);
    let retry = serde_json::to_vec(&DiscardRequestV1 {
        then: DiscardThen::Retry,
    });
    for (action, body, end) in [
        (":discard", Bytes::from(retry.unwrap()), "claimed"),
        (":abort", Bytes::new(), "aborted"),
    ] {
        let bundle = w.t.app.export_move_bundle(attempt).await.unwrap();
        let sent = upload(&w.t.app, &dst, &connected, &bundle, Upload::default()).await;
        assert!(sent.is_ok(), "{:?}", sent.error_code());
        let (state, reason, detail) = dst.settle().await;
        assert_eq!(state, "ready", "{reason:?} {detail:?}");
        let ready: Vec<u8> = sqlx::query_scalar("SELECT ready_mac FROM relocation.receive")
            .fetch_one(dst.t.test.admin())
            .await
            .unwrap();

        // The store gives the first file away and then fails.
        files.fail_delete_once(&bucket, "b/report.txt");
        let cut = client.write("POST", &path(action), body.clone(), &[]).await;
        assert!(cut.is_err(), "{action}: {cut:?}");
        assert_eq!(files.keys(&bucket), ["b/report.txt"]);

        // A start of the server changes nothing, and neither the old server nor the operator gets
        // what is left into use.
        let platform = &dst.t.app.platform;
        let marked = mark_interrupted(&platform.db, &platform.clock).await;
        assert_eq!(marked.unwrap(), None);
        dst.seq.ack(dst.seq.get().acked).await.unwrap();
        let commit = CommitRequestV1 {
            bundle_id: bundle.bundle_id.clone(),
            ready_mac: wrapt_relocation::crypto::hex_encode(&ready),
        };
        let commit = Bytes::from(serde_json::to_vec(&commit).unwrap());
        let late = client.write("POST", &path(":commit"), commit, &[]).await;
        assert_eq!(
            late.unwrap().error_code().as_deref(),
            Some("not_ready"),
            "{action}"
        );
        let services = wrapt_app::relocation::target::services_for(&dst.t.app);
        let accepted = run_accept(&services, &Gone, true).await;
        assert!(accepted.unwrap_err().contains("not ready"), "{action}");
        assert_eq!(dst.mode().await, "receiving");
        assert_eq!(n(&dst, "SELECT count(*) FROM shell.saved_view").await, 1);

        // Asked again it is emptied, and a retry of the move sends everything again.
        let again = client.write("POST", &path(action), body, &[]).await;
        assert!(again.unwrap().is_ok(), "{action}");
        assert_eq!(dst.receive().await.0, end);
        assert!(files.keys(&bucket).is_empty());
        assert_eq!(n(&dst, "SELECT count(*) FROM shell.saved_view").await, 0);
    }
    assert_eq!(dst.mode().await, "normal");
}

#[tokio::test]
async fn one_time_links_are_issued_by_the_target_at_ready_with_its_origin_and_a_refresh_revokes_the_old_ones()
 {
    let Some(bin) = pg_bin() else { return };
    let (w, attempt) = source(&bin, &[]).await;
    let dst = Dst::new(&bin, &[]).await;
    w.freeze(attempt).await;
    let maya = MAYA.as_uuid().to_string();
    let bundle =
        w.t.app
            .export_move_bundle_with(
                attempt,
                &move |request| request.one_time_link_users = vec![maya.clone()],
                &|env| Box::new(env),
            )
            .await
            .unwrap();
    let connected = dst.connect(&w.t.app).await;
    let c = dst.client(&connected);
    // Refused before ready.
    let early = c.issue_links(false).await.unwrap_err();
    assert!(
        matches!(
            &early,
            wrapt_relocation::client::ClientError::Refused { .. }
        ) || early.to_string().contains("not_ready"),
        "{early}"
    );
    assert!(
        upload(&w.t.app, &dst, &connected, &bundle, Upload::default())
            .await
            .is_ok()
    );
    assert_eq!(dst.settle().await.0, "ready");

    let first = c.issue_links(false).await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].user_id, MAYA.as_uuid().to_string());
    let origin = dst
        .t
        .app
        .platform
        .identity
        .config()
        .public_origin
        .as_str()
        .trim_end_matches('/')
        .to_owned();
    assert!(
        first[0]
            .url
            .starts_with(&format!("{origin}/auth/password/reset#token=")),
        "{}",
        first[0].url
    );
    let now = dst.t.clock.now().as_jiff().as_second();
    let expires: jiff::Timestamp = first[0].expires_at.parse().unwrap();
    assert_eq!(expires.as_second() - now, 24 * 3600, "24 hours from ready");
    // The same links again without a refresh.
    assert_eq!(c.issue_links(false).await.unwrap()[0].url, first[0].url);
    // A refresh revokes the old link and issues a new one.
    let second = c.issue_links(true).await.unwrap();
    assert_ne!(second[0].url, first[0].url);
    let live = n(
        &dst,
        "SELECT count(*) FROM identity.password_reset WHERE used_at IS NULL AND kind = 'admin'",
    )
    .await;
    assert_eq!(live, 1, "only the refreshed link works");
    // Sealed at rest: the plaintext link is not in the table.
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT link_sealed FROM relocation.link WHERE revoked_at IS NULL")
            .fetch_one(dst.t.test.admin())
            .await
            .unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("token="));
}

#[tokio::test]
async fn a_restore_cut_short_by_a_restart_becomes_failed_interrupted() {
    let Some(bin) = pg_bin() else { return };
    let (w, _attempt) = source(&bin, &[]).await;
    let dst = Dst::new(&bin, &[]).await;
    let _connected = dst.connect(&w.t.app).await;
    sqlx::query("UPDATE relocation.receive SET state = 'restoring'")
        .execute(dst.t.test.admin())
        .await
        .unwrap();
    let marked = mark_interrupted(&dst.t.app.platform.db, &dst.t.app.platform.clock)
        .await
        .unwrap();
    assert!(marked.is_some());
    let (state, reason, _) = dst.receive().await;
    assert_eq!(
        (state.as_str(), reason.as_deref()),
        ("failed", Some("interrupted"))
    );
    let step: String = sqlx::query_scalar("SELECT failed_step FROM relocation.receive")
        .fetch_one(dst.t.test.admin())
        .await
        .unwrap();
    assert_eq!(step, "restoring");
    // A receive that is not mid-restore is left alone.
    assert!(
        mark_interrupted(&dst.t.app.platform.db, &dst.t.app.platform.clock)
            .await
            .unwrap()
            .is_none()
    );
}
