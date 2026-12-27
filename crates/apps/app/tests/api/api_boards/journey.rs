//! A person's way through the boards API: create, read, patch with versions, list, star, share,
//! archive, trash, restore, versions, templates, replay and the kill switch.

use serde_json::json;

use crate::api_boards::client::{ANN, Api, BOARDS, GUS};
use crate::support::TOM;

#[tokio::test]
async fn create_read_patch_and_stale_versions() {
    let api = Api::new().await;
    let created = api.create(&api.tom, json!({"title": "Roadmap"})).await;
    assert_eq!(created.status, 201, "{}", created.show());
    let key = created.body["key"].as_str().unwrap().to_owned();
    assert_eq!(key, "B-1");
    assert_eq!(created.header("location"), "/api/v1/boards/B-1");
    assert_eq!(created.header("etag"), "\"1\"");
    assert_eq!(created.body["my_role"], "owner");
    assert_eq!(created.body["visibility"], "org");

    let got = api.get(&api.ann, &key, "").await;
    assert_eq!(got.status, 200, "{}", got.show());
    assert_eq!(
        got.body["my_role"], "editor",
        "an org board gives members editor"
    );
    // A detail GET revalidates: the tag is the version and a hash of this viewer's body (PF-29).
    assert!(
        got.header("etag").starts_with("\"1-"),
        "{}",
        got.header("etag")
    );
    // A key or an id, and nothing else.
    let id = created.body["id"].as_str().unwrap();
    assert_eq!(api.get(&api.tom, id, "").await.status, 200);
    assert_eq!(api.get(&api.tom, "B-99", "").await.status, 404);
    assert_eq!(api.get(&api.tom, "b-1", "").await.status, 404);

    // A merge patch with If-Match moves the version; a stale one is 412 with the board.
    let patched = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            "",
            &[("if-match", "\"1\"")],
            Some(json!({"title": "Roadmap 2027", "description": "Fictional plan"})),
        )
        .await;
    assert_eq!(patched.status, 200, "{}", patched.show());
    assert_eq!(patched.header("etag"), "\"2\"");
    assert_eq!(patched.body["title"], "Roadmap 2027");
    let stale = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            "",
            &[("if-match", "\"1\"")],
            Some(json!({"title": "Stale"})),
        )
        .await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    assert_eq!(stale.body["current"]["version"], 2);
    // The body alternative.
    let by_body = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            "",
            &[],
            Some(json!({"title": "Roadmap 2028", "expected_version": 2})),
        )
        .await;
    assert_eq!(by_body.status, 200, "{}", by_body.show());
    // Bad input is a validation problem with a pointer; unknown fields are refused.
    let blank = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            "",
            &[],
            Some(json!({"title": " "})),
        )
        .await;
    assert_eq!((blank.status, blank.code()), (422, "validation_failed"));
    assert_eq!(blank.body["errors"][0]["pointer"], "/title");
    let unknown = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            "",
            &[],
            Some(json!({"owner_id": "x"})),
        )
        .await;
    assert_eq!(unknown.status, 400, "{}", unknown.show());
}

async fn list(
    api: &Api,
    who: &crate::api_boards::client::Browser,
    query: &str,
) -> crate::api_boards::client::Reply {
    let uri = format!("{BOARDS}{query}");
    api.call(who, "GET", BOARDS, &uri, &[], None).await
}

