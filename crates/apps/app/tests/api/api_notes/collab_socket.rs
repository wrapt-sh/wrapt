//! The collaboration socket `GET /api/v1/collab` in the composed server (WK2a E4): real TCP
//! sockets, Rust `yrs` clients speaking the frames of plan D8, the shared authentication
//! lifecycle, rate limits and awareness. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::redundant_closure_for_method_calls,
    clippy::semicolon_if_nothing_returned,
    clippy::unwrap_used,
    clippy::expect_used
)]
use std::time::Duration;

use uuid::Uuid;
use wrapt_notes::collab::SyncOut;
use wrapt_notes::collab::wire::yrs::types::Attrs;
use wrapt_notes::collab::wire::yrs::updates::encoder::Encode;
use wrapt_notes::collab::wire::yrs::{Any, GetString, ReadTxn, Text, Transact};

use crate::api_notes::client::ANN;
use crate::api_notes::collab_kit::{Mode, Peer, Server, Ws, aware, fast};
use crate::support::{APP_ORIGIN, MAYA, TOM};

/// Pumps every peer until a whole round brings nothing.
async fn settle(peers: &mut [&mut Peer]) {
    loop {
        let mut any = false;
        for peer in peers.iter_mut() {
            while peer.step(Duration::from_millis(300)).await {
                any = true;
            }
        }
        if !any {
            return;
        }
    }
}

