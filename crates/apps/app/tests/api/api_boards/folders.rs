//! The folder routes and the `folder` filter of the list, through the assembled app.

use serde_json::json;

use crate::api_boards::client::{Api, BOARDS, Browser, Reply};

const FOLDERS: &str = "/api/v1/board-folders";
const FOLDER: &str = "/api/v1/board-folders/{id}";

async fn folders(api: &Api, who: &Browser) -> Reply {
    api.call(who, "GET", FOLDERS, FOLDERS, &[], None).await
}

async fn make(api: &Api, who: &Browser, name: &str) -> Reply {
    api.call(
        who,
        "POST",
        FOLDERS,
        FOLDERS,
        &[],
        Some(json!({"name": name})),
    )
    .await
}

#[tokio::test]
async fn folders_are_created_listed_renamed_with_versions_and_deleted() {
    let api = Api::new().await;
    let created = make(&api, &api.tom, "Roadmaps").await;
    assert_eq!(created.status, 201, "{}", created.show());
    let id = created.body["id"].as_str().unwrap().to_owned();
    assert_eq!(created.header("location"), format!("{FOLDERS}/{id}"));
    assert_eq!(created.header("etag"), "\"1\"");
    assert_eq!(created.body["name"], "Roadmaps");
    assert_eq!(created.body["board_count"], 0);

    let listed = folders(&api, &api.ann).await;
    assert_eq!(listed.status, 200, "{}", listed.show());
    assert_eq!(listed.body["items"][0]["name"], "Roadmaps");

    let uri = format!("{FOLDERS}/{id}");
    let renamed = api
        .call(
            &api.ann,
            "PATCH",
            FOLDER,
            &uri,
            &[("if-match", "\"1\"")],
            Some(json!({"name": "Plans"})),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.show());
    assert_eq!(renamed.header("etag"), "\"2\"");
    assert_eq!(renamed.body["name"], "Plans");
    let stale = api
        .call(
            &api.ann,
            "PATCH",
            FOLDER,
            &uri,
            &[("if-match", "\"1\"")],
            Some(json!({"name": "Late"})),
        )
        .await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    // The body alternative to If-Match.
    let by_body = api
        .call(
            &api.ann,
            "PATCH",
            FOLDER,
            &uri,
            &[],
            Some(json!({"name": "Plans 2", "expected_version": 2})),
        )
        .await;
    assert_eq!(by_body.status, 200, "{}", by_body.show());
    // Names are checked and unique ignoring case.
    let other = make(&api, &api.tom, "plans 2").await;
    assert_eq!((other.status, other.code()), (422, "validation_failed"));
    assert_eq!(other.body["errors"][0]["pointer"], "/name");
    let blank = make(&api, &api.tom, "  ").await;
    assert_eq!((blank.status, blank.code()), (422, "validation_failed"));
    let unknown = api
        .call(
            &api.tom,
            "POST",
            FOLDERS,
            FOLDERS,
            &[],
            Some(json!({"name": "X", "owner": "y"})),
        )
        .await;
    assert_eq!(unknown.status, 400, "{}", unknown.show());

    let stale_delete = api
        .call(
            &api.tom,
            "DELETE",
            FOLDER,
            &uri,
            &[("if-match", "\"1\"")],
            None,
        )
        .await;
    assert_eq!(stale_delete.status, 412, "{}", stale_delete.show());
    let deleted = api
        .call(
            &api.tom,
            "DELETE",
            FOLDER,
            &uri,
            &[("if-match", "\"3\"")],
            None,
        )
        .await;
    assert_eq!(deleted.status, 204, "{}", deleted.show());
    let gone = api.call(&api.tom, "DELETE", FOLDER, &uri, &[], None).await;
    assert_eq!((gone.status, gone.code()), (404, "not_found"));
    let bad_id = api
        .call(
            &api.tom,
            "DELETE",
            FOLDER,
            "/api/v1/board-folders/nope",
            &[],
            None,
        )
        .await;
    assert_eq!(bad_id.status, 404);
}

