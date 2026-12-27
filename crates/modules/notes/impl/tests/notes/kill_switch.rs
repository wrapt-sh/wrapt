//! The kill switch for the Group F surface (plan D22, WK2a F5): reads of content and export
//! answer `Disabled`; projection, the sweep and housekeeping keep running; the search provider
//! keeps serving; turned on, all works.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_core::Ctx;
use wrapt_notes_api::{ContentFormat, ContentRequest, NotesError};

use crate::support::Fx;

const MAYA: u128 = 2;

#[tokio::test]
async fn content_and_export_are_off_but_derived_state_keeps_running() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    let cx = fx.cx_of(MAYA).await;
    let agent = fx.agent_cx(MAYA);
    fx.gate(false).await;
    for cx in [&cx, &agent] {
        assert_eq!(
            fx.service
                .read_content(cx, &page.key, ContentRequest::default())
                .await
                .unwrap_err(),
            NotesError::Disabled
        );
        assert_eq!(
            fx.service
                .content(cx, &page.key, ContentFormat::Prosemirror)
                .await
                .unwrap_err(),
            NotesError::Disabled
        );
        assert_eq!(
            fx.service.export(cx, &page.key).await.unwrap_err(),
            NotesError::Disabled
        );
        assert_eq!(
            fx.service.trash_list(cx).await.unwrap_err(),
            NotesError::Disabled
        );
        assert_eq!(
            fx.service.list_attached(cx, "N-1").await.unwrap_err(),
            NotesError::Disabled
        );
    }
    // A flush is projected while it is off, the sweep and housekeeping run, and the search
    // provider still serves the page.
    fx.flush(note, MAYA, "Written while off").await;
    let report = fx.drain().await;
    assert_eq!(report.completed, 1, "{report:?}");
    assert!(fx.projection(note).await.1.contains("Written while off"));
    let lost = fx.append_update(note, "Lost job").await;
    fx.write_update(note, MAYA, &lost, false).await;
    fx.clock.advance(jiff::SignedDuration::from_secs(30));
    let report = fx.run_housekeeping().await;
    assert_eq!(report.by_kind.get("notes.project"), Some(&1), "{report:?}");
    assert_eq!(
        report.by_kind.get("notes.housekeeping"),
        Some(&1),
        "{report:?}"
    );
    let system = Ctx::system("notes.tests.search", fx.clock.clone());
    let docs = wrapt_notes::search_provider(fx.test.db().clone())
        .documents(&system, note)
        .await
        .unwrap()
        .unwrap();
    assert!(docs.docs[0].body.contains("Lost job"));
    // On again: all works.
    fx.gate(true).await;
    let read = fx
        .service
        .read_content(&cx, &page.key, ContentRequest::default())
        .await
        .unwrap();
    assert!(
        read.content
            .body
            .as_str()
            .unwrap()
            .contains("Written while off")
    );
    assert!(fx.service.export(&cx, &page.key).await.is_ok());
}
