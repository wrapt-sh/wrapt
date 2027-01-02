//! What the adapter of Boards registers in a server that has it compiled in: the module, its graph
//! prefix, settings, events and jobs, and the engine with its socket.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::api_boards::client::Api;

#[tokio::test]
async fn the_module_prefix_gate_events_and_jobs_are_registered() {
    let api = Api::new().await;
    let platform = &api.t.app.platform;
    assert!(platform.settings.registry().get("boards.enabled").is_some());
    assert!(api.t.app.module_ids().contains(&"boards"));
    let catalog = platform.events.catalog();
    let events: Vec<&str> = catalog
        .iter()
        .map(|i| &*i.event_type)
        .filter(|t| t.starts_with("boards."))
        .collect();
    for expected in [
        "boards.board.created",
        "boards.board.renamed",
        "boards.board.shared",
        "boards.board.archived",
        "boards.board.restored",
        "boards.board.deleted",
        "boards.board.moved",
    ] {
        assert!(events.contains(&expected), "{expected} in {events:?}");
    }
    assert!(api.t.app.jobs.kind("boards.housekeeping").is_some());
    assert!(api.t.app.jobs.kind("boards.autoversion").is_some());
    let schedules: Vec<_> = api.t.app.jobs.schedules().iter().map(|s| s.name).collect();
    assert!(schedules.contains(&"boards.housekeeping"));
    assert!(schedules.contains(&"boards.autoversion"));
    // The registry source is the module's: it reads its (empty) board table.
    let source = platform
        .registry_sources
        .iter()
        .find(|s| s.module() == "boards")
        .expect("a boards registry source");
    use futures_util::StreamExt;
    let rows: Vec<_> = source.registry_rows(None).collect().await;
    assert!(rows.is_empty());
}

#[tokio::test]
async fn the_server_elects_a_boards_collaboration_leader_and_mounts_its_socket() {
    use std::time::Duration;

    use crate::support::raw;
    use crate::support::realtime::{app, free_addr, serving};

    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    serving(&t, listen, false, Duration::from_millis(200), |_| async {
        // A standby answers 503; once this process leads the route answers something else (a
        // plain GET without the upgrade headers is refused, not unavailable).
        let mut status = 503;
        for _ in 0..100 {
            status = raw(listen, "GET", "/api/v1/boards/collab", &[], "")
                .await
                .status;
            if status != 503 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_ne!(status, 503, "this process became the leader");
        let epoch: Option<i64> =
            sqlx::query_scalar("SELECT epoch FROM boards.collab_leader WHERE id = 1")
                .fetch_optional(t.test.admin())
                .await
                .unwrap();
        assert_eq!(epoch, Some(1));
    })
    .await;
}