#[tokio::test]
async fn lists_filters_and_stars() {
    let api = Api::new().await;
    for title in ["Beta", "Alpha"] {
        let reply = api.create(&api.tom, json!({"title": title})).await;
        assert_eq!(reply.status, 201);
    }
    api.create(&api.maya, json!({"title": "Maya's"})).await;
    let titles = |reply: &crate::api_boards::client::Reply| -> Vec<String> {
        reply.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["title"].as_str().unwrap().to_owned())
            .collect()
    };
    let mine = list(&api, &api.tom, "?filter=mine&sort=title").await;
    assert_eq!(mine.status, 200, "{}", mine.show());
    assert_eq!(titles(&mine), ["Alpha", "Beta"]);
    let found = list(&api, &api.tom, "?q=ALP").await;
    assert_eq!(titles(&found), ["Alpha"]);
    let paged = list(&api, &api.tom, "?sort=title&limit=1").await;
    assert_eq!(titles(&paged), ["Alpha"]);
    let cursor = paged.body["next_cursor"].as_str().unwrap().to_owned();
    let uri = format!("{BOARDS}?sort=title&limit=2&cursor={cursor}");
    let next = api.call(&api.tom, "GET", BOARDS, &uri, &[], None).await;
    assert_eq!(titles(&next), ["Beta", "Maya's"]);
    assert!(next.body["next_cursor"].is_null());
    // A cursor belongs to its query: reused with another sort it is `400 cursor_mismatch`.
    let uri = format!("{BOARDS}?sort=created&limit=2&cursor={cursor}");
    let other = api.call(&api.tom, "GET", BOARDS, &uri, &[], None).await;
    assert_eq!(
        (other.status, other.code()),
        (400, "cursor_mismatch"),
        "{}",
        other.show()
    );
    // Bad parameters are `invalid_query` problems.
    for bad in ["?filter=nope", "?limit=abc", "?surprise=1"] {
        let reply = list(&api, &api.tom, bad).await;
        assert_eq!(
            (reply.status, reply.code()),
            (400, "invalid_query"),
            "{bad}"
        );
    }
    let too_many = list(&api, &api.tom, "?limit=500").await;
    assert_eq!(too_many.status, 422, "{}", too_many.show());

    // A star is the caller's alone and idempotent.
    for _ in 0..2 {
        let star = api.send(&api.tom, "POST", "B-2", ":star", &[], None).await;
        assert_eq!(star.status, 204, "{}", star.show());
    }
    let starred = list(&api, &api.tom, "?filter=starred").await;
    assert_eq!(titles(&starred), ["Alpha"]);
    assert_eq!(starred.body["items"][0]["starred"], true);
    assert!(titles(&list(&api, &api.maya, "?filter=starred").await).is_empty());
    let unstar = api
        .send(&api.tom, "POST", "B-2", ":unstar", &[], None)
        .await;
    assert_eq!(unstar.status, 204);
    assert!(titles(&list(&api, &api.tom, "?filter=starred").await).is_empty());
    let opened = api
        .send(&api.tom, "POST", "B-2", ":opened", &[], None)
        .await;
    assert_eq!(opened.status, 204);
    let got = api.get(&api.tom, "B-2", "").await;
    assert!(got.body["last_opened_at"].is_string());
}

#[tokio::test]
async fn sharing_roles_and_member_changes() {
    let api = Api::new().await;
    let created = api
        .create(
            &api.tom,
            json!({"title": "Team", "visibility": "restricted"}),
        )
        .await;
    let key = created.body["key"].as_str().unwrap().to_owned();
    // Nobody else sees it, an organisation admin included.
    for who in [&api.ann, &api.maya, &api.gus] {
        assert_eq!(api.get(who, &key, "").await.status, 404);
    }
    let ann = ANN.as_uuid().to_string();
    let added = api
        .send(
            &api.tom,
            "POST",
            &key,
            "/members",
            &[],
            Some(json!({"principal": ann, "role": "viewer"})),
        )
        .await;
    assert_eq!(added.status, 201, "{}", added.show());
    assert_eq!(added.body["role"], "viewer");
    let got = api.get(&api.ann, &key, "").await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body["my_role"], "viewer");
    // A viewer may not edit, share or delete.
    let denied = api
        .send(
            &api.ann,
            "PATCH",
            &key,
            "",
            &[],
            Some(json!({"title": "No"})),
        )
        .await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    let members = api.get(&api.ann, &key, "/members").await;
    assert_eq!(members.status, 200, "{}", members.show());
    assert_eq!(members.body["items"].as_array().unwrap().len(), 2);
    let denied = api
        .send(
            &api.ann,
            "POST",
            &key,
            "/members",
            &[],
            Some(json!({"principal": TOM.as_uuid().to_string(), "role": "editor"})),
        )
        .await;
    assert_eq!(denied.status, 403);
    // Promote, then Ann edits; a guest cannot be added.
    let member_path = format!("/members/{ann}");
    let changed = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            &member_path,
            &[],
            Some(json!({"role": "editor"})),
        )
        .await;
    assert_eq!(changed.status, 200, "{}", changed.show());
    let edited = api
        .send(
            &api.ann,
            "PATCH",
            &key,
            "",
            &[],
            Some(json!({"title": "Team board"})),
        )
        .await;
    assert_eq!(edited.status, 200, "{}", edited.show());
    let guest = api
        .send(
            &api.tom,
            "POST",
            &key,
            "/members",
            &[],
            Some(json!({"principal": GUS.as_uuid().to_string(), "role": "viewer"})),
        )
        .await;
    assert_eq!((guest.status, guest.code()), (422, "validation_failed"));
    // The owner makes it open to everyone with a smaller role.
    let opened_up = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            "",
            &[],
            Some(json!({"visibility": "org", "org_role": "viewer"})),
        )
        .await;
    assert_eq!(opened_up.status, 200, "{}", opened_up.show());
    assert_eq!(api.get(&api.maya, &key, "").await.status, 200);
    // Ann leaves.
    let left = api
        .send(&api.ann, "DELETE", &key, &member_path, &[], None)
        .await;
    assert_eq!(left.status, 204, "{}", left.show());
    assert_eq!(
        api.get(&api.ann, &key, "").await.body["my_role"],
        "viewer",
        "an org board still gives its org role"
    );
}

