//! What the adapter registers: the module, its graph prefix, settings, events and routes.

use wrapt_graph::EntityKey;

use crate::api_notes::client::Api;

#[tokio::test]
async fn the_adapter_mounts_the_spaces_operations_in_the_servers_document() {
    let api = Api::new().await;
    let doc = api.spec.document();
    for (path, method, id) in [
        ("/api/v1/notes/spaces", "get", "notes_spaces_list"),
        ("/api/v1/notes/spaces", "post", "notes_spaces_create"),
        ("/api/v1/notes/spaces/{id}", "patch", "notes_spaces_update"),
        (
            "/api/v1/notes/spaces/{id}:archive",
            "post",
            "notes_spaces_archive",
        ),
        (
            "/api/v1/notes/spaces/{id}/members",
            "get",
            "notes_spaces_members_list",
        ),
        (
            "/api/v1/notes/spaces/{id}/members",
            "post",
            "notes_spaces_members_add",
        ),
        (
            "/api/v1/notes/spaces/{id}/members/{user_id}",
            "patch",
            "notes_spaces_members_update",
        ),
        (
            "/api/v1/notes/spaces/{id}/members/{user_id}",
            "delete",
            "notes_spaces_members_remove",
        ),
    ] {
        assert_eq!(
            doc["paths"][path][method]["operationId"], id,
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn the_module_prefix_and_gate_are_registered() {
    let api = Api::new().await;
    let platform = &api.t.app.platform;
    assert!(platform.settings.registry().get("notes.enabled").is_some());
    assert!(api.t.app.module_ids().contains(&"notes"));
    let catalog = platform.events.catalog();
    let events: Vec<&str> = catalog
        .iter()
        .map(|i| &*i.event_type)
        .filter(|t| t.starts_with("notes."))
        .collect();
    for expected in [
        "notes.space.created",
        "notes.space.member_added",
        "notes.note.created",
        "notes.note.edited",
        "notes.edit.reverted",
    ] {
        assert!(events.contains(&expected), "{expected} in {events:?}");
    }
    // The registry source is the module's: it reads its (empty) note table.
    let source = platform
        .registry_sources
        .iter()
        .find(|s| s.module() == "notes")
        .expect("a notes registry source");
    use futures_util::StreamExt;
    let rows: Vec<_> = source.registry_rows(None).collect().await;
    assert!(rows.is_empty());
    let _ = EntityKey::Key;
}

#[tokio::test]
async fn the_bootstrap_lists_the_module_and_its_gate() {
    let api = Api::new().await;
    let reply = api
        .call(
            &api.tom,
            "GET",
            "/api/v1/bootstrap",
            "/api/v1/bootstrap",
            &[],
            None,
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let modules = reply.body["modules"].to_string();
    assert!(modules.contains("notes"), "{modules}");
    assert!(
        reply.body["features"].to_string().contains("notes.enabled"),
        "{}",
        reply.body["features"]
    );
}

#[tokio::test]
async fn the_server_elects_a_collaboration_leader_and_mounts_its_route() {
    use std::time::Duration;

    use crate::support::raw;
    use crate::support::realtime::{app, free_addr, serving};

    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    serving(&t, listen, false, Duration::from_millis(200), |_| async {
        // A standby answers 503; once this process leads the route answers something else.
        let mut status = 503;
        for _ in 0..100 {
            status = raw(listen, "GET", "/api/v1/collab", &[], "").await.status;
            if status != 503 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_ne!(status, 503, "this process became the leader");
        let epoch: Option<i64> =
            sqlx::query_scalar("SELECT epoch FROM notes.collab_leader WHERE id = 1")
                .fetch_optional(t.test.admin())
                .await
                .unwrap();
        assert_eq!(epoch, Some(1));
    })
    .await;
}
