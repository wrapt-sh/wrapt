//! Comments on pages through `/api/v1/comments` (plan D3, D20, NTS-FR-90): the shell asks Notes'
//! policy after its own check. A Viewer of a workspace space reads and does not comment; a
//! Commenter comments.

use serde_json::json;

use crate::api_notes::client::{Api, SPACES, show};
use crate::support::TOM;

#[tokio::test]
async fn a_viewer_cannot_comment_on_a_page_and_a_commenter_can() {
    let api = Api::new().await;
    // A workspace space where members are viewers unless a member row says more.
    let space = api
        .call(
            &api.maya,
            "POST",
            SPACES,
            SPACES,
            &[],
            Some(json!({"name": "Handbook", "kind": "workspace", "default_role": "viewer"})),
        )
        .await;
    assert_eq!(space.status, 201, "{}", show(&space));
    let space = space.body["id"].as_str().unwrap().to_owned();
    let page = api
        .new_page(&api.maya, &space, "Rules", "# Rules\n\nBe kind")
        .await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    let comment = |body: &str| Some(json!({"subject": key, "body_md": body}));

    // Tom is a member with the default role, a viewer: he can read the page, not comment.
    let read = api
        .call(
            &api.tom,
            "GET",
            "/api/v1/notes/{key}",
            &format!("/api/v1/notes/{key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(read.status, 200, "{}", show(&read));
    let refused = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/comments",
            "/api/v1/comments",
            &[],
            comment("Looks good"),
        )
        .await;
    assert_eq!(
        (refused.status, refused.code()),
        (403, "forbidden"),
        "{}",
        show(&refused)
    );

    // As a commenter he may.
    let added = api.add_member(&api.maya, &space, TOM, "commenter").await;
    assert_eq!(added.status, 201, "{}", show(&added));
    let created = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/comments",
            "/api/v1/comments",
            &[],
            comment("Looks good"),
        )
        .await;
    assert_eq!(created.status, 201, "{}", show(&created));
    // The page's history shows it.
    api.drain_events().await;
    let (summary, data): (String, serde_json::Value) = sqlx::query_as(
        "SELECT summary, data FROM events.activity WHERE subject_ref = $1 AND kind = 'commented'",
    )
    .bind(&key)
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(summary, format!("Commented on [[{key}]]"));
    assert_eq!(data["comment_id"], created.body["id"]);

    // Editing his own comment asks the policy too: back to viewer, no edit.
    let id = created.body["id"].as_str().unwrap().to_owned();
    let lowered = api
        .call(
            &api.maya,
            "PATCH",
            crate::api_notes::client::MEMBER,
            &format!("/api/v1/notes/spaces/{space}/members/{}", TOM.as_uuid()),
            &[],
            Some(json!({"role": "viewer"})),
        )
        .await;
    assert_eq!(lowered.status, 200, "{}", show(&lowered));
    let edit = api
        .call(
            &api.tom,
            "PATCH",
            "/api/v1/comments/{id}",
            &format!("/api/v1/comments/{id}"),
            &[],
            Some(json!({"body_md": "Looks great"})),
        )
        .await;
    assert_eq!(edit.status, 403, "{}", show(&edit));
}