fn bold() -> Attrs {
    [("bold".into(), Any::Bool(true))].into_iter().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_clients_converge_through_the_leader_and_equal_the_stored_state() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut a = s.peer(&s.api.maya, MAYA, note).await;
    let mut b = s.peer(&s.api.tom, TOM, note).await;
    a.join().await;
    b.join().await;
    assert_eq!(a.joined.as_ref().unwrap()["role"], "admin");
    assert_eq!(b.joined.as_ref().unwrap()["role"], "editor");
    assert_eq!(b.joined.as_ref().unwrap()["read_only"], false);

    a.insert(0, "Hello world").await;
    settle(&mut [&mut a, &mut b]).await;
    assert_eq!(b.text(), "Hello world");

    // Concurrent inserts at the same and at different places.
    a.insert(5, ", brave").await;
    b.insert(0, ">> ").await;
    b.insert(14, "!").await;
    settle(&mut [&mut a, &mut b]).await;
    assert_eq!(a.text(), b.text());

    // B deletes text A wrote; A marks a range meanwhile.
    let len = a.text().len() as u32;
    a.edit(move |txn, t| t.format(txn, 0, 3, bold())).await;
    b.delete(3, 6).await;
    settle(&mut [&mut a, &mut b]).await;
    assert_eq!(a.text(), b.text());
    assert_eq!(a.delta(), b.delta());
    assert!(a.text().len() < len as usize);

    a.await_saved().await;
    b.await_saved().await;
    settle(&mut [&mut a, &mut b]).await;
    assert_eq!(s.stored(note).await, a.text());
    assert_eq!(s.stored(note).await, b.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewers_updates_are_dropped_while_it_still_receives_updates() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[(ANN, "viewer")]).await;
    let mut maya = s.peer(&s.api.maya, MAYA, note).await;
    let mut ann = s.peer(&s.api.ann, ANN, note).await;
    maya.join().await;
    ann.join().await;
    assert_eq!(ann.joined.as_ref().unwrap()["role"], "viewer");
    assert!(ann.is_read_only());
    assert_eq!(ann.read_only_reasons, ["role"]);

    maya.insert(0, "from maya").await;
    ann.until(Duration::from_secs(5), |p| p.text() == "from maya")
        .await;
    // Ann's edit never reaches the document, the other editor or the database ...
    ann.insert(0, "SNEAK ").await;
    ann.await_saved().await;
    settle(&mut [&mut maya, &mut ann]).await;
    maya.await_saved().await;
    assert_eq!(maya.text(), "from maya");
    assert_eq!(s.stored(note).await, "from maya");
    // ... while updates keep arriving.
    maya.insert(9, "!").await;
    ann.until(Duration::from_secs(5), |p| p.text().ends_with("from maya!"))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_editor_with_a_read_token_cannot_write_and_with_a_write_token_can() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let maya = s.fresh_browser(MAYA).await;
    let (_, read_only) = s.pat(&maya, &["notes:read"]).await;
    let (_, read_write) = s.pat(&maya, &["notes:read", "notes:write"]).await;

    let ws = Ws::connect(s.addr, None, None, Some(&read_only))
        .await
        .unwrap();
    let mut reader = Peer::new(ws, MAYA, note);
    reader.join().await;
    assert_eq!(reader.joined.as_ref().unwrap()["read_only"], true);
    reader.insert(0, "no way").await;
    reader.await_saved().await;
    assert_eq!(s.stored(note).await, "");

    let ws = Ws::connect(s.addr, None, None, Some(&read_write))
        .await
        .unwrap();
    let mut writer = Peer::new(ws, MAYA, note);
    writer.join().await;
    assert_eq!(writer.joined.as_ref().unwrap()["read_only"], false);
    writer.insert(0, "allowed").await;
    writer.await_saved().await;
    assert_eq!(s.stored(note).await, "allowed");
    // The read-only token still receives.
    reader
        .until(Duration::from_secs(5), |p| p.text().contains("allowed"))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn joining_an_unreadable_or_trashed_note_is_closed_not_found() {
    let s = Server::new().await;
    // Tom is not a member of Maya's restricted space.
    let (_, hidden) = s.page("restricted", &[]).await;
    let mut tom = s.peer(&s.api.tom, TOM, hidden).await;
    tom.join().await;
    assert_eq!(tom.closed.as_deref(), Some("not_found"));
    assert!(tom.joined.is_none());
    // The same connection can still join what it may read.
    let (_, open) = s.page("workspace", &[]).await;
    tom.note = open;
    tom.join().await;
    assert!(tom.joined.is_some());

    // A trashed page is as good as missing.
    let (_, trashed) = s.page("workspace", &[]).await;
    sqlx::query(
        "UPDATE notes.note SET deleted_at = now(), trash_batch = gen_random_uuid() WHERE id = $1",
    )
    .bind(trashed)
    .execute(s.api.t.test.admin())
    .await
    .unwrap();
    let mut maya = s.peer(&s.api.maya, MAYA, trashed).await;
    maya.join().await;
    assert_eq!(maya.closed.as_deref(), Some("not_found"));
    // And so is a note that does not exist.
    maya.note = Uuid::now_v7();
    maya.join().await;
    assert_eq!(maya.closed.as_deref(), Some("not_found"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn origin_and_credentials_are_checked_like_the_realtime_socket() {
    let s = Server::new().await;
    let cookie = s.api.maya.cookie.clone();
    for origin in [Some("https://evil.example"), None] {
        let error = Ws::connect(s.addr, origin, Some(&cookie), None)
            .await
            .err()
            .expect("refused before the upgrade");
        match error {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                assert_eq!(response.status().as_u16(), 403);
            }
            other => panic!("expected an HTTP refusal, got {other:?}"),
        }
    }
    // No credentials: the socket upgrades and is closed with 4401.
    let mut ws = Ws::connect(s.addr, Some(APP_ORIGIN), None, None)
        .await
        .unwrap();
    assert_eq!(ws.closed(Duration::from_secs(10)).await, Some(4401));
    // A credential that is not valid: 4401 too.
    let mut ws = Ws::connect(s.addr, Some(APP_ORIGIN), Some("wrapt_session=nope"), None)
        .await
        .unwrap();
    assert_eq!(ws.closed(Duration::from_secs(10)).await, Some(4401));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_token_closes_the_socket_within_the_authentication_bound() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let maya = s.fresh_browser(MAYA).await;
    let (id, secret) = s.pat(&maya, &["notes:read", "notes:write"]).await;
    let ws = Ws::connect(s.addr, None, None, Some(&secret))
        .await
        .unwrap();
    let mut peer = Peer::new(ws, MAYA, note);
    peer.join().await;
    s.revoke_pat(&maya, &id).await;
    // Re-checks run every 300 ms here; the bound is 1.5 s plus the credential cache.
    assert_eq!(peer.ws.closed(Duration::from_secs(5)).await, Some(4401));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unavailable_authenticator_closes_with_1013_after_the_maximum_age() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut peer = s.peer(&s.api.maya, MAYA, note).await;
    peer.join().await;
    *s.switch.mode.lock().unwrap() = Mode::Unavailable;
    let started = tokio::time::Instant::now();
    assert_eq!(peer.ws.closed(Duration::from_secs(10)).await, Some(1013));
    // Not before the maximum age (1.5 s here) since the last success.
    assert!(started.elapsed() >= Duration::from_millis(900));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_burst_of_updates_is_throttled_not_dropped_and_every_frame_is_acknowledged() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut a = s.peer(&s.api.maya, MAYA, note).await;
    let mut b = s.peer(&s.api.tom, TOM, note).await;
    a.join().await;
    b.join().await;
    // An insertion, then edits that depend on it, then a deletion: 200 frames at once.
    let base = a.sent;
    a.insert(0, "abc").await;
    for i in 0..197_u32 {
        a.insert(3 + i, "x").await;
    }
    a.delete(10, 50).await;
    assert_eq!(a.sent - base, 199);
    a.insert(0, "#").await;
    assert_eq!(a.sent - base, 200);
    let sent = a.sent;
    a.until(Duration::from_secs(30), |p| p.persisted >= sent)
        .await;
    b.until(Duration::from_secs(30), |p| p.text() == a.text())
        .await;
    assert_eq!(b.text().len(), 1 + 3 + 197 - 50);
    assert_eq!(s.stored(note).await, a.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undecodable_frame_ends_the_session_and_a_rejoin_recovers_a_dependent_edit() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut a = s.peer(&s.api.maya, MAYA, note).await;
    let mut b = s.peer(&s.api.tom, TOM, note).await;
    a.join().await;
    b.join().await;
    a.insert(0, "hello").await;
    a.await_saved().await;
    b.until(Duration::from_secs(5), |p| p.text() == "hello")
        .await;

    // The frame that carries " world" is garbage; the edit that depends on it is a deletion.
    a.edit_sending(|txn, t| t.insert(txn, 5, " world"), vec![0xff, 0xff, 0xff])
        .await;
    a.until(Duration::from_secs(5), |p| p.closed.is_some())
        .await;
    assert_eq!(a.closed.as_deref(), Some("resync"));
    a.delete(1, 4).await;
    a.pump(Duration::from_millis(200)).await;
    assert!(a.controls.iter().any(|c| c["code"] == "not_joined"));
    assert_eq!(b.text(), "hello", "nothing of the broken session reached B");

    // The client rejoins: the exchange resends everything, the deletion included.
    a.join().await;
    assert_eq!(a.text(), "h world");
    a.await_saved().await;
    b.until(Duration::from_secs(5), |p| p.text() == "h world")
        .await;
    assert_eq!(s.stored(note).await, "h world");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oversized_update_ends_the_session_with_resync() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut a = s.peer(&s.api.maya, MAYA, note).await;
    a.join().await;
    a.ws.sync(note, &SyncOut::Update(vec![0_u8; 3 * 1024 * 1024]))
        .await;
    a.until(Duration::from_secs(10), |p| p.closed.is_some())
        .await;
    assert_eq!(a.closed.as_deref(), Some("resync"));
    // The socket is still open and the note can be joined again.
    a.join().await;
    assert!(a.joined.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn awareness_is_relayed_for_the_sessions_own_user_only_and_removed_on_leave() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut a = s.peer(&s.api.maya, MAYA, note).await;
    let mut b = s.peer(&s.api.tom, TOM, note).await;
    a.join().await;
    a.ws.awareness(note, &[aware(11, 1, MAYA.as_uuid())]).await;
    // B joins later and receives the state with its join.
    b.join().await;
    b.until(Duration::from_secs(5), |p| {
        p.awareness.iter().any(|e| e.client == 11)
    })
    .await;
    // Live relay, and a spoofed user id is dropped (A claims to be Tom).
    a.ws.awareness(note, &[aware(12, 1, TOM.as_uuid())]).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    a.ws.awareness(note, &[aware(11, 2, MAYA.as_uuid())]).await;
    b.until(Duration::from_secs(5), |p| {
        p.awareness.iter().any(|e| e.client == 11 && e.clock == 2)
    })
    .await;
    assert!(!b.awareness.iter().any(|e| e.client == 12));
    // Leaving removes A's states for everyone.
    a.leave().await;
    b.until(Duration::from_secs(5), |p| {
        p.awareness
            .iter()
            .any(|e| e.client == 11 && e.json == "null")
    })
    .await;
    // Nothing was written to the document or the database.
    assert_eq!(s.stored(note).await, "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_frame_closes_with_1003() {
    let s = Server::new().await;
    let mut ws = s.connect(&s.api.maya).await;
    ws.send_text("not allowed").await;
    assert_eq!(ws.closed(Duration::from_secs(5)).await, Some(1003));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_socket_that_stays_silent_is_closed_with_1001() {
    let (mut config, timings) = fast();
    config.idle_timeout = Duration::from_millis(500);
    config.ping_interval = Duration::from_secs(60);
    let s = Server::with(config, timings).await;
    let mut ws = s.connect(&s.api.maya).await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(ws.closed(Duration::from_secs(5)).await, Some(1001));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn throttling_that_never_lets_up_closes_with_1008() {
    let (mut config, timings) = fast();
    config.sync_per_second = 10;
    config.throttle_close_after = Duration::from_millis(500);
    let s = Server::with(config, timings).await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut a = s.peer(&s.api.maya, MAYA, note).await;
    a.join().await;
    let sv = a.doc.transact().state_vector().encode_v1();
    for _ in 0..200 {
        a.ws.sync(note, &SyncOut::Step1(sv.clone())).await;
    }
    assert_eq!(a.ws.closed(Duration::from_secs(10)).await, Some(1008));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_standby_state_and_a_stopped_leader_close_open_sockets_with_1012() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut joined = s.peer(&s.api.maya, MAYA, note).await;
    joined.join().await;
    let mut idle = s.connect(&s.api.tom).await;
    // The leader's connection to the lock dies: the process steps down.
    let pid: Option<i32> = sqlx::query_scalar(
        "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
         LIMIT 1",
    )
    .fetch_optional(s.api.t.test.admin())
    .await
    .unwrap();
    let pid = pid.expect("the leader holds the lock");
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .execute(s.api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(joined.ws.closed(Duration::from_secs(10)).await, Some(1012));
    assert_eq!(idle.closed(Duration::from_secs(10)).await, Some(1012));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_adapters_extension_serves_the_socket_with_the_production_wiring() {
    // No test configuration: the runtime the adapter builds, its election and its default timings.
    let api = crate::api_notes::client::Api::new().await;
    let (http, tasks) = crate::support::http_app_with_extensions(&api.t);
    let (addr, token, _server) = crate::support::serve_tcp(http).await;
    let stop = tokio_util::sync::CancellationToken::new();
    tokio::spawn(wrapt_app::supervise::supervise(
        stop.clone(),
        Duration::from_secs(5),
        tasks,
    ));
    // Writable page row in a workspace space (Group D's service will create it).
    let space = api
        .create(&api.maya, "Adapter space", "workspace")
        .await
        .body;
    let space = Uuid::parse_str(space["id"].as_str().unwrap()).unwrap();
    let note = Uuid::now_v7();
    let maya = MAYA.as_uuid();
    sqlx::query(
        "INSERT INTO notes.note (id, number, space_id, rank, title, owner_id, created_at,
            created_by, created_via, updated_at, updated_by, updated_via)
         VALUES ($1, 9001, $2, 'a0', 'Fictional page', $3, now(), $3, '{\"type\":\"user\"}',
            now(), $3, '{\"type\":\"user\"}')",
    )
    .bind(note)
    .bind(space)
    .bind(maya)
    .execute(api.t.test.admin())
    .await
    .unwrap();

    // The standby answers 503 until the election (every 2 s) is won.
    let mut ws = None;
    for _ in 0..100 {
        if let Ok(connected) =
            Ws::connect(addr, Some(APP_ORIGIN), Some(&api.maya.cookie), None).await
        {
            ws = Some(connected);
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let mut peer = Peer::new(ws.expect("the leader accepts the upgrade"), MAYA, note);
    peer.join().await;
    assert_eq!(peer.joined.as_ref().unwrap()["role"], "admin");
    peer.insert(0, "through the adapter").await;
    peer.await_saved().await;
    let loaded = wrapt_notes::collab::load_document(
        &api.t.app.platform.db,
        note,
        &wrapt_notes::collab::LoadOptions::default(),
    )
    .await
    .unwrap();
    let t = loaded.doc.get_or_insert_text("t");
    assert_eq!(t.get_string(&loaded.doc.transact()), "through the adapter");
    stop.cancel();
    token.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn awareness_over_the_rate_is_dropped() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut a = s.peer(&s.api.maya, MAYA, note).await;
    let mut b = s.peer(&s.api.tom, TOM, note).await;
    a.join().await;
    b.join().await;
    for clock in 1..=40 {
        a.ws.awareness(note, &[aware(5, clock, MAYA.as_uuid())])
            .await;
    }
    b.pump(Duration::from_millis(400)).await;
    let relayed = b.awareness.len();
    assert!(relayed >= 1, "some are relayed");
    assert!(relayed < 40, "the rest are dropped, not queued ({relayed})");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_stops_reading_is_closed_with_4008_and_converges_after_reconnecting() {
    let (mut config, timings) = fast();
    config.out_queue_bytes = 256 * 1024;
    let s = Server::with(config, timings).await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut writer = s.peer(&s.api.maya, MAYA, note).await;
    let mut slow = s.peer(&s.api.tom, TOM, note).await;
    writer.join().await;
    slow.join().await;

    // The slow client never reads again while the writer sends about 14 MB.
    let chunk = "x".repeat(1024 * 1024);
    for i in 0..14_u32 {
        writer.insert(i * 1024 * 1024, &chunk).await;
    }
    writer.await_saved().await;
    // When it reads again, everything the kernel buffered arrives, then the close frame.
    assert_eq!(slow.ws.closed(Duration::from_secs(60)).await, Some(4008));

    // It reconnects and resyncs: nothing was lost.
    let mut again = s.peer(&s.api.tom, TOM, note).await;
    again.join().await;
    assert_eq!(
        again.text().len(),
        14 * 1024 * 1024,
        "controls {:?} end {:?}",
        again.controls,
        again.end
    );
    assert_eq!(again.text(), writer.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejoined_note_reports_the_current_document_version() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut a = s.peer(&s.api.maya, MAYA, note).await;
    a.join().await;
    let first = a.joined.as_ref().unwrap()["doc_version"].as_i64().unwrap();
    a.insert(0, "one").await;
    a.await_saved().await;
    a.leave().await;
    a.join().await;
    let second = a.joined.as_ref().unwrap()["doc_version"].as_i64().unwrap();
    assert!(second > first, "{second} > {first}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_socket_is_closed_with_4404_when_the_notes_plugin_stops_being_enabled() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut peer = s.peer(&s.api.maya, MAYA, note).await;
    peer.join().await;
    s.probe.set(false);
    // The re-check runs every 300 ms here.
    assert_eq!(peer.ws.closed(Duration::from_secs(5)).await, Some(4404));
}

/// The move's freeze (OV4f, plan D2 step 1 and 5), for Notes' own runtime: `close_for_move`
/// flushes and closes every open socket with 1013, and a client update after the freeze is refused
/// (the socket closes with 1013 and nothing reaches the store).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_moves_freeze_closes_open_sockets_and_refuses_later_updates() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct Held(Arc<AtomicUsize>);
    impl Drop for Held {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    let s = Server::new().await;
    let moving = Arc::new(AtomicBool::new(false));
    let held = Arc::new(AtomicUsize::new(0));
    s.runtime.set_update_gate({
        let (moving, held) = (Arc::clone(&moving), Arc::clone(&held));
        Arc::new(move || {
            if moving.load(Ordering::SeqCst) {
                return None;
            }
            held.fetch_add(1, Ordering::SeqCst);
            Some(Box::new(Held(Arc::clone(&held))) as wrapt_notes::UpdateHold)
        })
    });
    let (_, note) = s.page("workspace", &[]).await;
    let mut a = s.peer(&s.api.maya, MAYA, note).await;
    let mut b = s.peer(&s.api.tom, TOM, note).await;
    a.join().await;
    a.insert(0, "kept").await;
    a.await_saved().await;
    assert_eq!(
        held.load(Ordering::SeqCst),
        0,
        "an admitted update is released"
    );

    moving.store(true, Ordering::SeqCst);
    s.runtime.registry().close_for_move().await;
    assert_eq!(a.ws.closed(Duration::from_secs(5)).await, Some(1013));
    assert_eq!(s.stored(note).await, "kept");

    // A socket open before the freeze that had joined nothing is not closed by it; the first
    // sync message it sends is refused and the socket closes with 1013.
    b.join().await;
    assert_eq!(b.end, Some(Some(1013)), "controls {:?}", b.controls);
    assert_eq!(s.stored(note).await, "kept");
    assert_eq!(held.load(Ordering::SeqCst), 0);
}
