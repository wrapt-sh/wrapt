//! Meetings in `GET /api/v1/search` through the composed app (CC2a G5.4, plan D16):
//! a phrase said in a call is found with an anchor by a member, not by a non-participant of a
//! private meeting; a title change moves the index; a skip leaves no hits. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::meetings_world;
use crate::support;

use meetings_world::{World, settle, world};
use serde_json::{Value, json};
use support::integrations::Session;

/// What `GET /search` finds for `q` among meetings, as `(ref, anchor, title)`.
async fn find(w: &World, who: &Session, q: &str) -> Vec<(String, Option<String>, String)> {
    let uri = format!("/api/v1/search?q={}&kinds=meeting", q.replace(' ', "%20"));
    let (status, _, body) = w.api.call(Some(who), "GET", &uri, None).await;
    assert_eq!(status, 200, "{body}");
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| {
            (
                h["ref"].as_str().unwrap().to_owned(),
                h["anchor"].as_str().map(str::to_owned),
                h["title"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn has(hits: &[(String, Option<String>, String)], key: &str) -> bool {
    hits.iter().any(|h| h.0 == key)
}

const PHRASE: &str = "numbers look better";

#[tokio::test]
async fn a_phrase_said_in_the_call_is_found_with_an_anchor_by_a_member() {
    let w = world().await;
    let hits = find(&w, &w.ben, PHRASE).await;
    let hit = hits.iter().find(|h| h.0 == w.key).expect("the meeting");
    let anchor = hit.1.as_deref().expect("an anchor");
    assert!(
        anchor.starts_with(&format!("{}@00:00:", w.key)),
        "the anchor points into the transcript: {anchor}"
    );
    // The admin is not a participant of a standard meeting, and it is org-wide.
    assert!(has(&find(&w, &w.maya, PHRASE).await, &w.key));
    // The same call is found by its title and by a decision.
    assert!(has(&find(&w, &w.ben, "Weekly").await, &w.key));
    assert!(has(&find(&w, &w.ben, "better numbers").await, &w.key));
}

#[tokio::test]
async fn a_non_participant_does_not_find_a_private_meeting_and_a_holder_of_the_class_does() {
    let w = world().await;
    assert!(has(&find(&w, &w.maya, PHRASE).await, &w.key));
    w.make_private().await;
    // Nobody without the class: not the admin, not a participant, not even the owner.
    for (who, name) in [
        (&w.maya, "a non-participant admin"),
        (&w.ben, "a participant without the class"),
        (&w.ada, "the owner without the class"),
    ] {
        assert!(
            !has(&find(&w, who, PHRASE).await, &w.key),
            "{name} must not find the private meeting"
        );
        assert!(!has(&find(&w, who, "Weekly").await, &w.key), "{name}");
    }
    // A participant who holds the class finds it again; the admin still does not (not listed).
    w.grant_private(support::TOM).await;
    assert!(has(&find(&w, &w.ben, PHRASE).await, &w.key));
    w.grant_private(support::MAYA).await;
    assert!(
        !has(&find(&w, &w.maya, PHRASE).await, &w.key),
        "the class alone does not list an admin who is not a participant"
    );
}

async fn rename(w: &World, title: &str) {
    let (status, body, _) = w
        .api
        .call_with(
            Some(&w.ben),
            "PATCH",
            &format!("/api/v1/meetings/{}", w.key),
            Some(&json!({"title": title})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    settle(&w.api).await;
}

#[tokio::test]
async fn after_a_title_change_the_old_term_no_longer_finds_the_meeting_and_the_new_one_does() {
    let w = world().await;
    // Words that occur nowhere else in the imported calls, so only the title can match them.
    rename(&w, "Zeppelin planning").await;
    let first = find(&w, &w.ben, "Zeppelin").await;
    assert_eq!(
        first.iter().find(|h| h.0 == w.key).expect("the title").2,
        "Zeppelin planning"
    );
    rename(&w, "Quokka review").await;
    let old = find(&w, &w.ben, "Zeppelin").await;
    assert!(!has(&old, &w.key), "the old title still finds it: {old:?}");
    let new = find(&w, &w.ben, "Quokka").await;
    assert_eq!(
        new.iter().find(|h| h.0 == w.key).expect("the new title").2,
        "Quokka review"
    );
    // The transcript is still found.
    assert!(has(&find(&w, &w.ben, PHRASE).await, &w.key));
}

#[tokio::test]
async fn after_a_skip_the_meeting_has_no_hits() {
    let w = world().await;
    assert!(has(&find(&w, &w.ben, PHRASE).await, &w.key));
    let (status, body, _) = w
        .api
        .call_with(
            Some(&w.ada),
            "POST",
            &format!("/api/v1/meetings/{}:skip", w.key),
            Some(&json!({"reason": "objection"})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    settle(&w.api).await;
    for q in [PHRASE, "Weekly", "better numbers"] {
        let hits: Value = json!(find(&w, &w.ben, q).await);
        assert!(
            !hits
                .as_array()
                .unwrap()
                .iter()
                .any(|h| h[0] == w.key.as_str()),
            "{q}: {hits}"
        );
    }
}
