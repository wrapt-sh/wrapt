//! The spaces and members API through browser sessions (plan D3, D16).

use serde_json::json;

use crate::api_notes::client::{ANN, ARCHIVE, Api, GUS, MEMBER, MEMBERS, SPACE, SPACES, show};
use crate::support::{MAYA, TOM};

#[tokio::test]
async fn the_first_list_creates_each_persons_private_space_once() {
    let api = Api::new().await;
    let first = api.list(&api.tom).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["kind"], "private");
    assert_eq!(first[0]["owner_id"], json!(TOM.as_uuid()));
    assert_eq!(first[0]["my_role"], "admin");
    let again = api.list(&api.tom).await;
    assert_eq!(again[0]["id"], first[0]["id"]);
    // Others do not see it; a guest sees nothing.
    let ann = api.list(&api.ann).await;
    assert_eq!(ann.len(), 1);
    assert_ne!(ann[0]["id"], first[0]["id"]);
    assert!(api.list(&api.gus).await.is_empty());
}

#[tokio::test]
async fn who_may_create_which_kind() {
    let api = Api::new().await;
    // Admins create workspace spaces.
    let ok = api.create(&api.maya, "Product", "workspace").await;
    assert_eq!(ok.status, 201, "{}", show(&ok));
    assert_eq!(ok.header("etag"), "\"1\"");
    let id = ok.body["id"].as_str().unwrap();
    assert_eq!(ok.header("location"), format!("/api/v1/notes/spaces/{id}"));
    assert_eq!(ok.body["kind"], "workspace");
    assert_eq!(ok.body["ref"], format!("notes_space:{id}"));
    // Members do not; they create restricted spaces and become their admin.
    let denied = api.create(&api.tom, "Company", "workspace").await;
    assert_eq!(
        (denied.status, denied.code()),
        (403, "forbidden"),
        "{}",
        show(&denied)
    );
    let team = api.create(&api.tom, "Team", "restricted").await;
    assert_eq!(team.status, 201, "{}", show(&team));
    assert_eq!(team.body["my_role"], "admin");
    let team_id = team.body["id"].as_str().unwrap().to_owned();
    let members = api
        .call(
            &api.tom,
            "GET",
            MEMBERS,
            &format!("/api/v1/notes/spaces/{team_id}/members"),
            &[],
            None,
        )
        .await;
    assert_eq!(members.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(members.body["items"][0]["role"], "admin");
    // Guests create nothing; nobody creates a private space by hand.
    for kind in ["workspace", "restricted"] {
        let r = api.create(&api.gus, "Nope", kind).await;
        assert_eq!(r.status, 403, "{kind}: {}", show(&r));
    }
    let private = api.create(&api.tom, "Mine", "private").await;
    assert_eq!(
        (private.status, private.code()),
        (422, "validation_failed"),
        "{}",
        show(&private)
    );
    assert_eq!(private.body["errors"][0]["pointer"], "/kind");
    // The product space is visible to everyone but the guest; the team only to its member.
    assert!(
        api.list(&api.ann)
            .await
            .iter()
            .any(|s| s["name"] == "Product")
    );
    assert!(api.list(&api.ann).await.iter().all(|s| s["name"] != "Team"));
    assert!(
        api.list(&api.maya)
            .await
            .iter()
            .all(|s| s["name"] != "Team")
    );
    assert!(api.list(&api.gus).await.is_empty());
}

#[tokio::test]
async fn bodies_are_validated() {
    let api = Api::new().await;
    for (body, status, code) in [
        (
            json!({"name": "", "kind": "workspace"}),
            422,
            "validation_failed",
        ),
        (
            json!({"name": "x".repeat(101), "kind": "workspace"}),
            422,
            "validation_failed",
        ),
        (
            json!({"name": "Ok", "kind": "workspace", "default_role": "admin"}),
            422,
            "validation_failed",
        ),
        (
            json!({"name": "Ok", "kind": "workspace", "extra": 1}),
            400,
            "unknown_field",
        ),
        (
            json!({"name": "Ok", "kind": "shared"}),
            400,
            "malformed_request",
        ),
    ] {
        let r = api
            .call(&api.maya, "POST", SPACES, SPACES, &[], Some(body.clone()))
            .await;
        assert_eq!((r.status, r.code()), (status, code), "{body}: {}", show(&r));
    }
    assert!(
        api.list(&api.maya)
            .await
            .iter()
            .all(|s| s["kind"] == "private")
    );
}

#[tokio::test]
async fn settings_use_merge_patch_and_versions() {
    let api = Api::new().await;
    let space = api.create(&api.tom, "Team", "restricted").await.body;
    let id = space["id"].as_str().unwrap();
    let uri = format!("/api/v1/notes/spaces/{id}");
    let patch = |body: serde_json::Value, headers: &'static [(&'static str, &'static str)]| {
        api.call(&api.tom, "PATCH", SPACE, &uri, headers, Some(body))
    };
    let renamed = patch(
        json!({"name": "Crew", "icon": "📘"}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(renamed.status, 200, "{}", show(&renamed));
    assert_eq!(renamed.header("etag"), "\"2\"");
    assert_eq!(renamed.body["name"], "Crew");
    assert_eq!(renamed.body["icon"], "📘");
    // null clears the icon.
    let cleared = patch(json!({"icon": null}), &[]).await;
    assert_eq!(cleared.body["icon"], json!(null));
    assert_eq!(cleared.body["version"], 3);
    // A stale If-Match is 412 and shows the space as it is now.
    let stale = patch(json!({"name": "Late"}), &[("if-match", "\"1\"")]).await;
    assert_eq!(
        (stale.status, stale.code()),
        (412, "version_conflict"),
        "{}",
        show(&stale)
    );
    assert_eq!(stale.body["current"]["name"], "Crew");
    // A null name is a type error, not a clear.
    let bad = patch(json!({"name": null}), &[]).await;
    assert_eq!(bad.status, 400, "{}", show(&bad));
    // A body version works too.
    let by_body = patch(json!({"name": "Squad", "expected_version": 3}), &[]).await;
    assert_eq!(by_body.status, 200, "{}", show(&by_body));
    // Other people cannot see the space to change it; members who are not admins are refused.
    let other = api
        .call(
            &api.ann,
            "PATCH",
            SPACE,
            &uri,
            &[],
            Some(json!({"name": "Mine"})),
        )
        .await;
    assert_eq!(
        (other.status, other.code()),
        (404, "not_found"),
        "{}",
        show(&other)
    );
    api.add_member(&api.tom, id, ANN, "editor").await;
    let editor = api
        .call(
            &api.ann,
            "PATCH",
            SPACE,
            &uri,
            &[],
            Some(json!({"name": "Mine"})),
        )
        .await;
    assert_eq!(
        (editor.status, editor.code()),
        (403, "forbidden"),
        "{}",
        show(&editor)
    );
    // A malformed id is the same 404.
    let nope = api
        .call(
            &api.tom,
            "PATCH",
            SPACE,
            "/api/v1/notes/spaces/not-an-id",
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(nope.status, 404);
}

#[tokio::test]
async fn archive_needs_an_empty_space() {
    let api = Api::new().await;
    let space = api.create(&api.maya, "Old", "workspace").await.body;
    let id = space["id"].as_str().unwrap().to_owned();
    let uri = format!("/api/v1/notes/spaces/{id}:archive");
    // A page (inserted directly: the page API is a later group) blocks it.
    sqlx::query(
        "INSERT INTO notes.note (id, number, space_id, rank, title, owner_id, created_at,
            created_by, created_via, updated_at, updated_by, updated_via)
         VALUES ($1, 1, $2, 'a0', 'Fictional page', $3, now(), $3, '{}', now(), $3, '{}')",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(uuid::Uuid::parse_str(&id).unwrap())
    .bind(MAYA.as_uuid())
    .execute(api.t.test.admin())
    .await
    .unwrap();
    let blocked = api.call(&api.maya, "POST", ARCHIVE, &uri, &[], None).await;
    assert_eq!(
        (blocked.status, blocked.code()),
        (409, "conflict"),
        "{}",
        show(&blocked)
    );
    sqlx::query("DELETE FROM notes.note")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    // Members who only edit cannot archive.
    let denied = api.call(&api.tom, "POST", ARCHIVE, &uri, &[], None).await;
    assert_eq!(
        (denied.status, denied.code()),
        (403, "forbidden"),
        "{}",
        show(&denied)
    );
    let done = api.call(&api.maya, "POST", ARCHIVE, &uri, &[], None).await;
    assert_eq!(done.status, 200, "{}", show(&done));
    assert!(done.body["archived_at"].is_string());
    assert!(
        api.list(&api.maya)
            .await
            .iter()
            .all(|s| s["id"] != json!(id))
    );
    let again = api.call(&api.maya, "POST", ARCHIVE, &uri, &[], None).await;
    assert_eq!(again.status, 404, "{}", show(&again));
}

#[tokio::test]
async fn members_are_managed_by_space_admins() {
    let api = Api::new().await;
    let team = api.create(&api.tom, "Team", "restricted").await.body;
    let id = team["id"].as_str().unwrap().to_owned();
    let members = format!("/api/v1/notes/spaces/{id}/members");
    let one = |user: &str| format!("/api/v1/notes/spaces/{id}/members/{user}");

    let added = api.add_member(&api.tom, &id, ANN, "viewer").await;
    assert_eq!(added.status, 201, "{}", show(&added));
    assert_eq!(added.body["role"], "viewer");
    assert_eq!(
        added.header("location"),
        format!("/api/v1/notes/spaces/{id}/members/{}", ANN.as_uuid())
    );
    let dup = api.add_member(&api.tom, &id, ANN, "editor").await;
    assert_eq!(
        (dup.status, dup.code()),
        (409, "conflict"),
        "{}",
        show(&dup)
    );
    // Guests and unknown users cannot be members.
    let guest = api.add_member(&api.tom, &id, GUS, "viewer").await;
    assert_eq!(
        (guest.status, guest.code()),
        (422, "validation_failed"),
        "{}",
        show(&guest)
    );
    assert_eq!(guest.body["errors"][0]["pointer"], "/user_id");
    let unknown = api
        .add_member(&api.tom, &id, wrapt_core::id::UserId::new(), "viewer")
        .await;
    assert_eq!(unknown.status, 422, "{}", show(&unknown));
    // A viewer sees the members but changes nothing.
    let listed = api
        .call(&api.ann, "GET", MEMBERS, &members, &[], None)
        .await;
    assert_eq!(listed.body["items"].as_array().unwrap().len(), 2);
    let denied = api.add_member(&api.ann, &id, MAYA, "viewer").await;
    assert_eq!(
        (denied.status, denied.code()),
        (403, "forbidden"),
        "{}",
        show(&denied)
    );
    // An outsider finds nothing.
    let outsider = api
        .call(&api.maya, "GET", MEMBERS, &members, &[], None)
        .await;
    assert_eq!(outsider.status, 404, "{}", show(&outsider));

    let changed = api
        .call(
            &api.tom,
            "PATCH",
            MEMBER,
            &one(&ANN.as_uuid().to_string()),
            &[],
            Some(json!({"role": "editor"})),
        )
        .await;
    assert_eq!(changed.status, 200, "{}", show(&changed));
    assert_eq!(changed.body["role"], "editor");
    // The last admin cannot leave or step down.
    let tom = TOM.as_uuid().to_string();
    let demote = api
        .call(
            &api.tom,
            "PATCH",
            MEMBER,
            &one(&tom),
            &[],
            Some(json!({"role": "viewer"})),
        )
        .await;
    assert_eq!(
        (demote.status, demote.code()),
        (409, "conflict"),
        "{}",
        show(&demote)
    );
    let remove_last = api
        .call(&api.tom, "DELETE", MEMBER, &one(&tom), &[], None)
        .await;
    assert_eq!(
        (remove_last.status, remove_last.code()),
        (409, "conflict"),
        "{}",
        show(&remove_last)
    );
    // Removing someone else works, twice is not found.
    let ann = ANN.as_uuid().to_string();
    let removed = api
        .call(&api.tom, "DELETE", MEMBER, &one(&ann), &[], None)
        .await;
    assert_eq!(removed.status, 204, "{}", show(&removed));
    let gone = api
        .call(&api.tom, "DELETE", MEMBER, &one(&ann), &[], None)
        .await;
    assert_eq!(gone.status, 404, "{}", show(&gone));
    // A private space takes no members.
    let private = api
        .list(&api.tom)
        .await
        .into_iter()
        .find(|s| s["kind"] == "private")
        .unwrap();
    let r = api
        .add_member(&api.tom, private["id"].as_str().unwrap(), ANN, "viewer")
        .await;
    assert_eq!(
        (r.status, r.code()),
        (422, "validation_failed"),
        "{}",
        show(&r)
    );
}

#[tokio::test]
async fn a_repeated_idempotent_create_runs_once() {
    let api = Api::new().await;
    let send = || {
        api.call(
            &api.tom,
            "POST",
            SPACES,
            SPACES,
            &[("idempotency-key", "fictional-create-1")],
            Some(json!({"name": "Once", "kind": "restricted"})),
        )
    };
    let first = send().await;
    let second = send().await;
    assert_eq!(first.status, 201, "{}", show(&first));
    // The composed app registers no replay guard, so a replay is refused (the client reads the
    // resource instead) and the handler does not run again.
    assert_eq!(
        (second.status, second.code()),
        (409, "conflict"),
        "{}",
        show(&second)
    );
    assert_eq!(second.body["completed_status"], 201);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.space WHERE name = 'Once'")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn unauthenticated_requests_are_refused() {
    let api = Api::new().await;
    let request = axum::http::Request::builder()
        .uri(SPACES)
        .body(axum::body::Body::empty())
        .unwrap();
    let response = crate::support::send(&api.app, request, None).await;
    assert_eq!(response.status(), 401);
}
