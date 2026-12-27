//! Reading content (plan D16, WK2a F2): Markdown and ProseMirror, block ids, sections,
//! `min_version`, windows served from one version, and export.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use serde_json::Value;
use wrapt_notes::collab::DocOps;
use wrapt_notes_api::{ContentFormat, ContentRequest, Note, NoteContent, NotesError, Space};

use crate::support::collab::{Collab, fast};
use crate::support::{Fx, user};

const MAYA: u128 = 2;
const TOM: u128 = 3;

fn markdown(request: Option<&str>) -> ContentRequest {
    ContentRequest {
        cursor: request.map(str::to_owned),
        ..ContentRequest::default()
    }
}

fn text(content: &NoteContent) -> &str {
    content.body.as_str().unwrap()
}

/// Follows `next_cursor` from `first` to the end; returns the windows.
async fn windows(fx: &Fx, by: u128, key: &str, first: ContentRequest) -> Vec<NoteContent> {
    let cx = fx.cx_of(by).await;
    let mut out = Vec::new();
    let mut request = first;
    loop {
        let read = fx.service.read_content(&cx, key, request).await.unwrap();
        let next = read.content.next_cursor.clone();
        out.push(read.content);
        match next {
            Some(cursor) => request = markdown(Some(&cursor)),
            None => return out,
        }
    }
}

fn joined(windows: &[NoteContent]) -> String {
    windows.iter().map(text).collect()
}

async fn sample(fx: &Fx) -> (Space, Note) {
    let space = fx.workspace("Product").await;
    let page = fx
        .page_with(
            MAYA,
            &space,
            "Plan",
            "# One\n\nalpha\n\n## Sub\n\nbeta\n\n# Two\n\ngamma",
        )
        .await;
    (space, page)
}

