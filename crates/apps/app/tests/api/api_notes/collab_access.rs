//! Re-evaluation of open collaboration sessions (WK2a E5): access changes close or downgrade
//! sessions at once through `notes_access` and the identity nudge, and within one check when the
//! notifications are missed. Needs `WRAPT_TEST_DATABASE_URL`.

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

use wrapt_core::principal::{Scope, ScopeSet};

use crate::api_notes::client::ANN;
use crate::api_notes::collab_kit::{Mode, Server, fast};
use crate::support::{MAYA, TOM};

const WAIT: Duration = Duration::from_secs(8);

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

/// Ends the `LISTEN` connections of the collaboration runtime in the test database.
async fn kill_listeners(s: &Server) {
    let pids: Vec<i32> = sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity
         WHERE datname = current_database() AND pid <> pg_backend_pid()
           AND query ILIKE 'LISTEN%'",
    )
    .fetch_all(s.api.t.test.admin())
    .await
    .unwrap();
    assert!(!pids.is_empty(), "the runtime listens");
    for pid in pids {
        sqlx::query("SELECT pg_terminate_backend($1)")
            .bind(pid)
            .execute(s.api.t.test.admin())
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_member_closes_the_session_and_queued_updates_are_never_delivered() {
    let s = Server::new().await;
    let (space, note) = s
        .page("restricted", &[(TOM, "editor"), (ANN, "editor")])
        .await;
    let mut tom = s.peer(&s.api.tom, TOM, note).await;
    let mut ann = s.peer(&s.api.ann, ANN, note).await;
    tom.join().await;
    ann.join().await;
    // Ann's socket stops writing queued messages, so Tom's update waits in her queue.
    s.hooks.held.lock().unwrap().insert(ANN.as_uuid());
    // The socket looks at the flag every few milliseconds.
    tokio::time::sleep(Duration::from_millis(100)).await;
    tom.insert(0, "restricted words").await;
    tom.await_saved().await;

    s.remove_member(space, ANN).await;
    ann.until(WAIT, |p| p.closed.is_some()).await;
    assert_eq!(ann.closed.as_deref(), Some("removed"));

    s.hooks.held.lock().unwrap().clear();
    ann.pump(Duration::from_millis(400)).await;
    assert_eq!(ann.updates_received, 0, "the queued update was discarded");
    assert_eq!(ann.text(), "");
    assert_eq!(s.stored(note).await, "restricted words");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downgrading_to_viewer_makes_the_session_read_only_before_the_next_update() {
    let s = Server::new().await;
    let (space, note) = s.page("workspace", &[(TOM, "editor")]).await;
    let mut maya = s.peer(&s.api.maya, MAYA, note).await;
    let mut tom = s.peer(&s.api.tom, TOM, note).await;
    maya.join().await;
    tom.join().await;
    assert!(!tom.is_read_only());
    tom.insert(0, "editor words").await;
    tom.await_saved().await;

    s.set_role(space, TOM, "viewer").await;
    tom.until(WAIT, |p| p.is_read_only()).await;
    assert_eq!(tom.joined.as_ref().unwrap()["role"], "viewer");
    tom.until(WAIT, |p| !p.read_only_reasons.is_empty()).await;
    assert_eq!(tom.read_only_reasons.last().unwrap(), "role");

    tom.insert(12, " and more").await;
    tom.await_saved().await;
    maya.pump(Duration::from_millis(300)).await;
    assert_eq!(maya.text(), "editor words");
    assert_eq!(s.stored(note).await, "editor words");

    // Back to editor: writable again.
    s.set_role(space, TOM, "editor").await;
    tom.until(WAIT, |p| !p.is_read_only()).await;
    assert_eq!(tom.joined.as_ref().unwrap()["role"], "editor");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trashing_a_page_closes_its_sessions() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut maya = s.peer(&s.api.maya, MAYA, note).await;
    maya.join().await;
    sqlx::query(
        "UPDATE notes.note SET deleted_at = now(), trash_batch = gen_random_uuid() WHERE id = $1",
    )
    .bind(note)
    .execute(s.api.t.test.admin())
    .await
    .unwrap();
    sqlx::query("SELECT pg_notify('notes_access', $1)")
        .bind(format!("note:{note}"))
        .execute(s.api.t.test.admin())
        .await
        .unwrap();
    maya.until(WAIT, |p| p.closed.is_some()).await;
    assert_eq!(maya.closed.as_deref(), Some("trashed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn narrowed_token_scopes_make_the_session_read_only_at_the_next_reauthentication() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut maya = s.peer(&s.api.maya, MAYA, note).await;
    maya.join().await;
    assert!(!maya.is_read_only());
    *s.switch.mode.lock().unwrap() = Mode::Scopes(scopes(&["notes:read"]));
    maya.until(WAIT, |p| p.is_read_only()).await;
    maya.insert(0, "dropped").await;
    maya.await_saved().await;
    assert_eq!(s.stored(note).await, "");
    // Widened again: writable.
    *s.switch.mode.lock().unwrap() = Mode::Scopes(scopes(&["notes:read", "notes:write"]));
    maya.until(WAIT, |p| !p.is_read_only()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_identity_nudge_rechecks_at_once() {
    let (config, mut timings) = fast();
    // The tick is far away: only the nudge can explain a quick change.
    timings.reauth_interval = Duration::from_secs(30);
    timings.max_auth_age = Duration::from_secs(100);
    let s = Server::with(config, timings).await;
    let (_, note) = s.page("workspace", &[]).await;
    let mut maya = s.peer(&s.api.maya, MAYA, note).await;
    maya.join().await;
    *s.switch.mode.lock().unwrap() = Mode::Scopes(scopes(&["notes:read"]));
    tokio::time::sleep(Duration::from_millis(500)).await;
    maya.pump(Duration::from_millis(100)).await;
    assert!(!maya.is_read_only(), "nothing has asked for a re-check yet");
    s.nudge(MAYA);
    maya.until(Duration::from_secs(3), |p| p.is_read_only())
        .await;
    // Another user's nudge does nothing.
    *s.switch.mode.lock().unwrap() = Mode::Normal;
    s.nudge(TOM);
    maya.pump(Duration::from_millis(500)).await;
    assert!(maya.is_read_only());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missed_notifications_are_repaired_within_one_check() {
    let s = Server::new().await;
    s.hooks
        .suppress
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (space, note) = s.page("workspace", &[(TOM, "editor")]).await;
    let mut tom = s.peer(&s.api.tom, TOM, note).await;
    tom.join().await;
    assert!(!tom.is_read_only());

    // A role downgrade keeps the principal's ids and fingerprint.
    s.set_role(space, TOM, "viewer").await;
    tom.until(Duration::from_secs(3), |p| p.is_read_only())
        .await;

    // A cross-space move changes the note, not the principal.
    let (other, _) = s.page("restricted", &[]).await;
    sqlx::query(
        "UPDATE notes.note SET space_id = $2, rank = 'a9', visibility = 'restricted', acl_principals = ARRAY[$2::uuid]
         WHERE id = $1",
    )
    .bind(note)
    .bind(other)
    .execute(s.api.t.test.admin())
    .await
    .unwrap();
    tom.until(Duration::from_secs(3), |p| p.closed.is_some())
        .await;
    assert_eq!(tom.closed.as_deref(), Some("removed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_listener_connection_reauthorizes_every_session_on_reconnect() {
    let (config, mut timings) = fast();
    timings.reauth_interval = Duration::from_secs(30);
    timings.max_auth_age = Duration::from_secs(100);
    let s = Server::with(config, timings).await;
    let (space, note) = s.page("workspace", &[(TOM, "editor")]).await;
    let mut tom = s.peer(&s.api.tom, TOM, note).await;
    let mut maya = s.peer(&s.api.maya, MAYA, note).await;
    tom.join().await;
    maya.join().await;
    // The change is not announced, and the next tick is 30 s away.
    s.hooks
        .suppress
        .store(true, std::sync::atomic::Ordering::SeqCst);
    s.set_role(space, TOM, "viewer").await;
    tom.pump(Duration::from_millis(600)).await;
    assert!(!tom.is_read_only(), "nothing has told the socket yet");
    s.hooks
        .suppress
        .store(false, std::sync::atomic::Ordering::SeqCst);
    kill_listeners(&s).await;
    tom.until(Duration::from_secs(6), |p| p.is_read_only())
        .await;
    // The other session is re-authorized too and stays as it was.
    maya.pump(Duration::from_millis(300)).await;
    assert!(!maya.is_read_only());
}

/// Waits until `count` joins sit at the join gate.
async fn joins_waiting(s: &Server, count: usize) {
    crate::api_notes::collab_kit::eventually(WAIT, || {
        s.hooks
            .joins_waiting
            .load(std::sync::atomic::Ordering::SeqCst)
            >= count
    })
    .await;
}

/// Reads the raw socket for `wait`; returns what it carried about the notes.
async fn drain(
    ws: &mut crate::api_notes::collab_kit::Ws,
    wait: Duration,
) -> Vec<crate::api_notes::collab_kit::Msg> {
    let mut seen = Vec::new();
    while let Some(msg) = ws.next(wait).await {
        seen.push(msg);
    }
    seen
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_join_pending_while_access_is_revoked_gets_no_content() {
    use crate::api_notes::collab_kit::{Msg, aware};
    let s = Server::new().await;
    let (space, note) = s
        .page("restricted", &[(TOM, "editor"), (ANN, "editor")])
        .await;
    let mut tom = s.peer(&s.api.tom, TOM, note).await;
    tom.join().await;
    tom.insert(0, "restricted words").await;
    tom.await_saved().await;
    tom.ws.awareness(note, &[aware(21, 1, TOM.as_uuid())]).await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    s.hooks.join_gate.send_replace(false);
    let mut ann = s.connect(&s.api.ann).await;
    ann.control(note, serde_json::json!({"t": "join"})).await;
    joins_waiting(&s, 1).await;
    s.remove_member(space, ANN).await;
    // The socket has processed the change while the join waits.
    tokio::time::sleep(Duration::from_millis(500)).await;
    s.hooks.join_gate.send_replace(true);

    let seen = drain(&mut ann, Duration::from_millis(800)).await;
    let closed = seen.iter().any(|m| {
        matches!(m, Msg::Control(n, v) if *n == note && v["t"] == "closed"
            && matches!(v["reason"].as_str(), Some("removed" | "not_found")))
    });
    assert!(closed, "the join ends closed: {seen:?}");
    let content = seen.iter().any(|m| match m {
        Msg::Sync(..) | Msg::Awareness(..) => true,
        Msg::Control(_, v) => v["t"] == "joined",
        Msg::End(_) => false,
    });
    assert!(!content, "no document data, awareness or joined: {seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_joins_pending_while_access_is_revoked_both_get_no_content() {
    use crate::api_notes::collab_kit::Msg;
    let s = Server::new().await;
    let (space, first) = s.page("restricted", &[(ANN, "editor")]).await;
    let second = s.raw_note_ranked(space, "restricted", 9001, "a1").await;

    s.hooks.join_gate.send_replace(false);
    let mut ann = s.connect(&s.api.ann).await;
    ann.control(first, serde_json::json!({"t": "join"})).await;
    ann.control(second, serde_json::json!({"t": "join"})).await;
    joins_waiting(&s, 2).await;
    s.remove_member(space, ANN).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    s.hooks.join_gate.send_replace(true);

    let seen = drain(&mut ann, Duration::from_millis(800)).await;
    for note in [first, second] {
        let closed = seen
            .iter()
            .any(|m| matches!(m, Msg::Control(n, v) if *n == note && v["t"] == "closed"));
        assert!(closed, "the join of {note} ends closed: {seen:?}");
    }
    let content = seen.iter().any(|m| match m {
        Msg::Sync(..) | Msg::Awareness(..) => true,
        Msg::Control(_, v) => v["t"] == "joined",
        Msg::End(_) => false,
    });
    assert!(!content, "no document data or joined: {seen:?}");
}