#[tokio::test]
async fn guests_are_refused_and_a_retried_create_runs_once() {
    let api = Api::new().await;
    let denied = make(&api, &api.gus, "Mine").await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    let listing = folders(&api, &api.gus).await;
    assert_eq!(listing.status, 403, "{}", listing.show());

    let send = || {
        api.call(
            &api.tom,
            "POST",
            FOLDERS,
            FOLDERS,
            &[("idempotency-key", "fictional-folder-1")],
            Some(json!({"name": "Once"})),
        )
    };
    let (first, second) = (send().await, send().await);
    // A folder is not a graph entity, so the layer cannot authorize replaying its body: the
    // retry is a 409 that names the completed status, and the write happened once.
    assert_eq!(first.status, 201, "{}", first.show());
    assert_eq!((second.status, second.code()), (409, "conflict"));
    assert_eq!(second.body["completed_status"], 201);
    assert_eq!(
        folders(&api, &api.tom).await.body["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_board_is_filed_through_the_patch_and_the_list_filters_by_folder() {
    let api = Api::new().await;
    let folder = make(&api, &api.tom, "Roadmaps").await;
    let id = folder.body["id"].as_str().unwrap().to_owned();
    let board = api.create(&api.tom, json!({"title": "Plan"})).await;
    api.create(&api.tom, json!({"title": "Loose"})).await;
    let key = board.body["key"].as_str().unwrap().to_owned();
    assert!(board.body["folder_id"].is_null());

    let filed = api
        .send(
            &api.ann,
            "PATCH",
            &key,
            "",
            &[("if-match", "\"1\"")],
            Some(json!({"folder_id": id})),
        )
        .await;
    assert_eq!(filed.status, 200, "{}", filed.show());
    assert_eq!(filed.body["folder_id"], id);
    assert_eq!(filed.header("etag"), "\"2\"");
    let unknown = api
        .send(
            &api.ann,
            "PATCH",
            &key,
            "",
            &[],
            Some(json!({"folder_id": "019a0000-0000-7000-8000-000000000001"})),
        )
        .await;
    assert_eq!((unknown.status, unknown.code()), (422, "validation_failed"));
    assert_eq!(unknown.body["errors"][0]["pointer"], "/folder_id");
    let guest = api
        .send(
            &api.gus,
            "PATCH",
            &key,
            "",
            &[],
            Some(json!({"folder_id": id})),
        )
        .await;
    assert_eq!(guest.status, 403, "{}", guest.show());

    let titles = |reply: &Reply| -> Vec<String> {
        reply.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["title"].as_str().unwrap().to_owned())
            .collect()
    };
    let list = |query: String| {
        let api = &api;
        async move {
            let uri = format!("{BOARDS}{query}");
            api.call(&api.tom, "GET", BOARDS, &uri, &[], None).await
        }
    };
    assert_eq!(titles(&list(format!("?folder={id}")).await), ["Plan"]);
    assert_eq!(titles(&list("?folder=none".into()).await), ["Loose"]);
    let bad = list("?folder=nope".into()).await;
    assert_eq!((bad.status, bad.code()), (400, "invalid_query"));
    let counted = folders(&api, &api.ann).await;
    assert_eq!(counted.body["items"][0]["board_count"], 1);

    // Deleting the folder takes the board out of it and moves its version.
    let deleted = api
        .call(
            &api.tom,
            "DELETE",
            FOLDER,
            &format!("{FOLDERS}/{id}"),
            &[("if-match", "\"1\"")],
            None,
        )
        .await;
    assert_eq!(deleted.status, 204, "{}", deleted.show());
    let after = api.get(&api.tom, &key, "").await;
    assert!(after.body["folder_id"].is_null());
    assert!(
        after.header("etag").starts_with("\"3-"),
        "{}",
        after.header("etag")
    );
}

#[tokio::test]
async fn the_project_parameter_places_boards_and_folders_in_a_project_and_filters_them() {
    let api = Api::new().await;
    let default = "01930000-0000-7000-8000-00000000de01";
    // A board and a folder are created in the first project by its slug, in the query or the body.
    let uri = format!("{BOARDS}?project=default");
    let board = api
        .call(
            &api.tom,
            "POST",
            BOARDS,
            &uri,
            &[],
            Some(json!({"title": "Placed"})),
        )
        .await;
    assert_eq!(board.status, 201, "{}", board.show());
    assert_eq!(board.body["project_id"], default);
    let folder = api
        .call(
            &api.tom,
            "POST",
            FOLDERS,
            FOLDERS,
            &[],
            Some(json!({"name": "Placed folder", "project": "default"})),
        )
        .await;
    assert_eq!(folder.status, 201, "{}", folder.show());
    assert_eq!(folder.body["project_id"], default);
    // The list filters by the project and `all` lists every project; an unknown one is a 404.
    for project in ["default", "all"] {
        let uri = format!("{BOARDS}?project={project}");
        let listed = api.call(&api.tom, "GET", BOARDS, &uri, &[], None).await;
        assert_eq!(listed.status, 200, "{}", listed.show());
        assert_eq!(listed.body["items"][0]["title"], "Placed");
        let uri = format!("{FOLDERS}?project={project}");
        let listed = api.call(&api.tom, "GET", FOLDERS, &uri, &[], None).await;
        assert_eq!(listed.status, 200, "{}", listed.show());
        assert_eq!(listed.body["items"][0]["name"], "Placed folder");
    }
    let uri = format!("{BOARDS}?project=nowhere");
    let missing = api.call(&api.tom, "GET", BOARDS, &uri, &[], None).await;
    assert_eq!(missing.status, 404, "{}", missing.show());
}
