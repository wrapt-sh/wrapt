//! Content and export through the assembled app (plan D16, WK2a F1/F2): the `ETag` is the page's
//! version and moves with a published projection, `If-None-Match` answers `304` before an edit
//! and `200` after it, windows and cursors, problems, and the export document.

use serde_json::Value;

use crate::api_notes::client::{Api, Block, show};
use crate::support::{MAYA, TOM};

const CONTENT: &str = "/api/v1/notes/{key}/content";
const EXPORT: &str = "/api/v1/notes/{key}/export";

fn uri(key: &str, query: &str) -> String {
    format!("/api/v1/notes/{key}/content{query}")
}

#[tokio::test]
async fn the_etag_follows_the_projection_and_if_none_match_gets_304_until_an_edit() {
    let api = Api::new().await;
    let space = api.space("Product").await;
    let page = api
        .new_page(&api.tom, &space, "Plan", "# Plan\n\nText")
        .await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    let id = page.body["id"].as_str().unwrap().parse().unwrap();

    let first = api
        .call(&api.tom, "GET", CONTENT, &uri(&key, ""), &[], None)
        .await;
    assert_eq!(first.status, 200, "{}", show(&first));
    let etag = first.header("etag").to_owned();
    assert_eq!(etag, "\"1\"");
    assert_eq!(first.body["format"], "markdown");
    assert!(first.body["body"].as_str().unwrap().contains("# Plan"));
    assert_eq!(first.body["truncated"], false);
    assert_eq!(first.body["next_cursor"], Value::Null);
    assert_eq!(first.body["outline"][0]["text"], "Plan");

    let same = api
        .call(
            &api.tom,
            "GET",
            CONTENT,
            &uri(&key, ""),
            &[("if-none-match", etag.as_str())],
            None,
        )
        .await;
    assert_eq!(same.status, 304, "{}", show(&same));
    assert_eq!(same.header("etag"), etag);

    // An edit: not projected yet, so the tag still holds; after the job it does not.
    api.flush_blocks(id, TOM, &[Block::paragraph("b1", "Fresh words")])
        .await;
    let before = api
        .call(
            &api.tom,
            "GET",
            CONTENT,
            &uri(&key, ""),
            &[("if-none-match", etag.as_str())],
            None,
        )
        .await;
    assert_eq!(before.status, 304, "{}", show(&before));
    api.project().await;
    let after = api
        .call(
            &api.tom,
            "GET",
            CONTENT,
            &uri(&key, ""),
            &[("if-none-match", etag.as_str())],
            None,
        )
        .await;
    assert_eq!(after.status, 200, "{}", show(&after));
    assert_eq!(after.header("etag"), "\"2\"");
    assert!(after.body["body"].as_str().unwrap().contains("Fresh words"));
    // The page itself moved with it.
    let note = api
        .call(
            &api.tom,
            "GET",
            "/api/v1/notes/{key}",
            &format!("/api/v1/notes/{key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(note.header("etag"), "\"2\"");
}

#[tokio::test]
async fn query_problems_and_refusals_are_problem_documents() {
    let api = Api::new().await;
    let space = api.space("Product").await;
    let page = api.new_page(&api.tom, &space, "Plan", "Text").await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    // ProseMirror takes no cursor: 422.
    let json_cursor = api
        .call(
            &api.tom,
            "GET",
            CONTENT,
            &uri(&key, "?format=prosemirror&cursor=abc"),
            &[],
            None,
        )
        .await;
    assert_eq!(
        (json_cursor.status, json_cursor.code()),
        (422, "validation_failed"),
        "{}",
        show(&json_cursor)
    );
    // A cursor that does not decode: 409.
    let bad = api
        .call(
            &api.tom,
            "GET",
            CONTENT,
            &uri(&key, "?cursor=%21%21"),
            &[],
            None,
        )
        .await;
    assert_eq!(
        (bad.status, bad.code()),
        (409, "conflict"),
        "{}",
        show(&bad)
    );
    // Unknown parameters and formats: 400.
    for query in [
        "?nonsense=1",
        "?format=pdf",
        "?block_ids=maybe",
        "?min_version=x",
    ] {
        let reply = api
            .call(&api.tom, "GET", CONTENT, &uri(&key, query), &[], None)
            .await;
        assert_eq!(
            (reply.status, reply.code()),
            (400, "malformed_request"),
            "{query}: {}",
            show(&reply)
        );
    }
    // A section that does not exist: 422.
    let missing = api
        .call(
            &api.tom,
            "GET",
            CONTENT,
            &uri(&key, "?section=Nope"),
            &[],
            None,
        )
        .await;
    assert_eq!(missing.status, 422, "{}", show(&missing));
    // ProseMirror without a cursor is the whole document.
    let whole = api
        .call(
            &api.tom,
            "GET",
            CONTENT,
            &uri(&key, "?format=prosemirror"),
            &[],
            None,
        )
        .await;
    assert_eq!(whole.status, 200, "{}", show(&whole));
    assert_eq!(whole.body["body"]["type"], "doc");
    // A guest sees nothing of a workspace page.
    let guest = api
        .call(&api.gus, "GET", CONTENT, &uri(&key, ""), &[], None)
        .await;
    assert_eq!(guest.status, 404, "{}", show(&guest));
    let _ = MAYA;
}

#[tokio::test]
async fn windows_follow_next_cursor_over_http() {
    let api = Api::new().await;
    let space = api.space("Product").await;
    let mut body = String::new();
    for i in 0..200 {
        body.push_str(&format!(
            "Paragraph {i}: {}\n\n",
            "word é 日本 𝔛 ".repeat(40)
        ));
    }
    let page = api.new_page(&api.tom, &space, "Long", &body).await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    let mut out = String::new();
    let mut query = String::new();
    let mut windows = 0;
    loop {
        let reply = api
            .call(&api.tom, "GET", CONTENT, &uri(&key, &query), &[], None)
            .await;
        assert_eq!(reply.status, 200, "{}", show(&reply));
        out.push_str(reply.body["body"].as_str().unwrap());
        windows += 1;
        match reply.body["next_cursor"].as_str() {
            Some(cursor) => query = format!("?cursor={cursor}"),
            None => break,
        }
    }
    assert!(windows >= 3, "{windows}");
    assert!(out.contains("Paragraph 0:") && out.contains("Paragraph 199:"));
    assert_eq!(out.matches("Paragraph ").count(), 200);
}

#[tokio::test]
async fn export_is_a_markdown_attachment_with_front_matter() {
    let api = Api::new().await;
    let space = api.space("Product").await;
    let page = api
        .new_page(&api.tom, &space, "Roadmap", "# Roadmap\n\nBody")
        .await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    let reply = api
        .call(
            &api.tom,
            "GET",
            EXPORT,
            &format!("/api/v1/notes/{key}/export"),
            &[],
            None,
        )
        .await;
    assert_eq!(reply.status, 200, "{}", show(&reply));
    assert!(reply.header("content-type").starts_with("text/markdown"));
    assert_eq!(
        reply.header("content-disposition"),
        format!("attachment; filename=\"{key}.md\"")
    );
    assert_eq!(reply.header("etag"), "\"1\"");
    let text = reply.body.as_str().unwrap();
    assert!(text.starts_with(&format!(
        "---\nkey: {key}\ntitle: \"Roadmap\"\nspace: \"Product\"\n"
    )));
    assert!(text.contains("attached: []\n"), "{text}");
    assert!(text.ends_with("---\n\n# Roadmap\n\nBody\n"), "{text}");
    let gone = api
        .call(
            &api.gus,
            "GET",
            EXPORT,
            &format!("/api/v1/notes/{key}/export"),
            &[],
            None,
        )
        .await;
    assert_eq!(gone.status, 404, "{}", show(&gone));
}
