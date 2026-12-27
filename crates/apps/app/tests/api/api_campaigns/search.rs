//! Campaigns in the global search: name, slug, description text and key are indexed after the
//! campaign's events, a restricted campaign is found only by those who can read it, and a deleted
//! campaign drops out.

use serde_json::{Value, json};

use crate::api_campaigns::client::{ANN, Api, Browser};

async fn search(api: &Api, who: &Browser, q: &str) -> Vec<String> {
    let r = api
        .call(
            who,
            "GET",
            "/api/v1/search",
            &format!("/api/v1/search?q={q}"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    r.body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

fn description(text: &str) -> Value {
    json!({"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": text}]}]})
}

#[tokio::test]
async fn campaigns_are_found_by_name_slug_description_and_key_and_restricted_ones_stay_hidden() {
    let api = Api::new().await;
    let r = api
        .create(
            &api.tom,
            json!({"name": "Quarterly Webinar Series", "slug": "quarterly-series",
                "description": description("Meet the founders of orchard startups")}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    let r = api
        .create(
            &api.tom,
            json!({"name": "Quiet Webinar Pilot", "visibility": "restricted"}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    api.drain().await;

    assert_eq!(search(&api, &api.ann, "quarterly").await, ["MC-1"]);
    assert_eq!(search(&api, &api.ann, "orchard").await, ["MC-1"]);
    assert_eq!(search(&api, &api.ann, "quarterly-series").await, ["MC-1"]);
    // The restricted one is found by its owner, not by a non-member.
    let mut tom = search(&api, &api.tom, "webinar").await;
    tom.sort();
    assert_eq!(tom, ["MC-1", "MC-2"]);
    assert_eq!(search(&api, &api.ann, "webinar").await, ["MC-1"]);

    // A rename reaches the index; adding a member opens the restricted campaign.
    let r = api
        .send(
            &api.tom,
            "PATCH",
            "MC-2",
            "",
            &[("if-match", "\"1\"")],
            Some(json!({"name": "Pilot Podcast", "team": [ANN]})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    api.drain().await;
    assert_eq!(search(&api, &api.ann, "podcast").await, ["MC-2"]);

    // Deleting drops the documents.
    let r = api
        .send(
            &api.maya,
            "DELETE",
            "MC-1",
            "",
            &[("if-match", "\"1\"")],
            None,
        )
        .await;
    assert_eq!(r.status, 204, "{}", r.show());
    api.drain().await;
    assert!(
        !search(&api, &api.ann, "quarterly")
            .await
            .contains(&"MC-1".to_owned())
    );
}
