//! Shortcut overrides on Postgres (plan BD7c1 task A1): a person's own map, replaced as a whole,
//! shape-checked, never visible to anyone else, and exported and erased through C15.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use std::sync::Arc;
use wrapt_boards::{BoardsPrivacy, privacy_entry};
use wrapt_boards_api::{BoardShortcuts, BoardsError, MAX_SHORTCUTS};
use wrapt_privacy_api::{
    EraseAction, EraseMode, LegalHolds, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};

use crate::support::{Fx, GUEST, pcx, user};

const MAYA: u128 = 2;
const BOB: u128 = 3;

fn map(pairs: &[(&str, &str)]) -> BoardShortcuts {
    BoardShortcuts {
        bindings: pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    }
}

fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s.normalized()
}

async fn rows(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM boards.user_shortcut")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_person_starts_with_no_overrides() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    assert_eq!(
        fx.service.shortcuts(&cx).await.unwrap(),
        BoardShortcuts::default()
    );
}

#[tokio::test]
async fn overrides_round_trip_and_each_replace_is_whole() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let first = map(&[("select", "w"), ("undo", "mod+u")]);
    assert_eq!(
        fx.service
            .replace_shortcuts(&cx, first.clone())
            .await
            .unwrap(),
        first
    );
    assert_eq!(fx.service.shortcuts(&cx).await.unwrap(), first);
    let second = map(&[("hand", "g")]);
    fx.service
        .replace_shortcuts(&cx, second.clone())
        .await
        .unwrap();
    assert_eq!(fx.service.shortcuts(&cx).await.unwrap(), second);
    assert_eq!(rows(&fx).await, 1);
}

#[tokio::test]
async fn an_empty_map_resets_to_the_defaults_and_removes_the_row() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    fx.service
        .replace_shortcuts(&cx, map(&[("select", "w")]))
        .await
        .unwrap();
    fx.service
        .replace_shortcuts(&cx, BoardShortcuts::default())
        .await
        .unwrap();
    assert_eq!(
        fx.service.shortcuts(&cx).await.unwrap(),
        BoardShortcuts::default()
    );
    assert_eq!(rows(&fx).await, 0);
}

#[tokio::test]
async fn bad_chords_and_oversize_maps_are_refused_and_change_nothing() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let keep = map(&[("select", "w")]);
    fx.service
        .replace_shortcuts(&cx, keep.clone())
        .await
        .unwrap();
    let bad = fx
        .service
        .replace_shortcuts(&cx, map(&[("select", "mod+")]))
        .await
        .unwrap_err();
    assert!(matches!(bad, BoardsError::Invalid(ref e) if e[0].pointer == "/bindings/select"));
    let big = BoardShortcuts {
        bindings: (0..=MAX_SHORTCUTS)
            .map(|n| (format!("b{n}"), "v".to_owned()))
            .collect(),
    };
    let err = fx.service.replace_shortcuts(&cx, big).await.unwrap_err();
    assert!(matches!(err, BoardsError::Invalid(ref e) if e[0].code == "too_many"));
    assert_eq!(fx.service.shortcuts(&cx).await.unwrap(), keep);
}

#[tokio::test]
async fn people_never_see_each_others_overrides() {
    let fx = Fx::new().await;
    let (maya, bob) = (fx.cx_of(MAYA).await, fx.cx_of(BOB).await);
    fx.service
        .replace_shortcuts(&maya, map(&[("select", "w")]))
        .await
        .unwrap();
    assert_eq!(
        fx.service.shortcuts(&bob).await.unwrap(),
        BoardShortcuts::default()
    );
    fx.service
        .replace_shortcuts(&bob, map(&[("hand", "g")]))
        .await
        .unwrap();
    assert_eq!(
        fx.service.shortcuts(&maya).await.unwrap(),
        map(&[("select", "w")])
    );
}

#[tokio::test]
async fn agents_cannot_write_and_the_kill_switch_answers_disabled() {
    let fx = Fx::new().await;
    let agent = fx.agent_cx(MAYA);
    let err = fx
        .service
        .replace_shortcuts(&agent, map(&[("select", "w")]))
        .await
        .unwrap_err();
    assert!(matches!(err, BoardsError::Forbidden));
    fx.gate(false).await;
    let cx = fx.cx_of(MAYA).await;
    assert!(matches!(
        fx.service.shortcuts(&cx).await.unwrap_err(),
        BoardsError::Disabled
    ));
    assert!(matches!(
        fx.service
            .replace_shortcuts(&cx, BoardShortcuts::default())
            .await
            .unwrap_err(),
        BoardsError::Disabled
    ));
}

#[tokio::test]
async fn a_guest_keeps_their_own_overrides_too() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(GUEST).await;
    let own = map(&[("select", "w")]);
    fx.service
        .replace_shortcuts(&cx, own.clone())
        .await
        .unwrap();
    assert_eq!(fx.service.shortcuts(&cx).await.unwrap(), own);
}

#[tokio::test]
async fn privacy_exports_and_erases_the_persons_row_only() {
    let fx = Fx::new().await;
    let (maya, bob) = (fx.cx_of(MAYA).await, fx.cx_of(BOB).await);
    fx.service
        .replace_shortcuts(&maya, map(&[("select", "w")]))
        .await
        .unwrap();
    fx.service
        .replace_shortcuts(&bob, map(&[("hand", "g")]))
        .await
        .unwrap();
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let cx = pcx(&fx, LegalHolds::default());

    let found = handler.find(&cx, &subject(MAYA)).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "boards.user_shortcut" && f.count == 1)
    );

    let bundle = handler.export(&cx, &subject(MAYA)).await.unwrap();
    let section = bundle
        .sections
        .iter()
        .find(|s| s.store == "boards.user_shortcut")
        .expect("a shortcut section");
    assert_eq!(section.rows.len(), 1);
    assert_eq!(section.rows[0].data["bindings"]["select"], "w");
    assert!(section.rows[0].data["bindings"].get("hand").is_none());

    // Pseudonymize keeps the id-keyed row; delete removes it.
    let report = handler
        .erase(&cx, &subject(MAYA), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        report
            .entries
            .iter()
            .filter(|e| e.store == "boards.user_shortcut")
            .count(),
        0
    );
    assert_eq!(rows(&fx).await, 2);
    let report = handler
        .erase(&cx, &subject(MAYA), EraseMode::Delete)
        .await
        .unwrap();
    let deleted = report
        .entries
        .iter()
        .find(|e| e.store == "boards.user_shortcut" && e.action == EraseAction::Deleted)
        .map_or(0, |e| e.count);
    assert_eq!(deleted, 1);
    assert_eq!(rows(&fx).await, 1);
    assert_eq!(
        fx.service.shortcuts(&maya).await.unwrap(),
        BoardShortcuts::default()
    );
    assert_eq!(
        fx.service.shortcuts(&bob).await.unwrap(),
        map(&[("hand", "g")])
    );
}

#[tokio::test]
async fn the_registry_names_both_new_tables() {
    let fx = Fx::new().await;
    let entry = privacy_entry(Arc::new(BoardsPrivacy::new(fx.deps.clone())));
    let stores: Vec<&str> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter().copied())
        .chain(entry.not_personal.iter().copied())
        .collect();
    assert!(stores.contains(&"boards.user_shortcut"));
    assert!(stores.contains(&"boards.viewer_sample"));
}