#[tokio::test]
async fn archive_trash_restore_and_versions() {
    let api = Api::new().await;
    let created = api.create(&api.tom, json!({"title": "Plan"})).await;
    let key = created.body["key"].as_str().unwrap().to_owned();
    let archived = api
        .send(&api.tom, "POST", &key, ":archive", &[], None)
        .await;
    assert_eq!(archived.status, 200, "{}", archived.show());
    assert!(archived.body["archived_at"].is_string());
    let uri = format!("{BOARDS}?filter=archived");
    let list = api.call(&api.tom, "GET", BOARDS, &uri, &[], None).await;
    assert_eq!(list.body["items"].as_array().unwrap().len(), 1);
    let back = api
        .send(&api.tom, "POST", &key, ":unarchive", &[], None)
        .await;
    assert_eq!(back.status, 200);
    assert!(back.body["archived_at"].is_null());

    // Only the owner deletes; a member gets 403, then the owner trashes and restores.
    let denied = api.send(&api.ann, "DELETE", &key, "", &[], None).await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    let deleted = api.send(&api.tom, "DELETE", &key, "", &[], None).await;
    assert_eq!(deleted.status, 204, "{}", deleted.show());
    assert_eq!(api.get(&api.tom, &key, "").await.status, 404);
    let uri = format!("{BOARDS}?filter=trash");
    let trash = api.call(&api.tom, "GET", BOARDS, &uri, &[], None).await;
    assert_eq!(trash.body["items"].as_array().unwrap().len(), 1);
    let restored = api
        .send(&api.tom, "POST", &key, ":restore", &[], None)
        .await;
    assert_eq!(restored.status, 200, "{}", restored.show());
    assert!(restored.body["deleted_at"].is_null());

    // Versions and copies run on the real document: the collaboration leader of this process
    // serves the module's server operations.
    let collab = api.start_collab().await;
    let versions = api.get(&api.tom, &key, "/versions").await;
    assert_eq!(versions.status, 200, "{}", versions.show());
    assert!(versions.body["items"].as_array().unwrap().is_empty());
    let save = api
        .send(
            &api.tom,
            "POST",
            &key,
            "/versions",
            &[],
            Some(json!({"label": "Before"})),
        )
        .await;
    assert_eq!(save.status, 201, "{}", save.show());
    assert_eq!(save.body["item_count"], 0);
    let version_id = save.body["id"].as_str().unwrap().to_owned();
    let restore = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/boards/{key}/versions/{id}:restore",
            &format!("{BOARDS}/{key}/versions/{version_id}:restore"),
            &[],
            None,
        )
        .await;
    assert_eq!(restore.status, 200, "{}", restore.show());
    let copy = api
        .send(&api.tom, "POST", &key, ":duplicate", &[], Some(json!({})))
        .await;
    assert_eq!(copy.status, 201, "{}", copy.show());
    assert_eq!(copy.body["source"]["kind"], "copy");
    collab.stop().await;
}

