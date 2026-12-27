//! Files on pages through the real files API (plan D21, WK2a F5): the page's space decides who
//! may register an upload; a viewer, a stranger and a module that is off are refused.

use serde_json::{Value, json};

use crate::api_notes::client::{ANN, Api, show};
use crate::support::TOM;

async fn upload(
    api: &Api,
    who: &crate::api_notes::client::Browser,
    owner: &str,
    size: u64,
) -> crate::api_notes::client::Reply {
    api.call(
        who,
        "POST",
        "/api/v1/files/uploads",
        "/api/v1/files/uploads",
        &[],
        Some(json!({
            "filename": "fictional.png",
            "content_type": "image/png",
            "size": size,
            "purpose": "attachment",
            "owner_ref": owner,
        })),
    )
    .await
}

#[tokio::test]
async fn editors_register_uploads_viewers_and_strangers_do_not_and_the_switch_blocks_all() {
    let api = Api::with_files().await;
    let team = api.create(&api.tom, "Team", "restricted").await;
    let team_id = team.body["id"].as_str().unwrap().to_owned();
    let viewer = api.add_member(&api.tom, &team_id, ANN, "viewer").await;
    assert_eq!(viewer.status, 201, "{}", show(&viewer));
    let page = api.new_page(&api.tom, &team_id, "Plan", "Text").await;
    let key = page.body["key"].as_str().unwrap().to_owned();

    // The owner and editor registers an upload.
    let ok = upload(&api, &api.tom, &key, 64).await;
    assert_eq!(ok.status, 201, "{}", show(&ok));
    // A viewer reads the page but may not add files; a stranger cannot see it.
    let viewer = upload(&api, &api.ann, &key, 64).await;
    assert_eq!(
        (viewer.status, viewer.code()),
        (403, "forbidden"),
        "{}",
        show(&viewer)
    );
    let stranger = upload(&api, &api.maya, &key, 64).await;
    assert_eq!(stranger.status, 404, "{}", show(&stranger));
    // Over 100 MB: the size is pointed at.
    let big = upload(&api, &api.tom, &key, 100 * 1024 * 1024 + 1).await;
    assert_eq!(big.status, 422, "{}", show(&big));
    let pointer: Value = big.body["errors"][0]["pointer"].clone();
    assert_eq!(pointer, "/size", "{}", show(&big));
    // The module off: nothing.
    api.gate(false).await;
    let off = upload(&api, &api.tom, &key, 64).await;
    assert_eq!(off.status, 403, "{}", show(&off));
    api.gate(true).await;
    let again = upload(&api, &api.tom, &key, 64).await;
    assert_eq!(again.status, 201, "{}", show(&again));
    let _ = TOM;
}
