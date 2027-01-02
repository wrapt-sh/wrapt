//! What Boards registers: its routes.

use crate::api_boards::client::Api;

#[tokio::test]
async fn the_operations_are_in_the_servers_document() {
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