/// Registers a finished image file the way the files service would have stored a generated
/// thumbnail owned by the board.
async fn thumbnail_file(api: &Api, board_id: &str, board_key: &str, filename: &str) -> String {
    let id = uuid::Uuid::now_v7();
    let board: uuid::Uuid = board_id.parse().unwrap();
    sqlx::query(
        "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, purpose, \
         filename, content_type, size_bytes, status, created_by, created_at, updated_at, ready_at) \
         SELECT $1, 'test', 'k/' || $1::text, $3, $2, 'boards/board/' || $2::text || '/', 'image', \
         $4, 'image/png', 10, 'ready', (SELECT id FROM identity.\"user\" LIMIT 1), now(), now(), now()",
    )
    .bind(id)
    .bind(board)
    .bind(board_key)
    .bind(filename)
    .execute(api.t.test.admin())
    .await
    .unwrap();
    id.to_string()
}

#[tokio::test]
async fn a_version_is_previewed_and_an_editor_sets_the_thumbnail() {
    let api = Api::new().await;
    let created = api.create(&api.tom, json!({"title": "Plan"})).await;
    let key = created.body["key"].as_str().unwrap().to_owned();
    let collab = api.start_collab().await;
    let save = api
        .send(
            &api.tom,
            "POST",
            &key,
            "/versions",
            &[],
            Some(json!({"label": "Before"})),
        )
        .await;
    assert_eq!(save.status, 201, "{}", save.show());
    let id = save.body["id"].as_str().unwrap().to_owned();
    let template = "/api/v1/boards/{key}/versions/{id}";
    let detail = api
        .call(
            &api.ann,
            "GET",
            template,
            &format!("{BOARDS}/{key}/versions/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(detail.status, 200, "{}", detail.show());
    assert_eq!(detail.body["version"]["id"], id.as_str());
    assert!(detail.body["items"].as_array().unwrap().is_empty());
    let missing = uuid::Uuid::now_v7();
    let unknown = api
        .call(
            &api.ann,
            "GET",
            template,
            &format!("{BOARDS}/{key}/versions/{missing}"),
            &[],
            None,
        )
        .await;
    assert_eq!(unknown.status, 404);

    // An editor (Ann, on an org board) sets the thumbnail; the version does not move.
    let board_id = created.body["id"].as_str().unwrap().to_owned();
    let file = thumbnail_file(&api, &board_id, &key, "board-thumbnail.png").await;
    // A file of another board, or one that is not a generated thumbnail, is refused.
    let other = api.create(&api.tom, json!({"title": "Other"})).await;
    let other_file = thumbnail_file(
        &api,
        other.body["id"].as_str().unwrap(),
        other.body["key"].as_str().unwrap(),
        "board-thumbnail.png",
    )
    .await;
    let plain = thumbnail_file(&api, &board_id, &key, "photo.png").await;
    for refused in [&other_file, &plain] {
        let put = api
            .send(
                &api.ann,
                "POST",
                &key,
                ":setThumbnail",
                &[],
                Some(json!({"file_id": refused})),
            )
            .await;
        assert_eq!(put.status, 422, "{}", put.show());
    }
    let before = api.get(&api.tom, &key, "").await;
    let put = api
        .send(
            &api.ann,
            "POST",
            &key,
            ":setThumbnail",
            &[],
            Some(json!({"file_id": file})),
        )
        .await;
    assert_eq!(put.status, 200, "{}", put.show());
    assert_eq!(put.body["thumbnail_file_id"], file.as_str());
    assert_eq!(put.body["version"], before.body["version"]);
    let after = api.get(&api.tom, &key, "").await;
    assert_eq!(after.body["thumbnail_file_id"], file.as_str());
    // A replacement retires the first file through the files service.
    let second = thumbnail_file(&api, &board_id, &key, "board-thumbnail.png").await;
    let again = api
        .send(
            &api.ann,
            "POST",
            &key,
            ":setThumbnail",
            &[],
            Some(json!({"file_id": second})),
        )
        .await;
    assert_eq!(again.status, 200, "{}", again.show());
    let bad = api
        .send(
            &api.ann,
            "POST",
            &key,
            ":setThumbnail",
            &[],
            Some(json!({"file_id": "nope"})),
        )
        .await;
    assert!(bad.status == 400 || bad.status == 422, "{}", bad.show());
    collab.stop().await;
}

#[tokio::test]
async fn replaying_a_create_returns_the_original_response() {
    let api = Api::new().await;
    let send = || {
        api.call(
            &api.tom,
            "POST",
            BOARDS,
            BOARDS,
            &[("idempotency-key", "fictional-board-1")],
            Some(json!({"title": "Once"})),
        )
    };
    let first = send().await;
    let second = send().await;
    assert_eq!(first.status, 201, "{}", first.show());
    assert_eq!(second.status, 201, "{}", second.show());
    assert_eq!(second.body["id"], first.body["id"]);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.board WHERE title = 'Once'")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
    // The events carry the key, so a retried write emits once.
    let created: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type = 'boards.board.created'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(created, 1);
}

#[tokio::test]
async fn every_route_answers_503_while_the_module_is_off() {
    let api = Api::new().await;
    let created = api.create(&api.tom, json!({"title": "Plan"})).await;
    let key = created.body["key"].as_str().unwrap().to_owned();
    api.gate(false).await;
    for (method, suffix, body) in [
        ("GET", "", None),
        ("PATCH", "", Some(json!({"title": "x"}))),
        ("DELETE", "", None),
        ("POST", ":archive", None),
        ("GET", "/members", None),
        ("GET", "/versions", None),
        ("POST", ":star", None),
    ] {
        let reply = api.send(&api.tom, method, &key, suffix, &[], body).await;
        assert_eq!(
            (reply.status, reply.code()),
            (503, "service_unavailable"),
            "{method} {suffix}"
        );
        assert_eq!(reply.body["detail"], "The boards module is turned off.");
    }
    let list = api.call(&api.tom, "GET", BOARDS, BOARDS, &[], None).await;
    assert_eq!(list.status, 503);
    let create = api.create(&api.tom, json!({"title": "x"})).await;
    assert_eq!(create.status, 503);
    api.gate(true).await;
    assert_eq!(api.get(&api.tom, &key, "").await.status, 200);
}

#[tokio::test]
async fn templates_list_create_from_a_template_and_save_as_a_template() {
    let api = Api::new().await;
    const TEMPLATES: &str = "/api/v1/board-templates";
    let list = api
        .call(&api.ann, "GET", TEMPLATES, TEMPLATES, &[], None)
        .await;
    assert_eq!(list.status, 200, "{}", list.show());
    let ids: Vec<&str> = list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "blank",
            "retro",
            "kanban",
            "storymap",
            "flow",
            "brainstorm",
            "swot",
            "journey",
            "prioritisation",
            "sprint",
        ]
    );
    assert_eq!(list.body["items"][1]["kind"], "builtin");
    assert!(list.body["items"][1]["preview"]["shapes"].is_array());

    // The server of these journeys runs no document leader, so only the empty template fills a
    // board here; the filled ones are covered against the document store in the module's tests.
    let board = api
        .create(&api.tom, json!({"title": "Sprint 40", "template": "blank"}))
        .await;
    assert_eq!(board.status, 201, "{}", board.show());
    assert_eq!(
        board.body["source"],
        json!({"kind": "template", "ref": "blank"})
    );
    assert_eq!(board.body["item_count"], 0);
    let unknown = api.create(&api.tom, json!({"template": "nope"})).await;
    assert_eq!((unknown.status, unknown.code()), (422, "validation_failed"));
    assert_eq!(unknown.body["errors"][0]["pointer"], "/template");

    // Save it as a company template: the owner only; the board is unchanged.
    let key = board.body["key"].as_str().unwrap().to_owned();
    let denied = api
        .send(
            &api.ann,
            "POST",
            &key,
            ":saveAsTemplate",
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(denied.status, 403, "{}", denied.show());
    // Everything past the permission check reads the document through the leader, which these
    // journeys do not run; the module's tests cover saving, listing and using company templates.
    let bad = api
        .send(
            &api.tom,
            "POST",
            &key,
            ":saveAsTemplate",
            &[],
            Some(json!({"category": "x".repeat(65)})),
        )
        .await;
    assert_eq!(
        (bad.status, bad.code()),
        (422, "validation_failed"),
        "{}",
        bad.show()
    );
    assert_eq!(bad.body["errors"][0]["pointer"], "/category");
}
