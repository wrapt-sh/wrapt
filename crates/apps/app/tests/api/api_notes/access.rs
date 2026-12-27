//! Membership sets, in-process eviction, the kill switch and the events a REST write leaves.

use serde_json::json;
use uuid::Uuid;

use crate::api_notes::client::{ANN, Api, MEMBER, show};
use crate::support::{MAYA, TOM};

fn parse(id: &serde_json::Value) -> Uuid {
    Uuid::parse_str(id.as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn membership_changes_reach_a_cached_session_at_once() {
    let api = Api::new().await;
    let team = api.create(&api.tom, "Team", "restricted").await.body;
    let space = parse(&team["id"]);
    // Ann's session has been resolved (and cached) before she joins.
    assert!(!api.principal_ids(&api.ann).await.contains(&space));
    let added = api
        .add_member(&api.tom, &space.to_string(), ANN, "viewer")
        .await;
    assert_eq!(added.status, 201, "{}", show(&added));
    // The next resolution shows the set without waiting for the 30 s cache.
    assert!(api.principal_ids(&api.ann).await.contains(&space));
    // Tom's own set arrived with the space he created.
    assert!(api.principal_ids(&api.tom).await.contains(&space));
    // Workspace and private spaces are not sets.
    let open = api.create(&api.maya, "Product", "workspace").await.body;
    assert!(
        !api.principal_ids(&api.ann)
            .await
            .contains(&parse(&open["id"]))
    );

    let uri = format!("/api/v1/notes/spaces/{space}/members/{}", ANN.as_uuid());
    let removed = api.call(&api.tom, "DELETE", MEMBER, &uri, &[], None).await;
    assert_eq!(removed.status, 204, "{}", show(&removed));
    assert!(!api.principal_ids(&api.ann).await.contains(&space));
}

#[tokio::test]
async fn rest_writes_leave_space_events_with_the_spaces_acl() {
    let api = Api::new().await;
    let open = api.create(&api.maya, "Product", "workspace").await.body;
    let team = api.create(&api.tom, "Team", "restricted").await.body;
    let team_id = team["id"].as_str().unwrap().to_owned();
    api.add_member(&api.tom, &team_id, ANN, "commenter").await;
    api.list(&api.ann).await;

    let rows: Vec<(String, String, serde_json::Value, serde_json::Value)> = sqlx::query_as(
        "SELECT type, subject_ref, acl, payload FROM events.outbox WHERE module = 'notes'
         ORDER BY occurred_at, id",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    let types: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        types,
        [
            "notes.space.created",
            "notes.space.created",
            "notes.space.member_added",
            "notes.space.created"
        ]
    );
    assert_eq!(
        rows[0].1,
        format!("notes_space:{}", open["id"].as_str().unwrap())
    );
    assert_eq!(rows[0].2["visibility"], "org");
    assert_eq!(
        rows[1].2,
        json!({"visibility": "restricted", "principals": [parse(&team["id"])], "data_class": null,
               "project_id": "01930000-0000-7000-8000-00000000de01"}),
        "the envelope carries the space's project (the first, while isolation is off)"
    );
    assert_eq!(rows[2].2["principals"], json!([parse(&team["id"])]));
    assert_eq!(
        rows[2].3,
        json!({"user_id": ANN.as_uuid(), "role": "commenter"})
    );
    // Ann's private space: only she can read its event.
    assert_eq!(rows[3].2["principals"], json!([ANN.as_uuid()]));
    let _ = (MAYA, TOM);
}

#[tokio::test]
async fn the_kill_switch_answers_503_with_the_detail_and_recovers() {
    let api = Api::new().await;
    let set = |on: bool| {
        let t = &api.t;
        async move {
            let value = json!({"all": on, "groups": [], "users": [], "percentage": 0});
            sqlx::query(
                "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
                 VALUES ('notes.enabled', $1, 1, $2, now())
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
                    version = settings.value.version + 1",
            )
            .bind(value)
            .bind(json!({"type": "user", "user_id": MAYA}))
            .execute(t.test.admin())
            .await
            .unwrap();
            t.app.platform.settings.load().await.unwrap();
        }
    };
    set(false).await;
    let reply = api
        .call(
            &api.tom,
            "GET",
            crate::api_notes::client::SPACES,
            crate::api_notes::client::SPACES,
            &[],
            None,
        )
        .await;
    assert_eq!(
        (reply.status, reply.code()),
        (503, "service_unavailable"),
        "{}",
        show(&reply)
    );
    assert_eq!(reply.body["detail"], "The notes module is turned off.");
    let create = api.create(&api.tom, "Nope", "restricted").await;
    assert_eq!(create.status, 503, "{}", show(&create));
    set(true).await;
    assert_eq!(api.list(&api.tom).await.len(), 1);
}
