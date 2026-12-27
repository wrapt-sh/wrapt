//! Idempotent replay of space writes (WK2a F0): a space is an external graph entity
//! `notes_space:<id>`, so the replay guard knows the resource a response shows.

use serde_json::json;

use crate::api_notes::client::{ANN, ARCHIVE, Api, MEMBER, MEMBERS, SPACE, SPACES, show};

#[tokio::test]
async fn replaying_a_space_create_returns_the_original_response() {
    let api = Api::new().await;
    let send = || {
        api.call(
            &api.maya,
            "POST",
            SPACES,
            SPACES,
            &[("idempotency-key", "fictional-space-1")],
            Some(json!({"name": "Product", "kind": "workspace"})),
        )
    };
    let first = send().await;
    let second = send().await;
    assert_eq!(first.status, 201, "{}", show(&first));
    assert_eq!(second.status, 201, "{}", show(&second));
    assert_eq!(second.body["id"], first.body["id"]);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.space WHERE name = 'Product'")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
    // The entity exists in the graph under the space's reference, titled by its name.
    let id = first.body["id"].as_str().unwrap();
    let title: String =
        sqlx::query_scalar("SELECT title FROM graph.entity WHERE external_key = $1")
            .bind(format!("notes_space:{id}"))
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(title, "Product");
}

#[tokio::test]
async fn replaying_a_member_add_returns_the_original_response() {
    let api = Api::new().await;
    let team = api.create(&api.tom, "Team", "restricted").await;
    let team_id = team.body["id"].as_str().unwrap().to_owned();
    let uri = format!("/api/v1/notes/spaces/{team_id}/members");
    let send = || {
        api.call(
            &api.tom,
            "POST",
            MEMBERS,
            &uri,
            &[("idempotency-key", "fictional-member-1")],
            Some(json!({"user_id": ANN, "role": "editor"})),
        )
    };
    let first = send().await;
    let second = send().await;
    assert_eq!(first.status, 201, "{}", show(&first));
    assert_eq!(second.status, 201, "{}", show(&second));
    assert_eq!(second.body, first.body);
    // A role change replays too (Idempotency-Key applies to POST and PATCH).
    let member_uri = format!("{uri}/{}", ANN.as_uuid());
    let change = || {
        api.call(
            &api.tom,
            "PATCH",
            MEMBER,
            &member_uri,
            &[("idempotency-key", "fictional-member-2")],
            Some(json!({"role": "viewer"})),
        )
    };
    let (first, second) = (change().await, change().await);
    assert_eq!(first.status, 200, "{}", show(&first));
    assert_eq!(second.status, 200, "{}", show(&second));
    assert_eq!(second.body, first.body);
}

#[tokio::test]
async fn replaying_an_update_and_an_archive_returns_the_original_response() {
    let api = Api::new().await;
    let space = api.create(&api.maya, "Old name", "workspace").await;
    let id = space.body["id"].as_str().unwrap().to_owned();
    let uri = format!("/api/v1/notes/spaces/{id}");
    let patch = || {
        api.call(
            &api.maya,
            "PATCH",
            SPACE,
            &uri,
            &[
                ("idempotency-key", "fictional-rename-1"),
                ("if-match", "\"1\""),
            ],
            Some(json!({"name": "New name"})),
        )
    };
    let (first, second) = (patch().await, patch().await);
    assert_eq!(first.status, 200, "{}", show(&first));
    assert_eq!(second.status, 200, "{}", show(&second));
    assert_eq!(second.body["version"], first.body["version"]);
    let title: String =
        sqlx::query_scalar("SELECT title FROM graph.entity WHERE external_key = $1")
            .bind(format!("notes_space:{id}"))
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(title, "New name");
    let archive_uri = format!("/api/v1/notes/spaces/{id}:archive");
    let archive = || {
        api.call(
            &api.maya,
            "POST",
            ARCHIVE,
            &archive_uri,
            &[
                ("idempotency-key", "fictional-archive-1"),
                ("if-match", "\"2\""),
            ],
            None,
        )
    };
    let (first, second) = (archive().await, archive().await);
    assert_eq!(first.status, 200, "{}", show(&first));
    assert_eq!(second.status, 200, "{}", show(&second));
    let state: String =
        sqlx::query_scalar("SELECT state FROM graph.entity WHERE external_key = $1")
            .bind(format!("notes_space:{id}"))
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "archived");
}

