//! `changed_since` serves digests: readable live pages, newest first, bounded.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use jiff::SignedDuration;
use wrapt_core::Clock;
use wrapt_notes_api::{ChangedSince, NotePatch, NoteVisibility, NotesError};

use crate::support::{ADMIN, Fx};

const MAYA: u128 = 2;
const TOM: u128 = 3;

fn since(fx: &Fx, hours: i64, limit: u32) -> ChangedSince {
    ChangedSince {
        since: fx
            .clock
            .now()
            .as_jiff()
            .checked_sub(SignedDuration::from_hours(hours))
            .unwrap()
            .into(),
        limit,
    }
}

#[tokio::test]
async fn returns_only_readable_pages_newest_first() {
    let fx = Fx::new().await;
    let open = fx.workspace("Product").await;
    let team = fx.restricted(MAYA, "Team").await;
    let mut shared = Vec::new();
    for n in 0..3 {
        fx.clock.advance(SignedDuration::from_mins(1));
        shared.push(fx.note(MAYA, &open, &format!("Open {n}")).await.key);
    }
    fx.clock.advance(SignedDuration::from_mins(1));
    let secret = fx.note(MAYA, &team, "Secret").await;
    let maya = fx.cx_of(MAYA).await;
    let tom = fx.cx_of(TOM).await;
    let mine = fx
        .service
        .changed_since(&maya, since(&fx, 1, 50))
        .await
        .unwrap();
    assert_eq!(mine.len(), 4);
    assert_eq!(mine[0].key, secret.key);
    assert_eq!(mine[0].visibility, NoteVisibility::Restricted);
    let theirs = fx
        .service
        .changed_since(&tom, since(&fx, 1, 50))
        .await
        .unwrap();
    let got: Vec<_> = theirs.iter().map(|c| c.key.clone()).collect();
    shared.reverse();
    assert_eq!(got, shared);
    assert!(theirs.iter().all(|c| c.visibility == NoteVisibility::Org));
    assert_eq!(theirs[0].space_id, open.id);
}

#[tokio::test]
async fn bounds_the_result_and_the_window_and_excludes_trash() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let cx = fx.cx_of(ADMIN).await;
    let mut notes = Vec::new();
    for n in 0..4 {
        fx.clock.advance(SignedDuration::from_mins(10));
        notes.push(fx.note(ADMIN, &space, &format!("Page {n}")).await);
    }
    let two = fx
        .service
        .changed_since(&cx, since(&fx, 1, 2))
        .await
        .unwrap();
    assert_eq!(two.len(), 2);
    assert_eq!(two[0].key, notes[3].key);
    // An edit moves a page to the front.
    fx.clock.advance(SignedDuration::from_mins(10));
    fx.service
        .update(
            &cx,
            &notes[0].key,
            NotePatch {
                title: Some("Edited".to_owned()),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let fresh = fx
        .service
        .changed_since(&cx, since(&fx, 1, 10))
        .await
        .unwrap();
    assert_eq!(fresh[0].key, notes[0].key);
    assert_eq!(fresh[0].title, "Edited");
    // Pages older than the window are out.
    let narrow = ChangedSince {
        since: fresh[0].updated_at,
        limit: 10,
    };
    assert_eq!(
        fx.service.changed_since(&cx, narrow).await.unwrap().len(),
        1
    );
    // The trash is out.
    fx.service.trash(&cx, &notes[1].key).await.unwrap();
    let after = fx
        .service
        .changed_since(&cx, since(&fx, 1, 10))
        .await
        .unwrap();
    assert!(after.iter().all(|c| c.key != notes[1].key));
    assert_eq!(after.len(), 3);
}

#[tokio::test]
async fn rejects_a_limit_outside_one_to_two_hundred_and_obeys_the_kill_switch() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(ADMIN).await;
    for limit in [0, 201] {
        let error = fx
            .service
            .changed_since(&cx, since(&fx, 1, limit))
            .await
            .unwrap_err();
        assert!(matches!(error, NotesError::Invalid(_)), "{error:?}");
    }
    fx.gate(false).await;
    assert_eq!(
        fx.service
            .changed_since(&cx, since(&fx, 1, 10))
            .await
            .unwrap_err(),
        NotesError::Disabled
    );
}
