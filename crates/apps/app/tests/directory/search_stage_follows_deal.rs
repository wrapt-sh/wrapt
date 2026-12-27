//! A company's search result names the stage of its first open deal, so it changes when that
//! deal moves. The deal's events name the deal as their subject, and the indexer routes an event
//! by its subject's prefix, so the company's document has to be re-indexed through the deal's
//! events too (the app's board moves a deal with `move_deal`; a deal's close and reopen change
//! the first open deal as well). Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::Value;
use wrapt_crm_api::{CloseDeal, CloseOutcome, MoveDeal, NextActionsOnClose};

use super::search_results_equivalent::World;
use crate::support::MAYA;

/// The subtitle the administrator's search shows for `key` among the hits for "zephyr".
async fn subtitle_of(w: &World, key: &str) -> String {
    let hits = w.admin_hits("zephyr").await;
    let hit = hits
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["ref"] == key)
        .unwrap_or_else(|| panic!("{key} is not found: {hits}"));
    match &hit["subtitle"] {
        Value::String(s) => s.clone(),
        other => panic!("{key} has no subtitle: {other}"),
    }
}

#[tokio::test]
async fn a_company_shows_the_stage_of_its_deal_after_the_deal_moves() {
    let w = World::new().await;
    let cx = crate::support::session_cx(&w.t, MAYA, wrapt_core::principal::Role::Admin, 60);
    let crm = wrapt_app::modules::crm::service(&w.t.app.platform);
    assert!(
        subtitle_of(&w, "C-1").await.contains("Inbound"),
        "the world starts at the first stage"
    );

    crm.move_deal(
        &cx,
        "D-1",
        MoveDeal {
            stage: Some("demo".to_owned()),
            ..MoveDeal::default()
        },
        None,
    )
    .await
    .unwrap();
    w.drain().await;
    let subtitle = subtitle_of(&w, "C-1").await;
    assert!(subtitle.contains("Demo"), "{subtitle}");
    assert!(!subtitle.contains("Inbound"), "{subtitle}");
}

#[tokio::test]
async fn a_company_loses_its_stage_when_its_only_open_deal_closes() {
    let w = World::new().await;
    let cx = crate::support::session_cx(&w.t, MAYA, wrapt_core::principal::Role::Admin, 60);
    let crm = wrapt_app::modules::crm::service(&w.t.app.platform);
    assert!(subtitle_of(&w, "C-1").await.contains("Inbound"));

    crm.close_deal(
        &cx,
        "D-1",
        CloseDeal {
            outcome: CloseOutcome::Lost,
            reason: None,
            next_actions: NextActionsOnClose::Keep,
        },
        None,
    )
    .await
    .unwrap();
    w.drain().await;
    let subtitle = subtitle_of(&w, "C-1").await;
    assert!(!subtitle.contains("Inbound"), "{subtitle}");
}