#[tokio::test]
async fn a_user_removed_from_a_restricted_space_gets_no_replay_of_its_response() {
    let api = Api::new().await;
    let created = api
        .call(
            &api.tom,
            "POST",
            SPACES,
            SPACES,
            &[("idempotency-key", "fictional-team-1")],
            Some(json!({"name": "Team", "kind": "restricted"})),
        )
        .await;
    assert_eq!(created.status, 201, "{}", show(&created));
    let id = created.body["id"].as_str().unwrap().to_owned();
    let members = format!("/api/v1/notes/spaces/{id}/members");
    // Maya (an organisation admin) cannot see a restricted space she is not in; Tom adds himself
    // an admin colleague, then removes Ann after a write of hers.
    let added = api.add_member(&api.tom, &id, ANN, "admin").await;
    assert_eq!(added.status, 201, "{}", show(&added));
    let patch_uri = format!("/api/v1/notes/spaces/{id}");
    let rename = || {
        api.call(
            &api.ann,
            "PATCH",
            SPACE,
            &patch_uri,
            &[
                ("idempotency-key", "fictional-ann-rename"),
                ("if-match", "\"2\""),
            ],
            Some(json!({"name": "Renamed"})),
        )
    };
    let first = rename().await;
    assert_eq!(first.status, 200, "{}", show(&first));
    let replay = rename().await;
    assert_eq!(replay.status, 200, "{}", show(&replay));
    // Ann is removed; the key no longer returns the response of a space she cannot see.
    let removed = api
        .call(
            &api.tom,
            "DELETE",
            MEMBER,
            &format!("{members}/{}", ANN.as_uuid()),
            &[],
            None,
        )
        .await;
    assert_eq!(removed.status, 204, "{}", show(&removed));
    let after = rename().await;
    assert_ne!(after.status, 200, "{}", show(&after));
    assert!(after.body.get("name").is_none() || after.body["name"] != "Renamed");
}

#[tokio::test]
async fn the_graph_consistency_check_finds_spaces_and_pages_in_step() {
    let api = Api::new().await;
    let workspace = api.space("Product").await;
    let team = api.create(&api.tom, "Team", "restricted").await;
    let private = api.list(&api.tom).await;
    assert!(private.iter().any(|s| s["kind"] == "private"));
    api.new_page(&api.tom, &workspace, "Plan", "Text").await;
    // Rename and archive keep the entities in step.
    let renamed = api
        .call(
            &api.maya,
            "PATCH",
            SPACE,
            &format!("/api/v1/notes/spaces/{workspace}"),
            &[("if-match", "\"1\"")],
            Some(json!({"name": "Product 2"})),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", show(&renamed));
    let empty = api.space("Unused").await;
    let archived = api
        .call(
            &api.maya,
            "POST",
            ARCHIVE,
            &format!("/api/v1/notes/spaces/{empty}:archive"),
            &[("if-match", "\"1\"")],
            None,
        )
        .await;
    assert_eq!(archived.status, 200, "{}", show(&archived));
    let platform = &api.t.app.platform;
    let sources: Vec<_> = platform
        .registry_sources
        .iter()
        .filter(|s| s.module() == "notes")
        .cloned()
        .collect();
    let cx = wrapt_core::Ctx::system("notes.tests", platform.clock.clone());
    let report = platform
        .graph
        .check_consistency(&platform.db, &cx, &sources)
        .await
        .unwrap();
    let notes = report.module("notes").unwrap();
    assert!(notes.is_consistent(), "{notes:?}");
    // Three workspace/restricted/private spaces of this test plus the archived one, and a page.
    assert!(notes.checked >= 5, "{}", notes.checked);
    let _ = team;
}
