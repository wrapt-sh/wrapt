//! Notes in search through the assembled app (plan D19, WK2a F3): a page created through the API,
//! edited through a flush and projected, is found by a word of its body, the hit names the
//! section, and a restricted space's page is invisible to a non-member.

use serde_json::Value;

use crate::api_notes::client::{Api, Block, Browser, show};
use crate::support::TOM;

const SEARCH: &str = "/api/v1/search";

async fn find(api: &Api, who: &Browser, query: &str) -> Value {
    let reply = api
        .call(
            who,
            "GET",
            SEARCH,
            &format!("{SEARCH}?q={query}&kinds=note"),
            &[],
            None,
        )
        .await;
    assert_eq!(reply.status, 200, "{}", show(&reply));
    reply.body
}

fn refs(body: &Value) -> Vec<String> {
    body["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| g["items"].as_array().cloned().unwrap_or_default())
        .map(|i| i["ref"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_created_and_edited_page_is_found_with_its_section() {
    let api = Api::new().await;
    let space = api.space("Product").await;
    let page = api
        .new_page(
            &api.tom,
            &space,
            "Roadmap",
            "# Pricing\n\nthe zebra strategy for plans",
        )
        .await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    let id = page.body["id"].as_str().unwrap().parse().unwrap();
    api.drain_events().await;
    // Title and body words both find the page; the hit points into the section.
    let by_title = find(&api, &api.ann, "roadmap").await;
    assert_eq!(refs(&by_title), vec![key.clone()], "{by_title}");
    let by_body = find(&api, &api.ann, "zebra").await;
    assert_eq!(refs(&by_body), vec![key.clone()], "{by_body}");
    let hit = &by_body["groups"][0]["items"][0];
    assert_eq!(hit["kind"], "note");
    assert_eq!(hit["title"], "Roadmap");

    // An edit through a flush, projected by the job: the new words and section are found.
    assert!(refs(&find(&api, &api.ann, "quokka").await).is_empty());
    // A word 33 KB into the page is past the main document's body: only a section part has it.
    api.flush_blocks(
        id,
        TOM,
        &[
            Block::paragraph("pf1", &"lorem ".repeat(5_500)),
            Block::heading("hq1", 1, "Marsupials"),
            Block::paragraph("pq1", "the quokka is a small macropod"),
        ],
    )
    .await;
    api.project().await;
    let found = find(&api, &api.ann, "quokka").await;
    assert_eq!(refs(&found), vec![key.clone()], "{found}");
    let hit = &found["groups"][0]["items"][0];
    assert!(
        hit["anchor"].as_str().unwrap().ends_with("#hq1"),
        "the section that holds the word: {}",
        hit["anchor"]
    );
    assert_eq!(hit["anchor_detail"]["block_id"], "hq1");

    // Trashing removes it from search.
    let trashed = api
        .call(
            &api.tom,
            "DELETE",
            "/api/v1/notes/{key}",
            &format!("/api/v1/notes/{key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(trashed.status, 204, "{}", show(&trashed));
    api.drain_events().await;
    assert!(refs(&find(&api, &api.ann, "quokka").await).is_empty());
}

#[tokio::test]
async fn a_restricted_spaces_page_is_invisible_to_a_non_member() {
    let api = Api::new().await;
    let team = api.create(&api.tom, "Team", "restricted").await;
    let team_id = team.body["id"].as_str().unwrap().to_owned();
    let page = api
        .new_page(&api.tom, &team_id, "Secret plan", "the hidden okapi budget")
        .await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    api.drain_events().await;
    let own = find(&api, &api.tom, "okapi").await;
    assert_eq!(refs(&own), vec![key.clone()], "{own}");
    for outsider in [&api.ann, &api.maya] {
        let body = find(&api, outsider, "okapi").await;
        assert!(refs(&body).is_empty(), "{body}");
        let by_title = find(&api, outsider, "secret").await;
        assert!(refs(&by_title).is_empty(), "{by_title}");
    }
    // Adding Ann to the space makes the page visible to her after the access change.
    let added = api
        .add_member(&api.tom, &team_id, crate::api_notes::client::ANN, "viewer")
        .await;
    assert_eq!(added.status, 201, "{}", show(&added));
    let ann_ids = api.principal_ids(&api.ann).await;
    assert!(ann_ids.iter().any(|id| id.to_string() == team_id));
    let now = find(&api, &api.ann, "okapi").await;
    assert_eq!(refs(&now), vec![key], "{now}");
}

#[tokio::test]
async fn moving_a_subtree_between_spaces_reindexes_every_descendant_under_the_new_space() {
    let api = Api::new().await;
    let from = api.space("Product").await;
    let to = api.space("Archive").await;
    let root = api
        .new_page(&api.tom, &from, "Root page", "root words")
        .await;
    let root_key = root.body["key"].as_str().unwrap().to_owned();
    let mut kids = Vec::new();
    for title in ["First child", "Second child"] {
        let reply = api
            .call(
                &api.tom,
                "POST",
                "/api/v1/notes",
                "/api/v1/notes",
                &[],
                Some(serde_json::json!({
                    "space_id": from, "title": title, "parent": root_key, "markdown": "kid words"
                })),
            )
            .await;
        assert_eq!(reply.status, 201, "{}", show(&reply));
        kids.push(reply.body["key"].as_str().unwrap().to_owned());
    }
    api.drain_events().await;
    let facet = |key: String| {
        let api = &api;
        async move {
            let rows: Vec<(String,)> = sqlx::query_as(
                "SELECT facets->>'space_id' FROM search.document WHERE ref = $1 AND part = 'main'",
            )
            .bind(key)
            .fetch_all(api.t.test.admin())
            .await
            .unwrap();
            rows.into_iter().map(|r| r.0).collect::<Vec<_>>()
        }
    };
    for key in std::iter::once(&root_key).chain(&kids) {
        assert_eq!(facet(key.clone()).await, vec![from.clone()]);
    }

    let moved = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/notes/{key}:move",
            &format!("/api/v1/notes/{root_key}:move"),
            &[],
            Some(serde_json::json!({"space_id": to, "parent": null})),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", show(&moved));
    api.drain_events().await;
    for key in std::iter::once(&root_key).chain(&kids) {
        assert_eq!(
            facet(key.clone()).await,
            vec![to.clone()],
            "{key} is still indexed under the old space"
        );
    }
}