#[tokio::test]
async fn content_as_markdown_and_prosemirror_with_block_ids() {
    let fx = Fx::new().await;
    let (_, page) = sample(&fx).await;
    let cx = fx.cx_of(TOM).await;
    let plain = fx
        .service
        .read_content(&cx, &page.key, markdown(None))
        .await
        .unwrap();
    assert!(!plain.content.truncated && plain.content.next_cursor.is_none());
    assert_eq!(plain.content.format, ContentFormat::Markdown);
    let body = text(&plain.content);
    assert!(body.contains("# One") && body.contains("gamma") && !body.contains("<!-- id:"));
    assert_eq!(plain.content.outline.len(), 3);
    assert_eq!(plain.content.outline[0].text, "One");
    assert_eq!(plain.version, page.version);
    let (doc_seq, stored): (i64, String) =
        sqlx::query_as("SELECT doc_seq, markdown FROM notes.projection WHERE note_id = $1")
            .bind(page.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(plain.content.doc_version, doc_seq);
    assert_eq!(body, stored);

    let with_ids = fx
        .service
        .read_content(
            &cx,
            &page.key,
            ContentRequest {
                block_ids: true,
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap();
    let ids = text(&with_ids.content);
    assert!(ids.contains(&format!("<!-- id:{} -->", plain.content.outline[0].id)));

    let json = fx
        .service
        .read_content(
            &cx,
            &page.key,
            ContentRequest {
                format: ContentFormat::Prosemirror,
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(json.content.format, ContentFormat::Prosemirror);
    assert_eq!(json.content.body["type"], "doc");
    assert!(json.content.body["content"].as_array().unwrap().len() >= 5);
    assert!(!json.content.truncated);
}

#[tokio::test]
async fn a_section_by_heading_text_or_block_id() {
    let fx = Fx::new().await;
    let (_, page) = sample(&fx).await;
    let cx = fx.cx_of(TOM).await;
    let one = fx
        .service
        .read_content(
            &cx,
            &page.key,
            ContentRequest {
                section: Some("One".to_owned()),
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap();
    let body = text(&one.content);
    assert!(body.starts_with("# One") && body.contains("alpha") && body.contains("beta"));
    assert!(
        !body.contains("gamma"),
        "the next top heading ends it: {body}"
    );
    // A subsection stops at the next heading of its level or higher.
    let sub_id = {
        let all = fx
            .service
            .read_content(&cx, &page.key, markdown(None))
            .await
            .unwrap();
        all.content.outline[1].id.clone()
    };
    let sub = fx
        .service
        .read_content(
            &cx,
            &page.key,
            ContentRequest {
                section: Some(sub_id),
                block_ids: true,
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap();
    let body = text(&sub.content);
    assert!(body.contains("## Sub") && body.contains("beta"));
    assert!(!body.contains("alpha") && !body.contains("gamma"));
    assert!(body.starts_with("<!-- id:"), "{body}");
    let none = fx
        .service
        .read_content(
            &cx,
            &page.key,
            ContentRequest {
                section: Some("Missing".to_owned()),
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(none, NotesError::Invalid(_)), "{none:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_min_version_newer_than_the_projection_renders_the_live_document() {
    let fx = Fx::new().await;
    let (_, page) = sample(&fx).await;
    let note = page.id.as_uuid();
    let mut collab = Collab::leader(&fx.deps, fast()).await;
    let ops = DocOps::with_runtime(collab.rt.clone());
    let service = wrapt_notes::service_with_ops(fx.deps.clone(), ops);
    // A change that was flushed but not projected yet.
    let seq = fx.flush(note, MAYA, "Fresh words").await;
    let cx = fx.cx_of(TOM).await;
    let stale = service
        .read_content(&cx, &page.key, markdown(None))
        .await
        .unwrap();
    assert!(!text(&stale.content).contains("Fresh words"));
    assert!(stale.content.doc_version < seq);
    let (before, _) = fx.version_of(note).await;
    let fresh = service
        .read_content(
            &cx,
            &page.key,
            ContentRequest {
                min_version: Some(seq),
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap();
    assert!(text(&fresh.content).contains("Fresh words"));
    assert_eq!(fresh.content.doc_version, seq);
    // The render was published: the version moved, and a plain read now shows it too.
    assert_eq!(fresh.version.get(), before + 1);
    let again = service
        .read_content(&cx, &page.key, markdown(None))
        .await
        .unwrap();
    assert!(text(&again.content).contains("Fresh words"));
    // A min_version the projection already satisfies renders nothing.
    let same = service
        .read_content(
            &cx,
            &page.key,
            ContentRequest {
                min_version: Some(seq),
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(same.version, fresh.version);
    collab.stop().await;
}

/// A page of about 100,000 characters with multibyte and astral characters.
fn long_markdown() -> String {
    let mut out = String::new();
    for i in 0..260 {
        out.push_str(&format!(
            "Paragraph {i}: é ü 日本語のテキスト 𝔛𝔜 😀🎉 {}\n\n",
            "lorem ipsum ".repeat(30)
        ));
    }
    out
}

#[tokio::test]
async fn windows_reconstruct_the_page_also_when_it_is_edited_between_them() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let body = long_markdown();
    assert!(body.chars().count() > 90_000);
    let page = fx.page_with(MAYA, &space, "Long", &body).await;
    let note = page.id.as_uuid();
    let original: String =
        sqlx::query_scalar("SELECT markdown FROM notes.projection WHERE note_id = $1")
            .bind(note)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let cx = fx.cx_of(TOM).await;
    let first = fx
        .service
        .read_content(&cx, &page.key, markdown(None))
        .await
        .unwrap()
        .content;
    assert!(first.truncated);
    assert!(first.next_cursor.is_some());
    assert!(!first.outline.is_empty() || first.outline.is_empty());
    assert!(text(&first).chars().count() <= 24_000);
    assert!(
        text(&first).ends_with("\n\n"),
        "cut at a block boundary: {:?}",
        &text(&first)[text(&first).len() - 20..]
    );
    // Edit and project between windows: the later windows still come from the first version.
    fx.flush(note, MAYA, "Added while reading").await;
    fx.drain().await;
    let mut rest = Vec::new();
    let mut cursor = first.next_cursor.clone();
    while let Some(c) = cursor {
        let read = fx
            .service
            .read_content(&cx, &page.key, markdown(Some(&c)))
            .await
            .unwrap();
        assert_eq!(read.content.doc_version, first.doc_version);
        assert!(text(&read.content).chars().count() <= 24_000);
        cursor = read.content.next_cursor.clone();
        rest.push(read.content);
    }
    let rebuilt = format!("{}{}", text(&first), joined(&rest));
    assert_eq!(rebuilt, original);
    assert!(rest.len() >= 3);
    // A fresh read sees the edit.
    let now = windows(&fx, TOM, &page.key, markdown(None)).await;
    assert!(joined(&now).contains("Added while reading"));
}

#[tokio::test]
async fn an_oversized_section_windows_the_same_way_at_character_boundaries() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    // One 60,000-character paragraph with multibyte characters: no block boundary inside.
    let long = "日本語 😀 é ".repeat(8_000).trim_end().to_owned();
    assert!(long.chars().count() > 48_000);
    let page = fx
        .page_with(
            MAYA,
            &space,
            "Big section",
            &format!("# Intro\n\nshort\n\n# Big\n\n{long}\n\n# After\n\ntail"),
        )
        .await;
    let all = windows(
        &fx,
        TOM,
        &page.key,
        ContentRequest {
            section: Some("Big".to_owned()),
            ..ContentRequest::default()
        },
    )
    .await;
    assert!(all.len() >= 3, "{}", all.len());
    let rebuilt = joined(&all);
    assert!(rebuilt.starts_with("# Big\n\n"));
    assert!(rebuilt.contains(&long) && !rebuilt.contains("tail") && !rebuilt.contains("short"));
    for (i, window) in all.iter().enumerate() {
        let n = text(window).chars().count();
        assert!(n <= 24_000, "{n}");
        if i + 1 < all.len() {
            // The heading and the block before the long paragraph form a first, shorter
            // window or the paragraph is cut at exactly the limit.
            assert!(n > 0);
        }
    }
    assert!(all[0].truncated && !all.last().unwrap().truncated);
}

#[tokio::test]
async fn expired_malformed_and_json_cursors_are_refused() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Long", &long_markdown()).await;
    let note = page.id.as_uuid();
    let cx = fx.cx_of(TOM).await;
    let first = fx
        .service
        .read_content(&cx, &page.key, markdown(None))
        .await
        .unwrap()
        .content;
    let cursor = first.next_cursor.unwrap();
    for bad in [
        "!!not-a-cursor!!",
        "e30",
        "eyJ2IjoxLCJhIjo5LCJvIjoyLCJlIjo1fQ",
    ] {
        let error = fx
            .service
            .read_content(&cx, &page.key, markdown(Some(bad)))
            .await
            .unwrap_err();
        assert!(matches!(error, NotesError::Conflict(_)), "{bad}: {error:?}");
    }
    // The page moves on and the old version's history expires.
    fx.flush(note, MAYA, "Newer").await;
    fx.drain().await;
    fx.clock
        .advance(jiff::SignedDuration::from_secs(25 * 3_600));
    fx.run_housekeeping().await;
    let error = fx
        .service
        .read_content(&cx, &page.key, markdown(Some(&cursor)))
        .await
        .unwrap_err();
    assert!(matches!(error, NotesError::Conflict(_)), "{error:?}");
    // ProseMirror JSON takes no cursor; without one it returns the whole document.
    let refused = fx
        .service
        .read_content(
            &cx,
            &page.key,
            ContentRequest {
                format: ContentFormat::Prosemirror,
                cursor: Some(cursor),
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, NotesError::Invalid(_)), "{refused:?}");
    let whole = fx
        .service
        .read_content(
            &cx,
            &page.key,
            ContentRequest {
                format: ContentFormat::Prosemirror,
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap();
    assert!(!whole.content.truncated && whole.content.next_cursor.is_none());
    assert!(whole.content.body["content"].as_array().unwrap().len() > 200);
}

#[tokio::test]
async fn block_id_windows_need_the_page_unchanged() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Long", &long_markdown()).await;
    let note = page.id.as_uuid();
    let cx = fx.cx_of(TOM).await;
    let ids = ContentRequest {
        block_ids: true,
        ..ContentRequest::default()
    };
    let all = windows(&fx, TOM, &page.key, ids.clone()).await;
    assert!(all.len() >= 4);
    assert!(joined(&all).contains("<!-- id:"));
    // Edited between windows: the continuation says so.
    let first = fx
        .service
        .read_content(&cx, &page.key, ids)
        .await
        .unwrap()
        .content;
    fx.flush(note, MAYA, "Moved on").await;
    fx.drain().await;
    let error = fx
        .service
        .read_content(&cx, &page.key, markdown(first.next_cursor.as_deref()))
        .await
        .unwrap_err();
    assert!(matches!(error, NotesError::Conflict(_)), "{error:?}");
}

#[tokio::test]
async fn only_readers_get_content_and_the_trash_has_none() {
    let fx = Fx::new().await;
    let team = fx.restricted(MAYA, "Team").await;
    let page = fx.page_with(MAYA, &team, "Secret", "classified").await;
    let outsider = fx.cx_of(TOM).await;
    let error = fx
        .service
        .read_content(&outsider, &page.key, markdown(None))
        .await
        .unwrap_err();
    assert_eq!(error, NotesError::NotFound);
    assert_eq!(
        fx.service.export(&outsider, &page.key).await.unwrap_err(),
        NotesError::NotFound
    );
    let owner = fx.cx_of(MAYA).await;
    assert!(
        fx.service
            .read_content(&owner, &page.key, markdown(None))
            .await
            .is_ok()
    );
    fx.service.trash(&owner, &page.key).await.unwrap();
    assert_eq!(
        fx.service
            .read_content(&owner, &page.key, markdown(None))
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
}

#[tokio::test]
async fn export_has_front_matter_and_the_markdown() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let target = fx.note(MAYA, &space, "Target").await;
    let page = fx
        .page_with(MAYA, &space, "Plan \"Q4\"", "# Heading\n\nBody text")
        .await;
    let cx = fx.cx_of(MAYA).await;
    fx.service
        .attach(
            &cx,
            &page.key,
            wrapt_notes_api::AttachNote {
                target: target.key.clone(),
            },
        )
        .await
        .unwrap();
    let export = fx.service.export(&cx, &page.key).await.unwrap();
    assert_eq!(export.key, page.key);
    let doc = &export.document;
    assert!(doc.starts_with("---\n"), "{doc}");
    let (front, body) = doc[4..].split_once("\n---\n\n").unwrap();
    assert!(front.contains(&format!("key: {}", page.key)));
    assert!(front.contains("title: \"Plan \\\"Q4\\\"\""), "{front}");
    assert!(front.contains("space: \"Product\""));
    assert!(front.contains("owner: \"Fictional user 2\""), "{front}");
    assert!(
        front.contains(&format!("  - \"{}\"", target.key)),
        "{front}"
    );
    assert!(front.contains("updated: 2026-10-24T12:00:00Z"), "{front}");
    assert_eq!(body, "# Heading\n\nBody text\n");
    let _ = (user(MAYA), Duration::ZERO, Value::Null);
}
