//! What the adapter registers: the module, its graph prefix, settings, events, jobs and routes.

use crate::api_boards::client::Api;

#[tokio::test]
async fn the_adapter_mounts_the_operations_in_the_servers_document() {
    let api = Api::new().await;
    let doc = api.spec.document();
    for (path, method, id) in [
        ("/api/v1/boards", "get", "boards_list"),
        ("/api/v1/boards", "post", "boards_create"),
        ("/api/v1/boards/{key}", "get", "boards_get"),
        ("/api/v1/boards/{key}", "patch", "boards_update"),
        ("/api/v1/boards/{key}", "delete", "boards_delete"),
        ("/api/v1/boards/{key}:archive", "post", "boards_archive"),
        ("/api/v1/boards/{key}:unarchive", "post", "boards_unarchive"),
        ("/api/v1/boards/{key}:restore", "post", "boards_restore"),
        ("/api/v1/boards/{key}:duplicate", "post", "boards_duplicate"),
        ("/api/v1/boards/{key}:opened", "post", "boards_opened"),
        ("/api/v1/boards/{key}:star", "post", "boards_star"),
        ("/api/v1/boards/{key}:unstar", "post", "boards_unstar"),
        ("/api/v1/boards/{key}/members", "get", "boards_members_list"),
        ("/api/v1/boards/{key}/members", "post", "boards_members_add"),
        (
            "/api/v1/boards/{key}/members/{principal}",
            "patch",
            "boards_members_update",
        ),
        (
            "/api/v1/boards/{key}/members/{principal}",
            "delete",
            "boards_members_remove",
        ),
        ("/api/v1/boards/shortcuts", "get", "boards_shortcuts_get"),
        (
            "/api/v1/boards/shortcuts",
            "patch",
            "boards_shortcuts_replace",
        ),
        (
            "/api/v1/boards/{key}/viewers/history",
            "get",
            "boards_viewers_history",
        ),
        ("/api/v1/board-folders", "get", "boards_folders_list"),
        ("/api/v1/board-folders", "post", "boards_folders_create"),
        (
            "/api/v1/board-folders/{id}",
            "patch",
            "boards_folders_rename",
        ),
        (
            "/api/v1/board-folders/{id}",
            "delete",
            "boards_folders_delete",
        ),
        (
            "/api/v1/boards/{key}/versions",
            "get",
            "boards_versions_list",
        ),
        (
            "/api/v1/boards/{key}/versions",
            "post",
            "boards_versions_create",
        ),
        (
            "/api/v1/boards/{key}/versions/{id}",
            "get",
            "boards_versions_get",
        ),
        (
            "/api/v1/boards/{key}/versions/{id}",
            "delete",
            "boards_versions_delete",
        ),
        (
            "/api/v1/boards/{key}:setThumbnail",
            "post",
            "boards_thumbnail_set",
        ),
        (
            "/api/v1/boards/{key}/versions/{id}:restore",
            "post",
            "boards_versions_restore",
        ),
    ] {
        assert_eq!(
            doc["paths"][path][method]["operationId"], id,
            "{method} {path}"
        );
    }
}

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
