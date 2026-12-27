//! Notes' search provider (plan D19, WK2a F3): the main document and the section parts, the ACL
//! from the row, trashed pages, paging, and the limits of SV1.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_notes_api::{ContentRequest, Note};
use wrapt_search_api::{Anchor, EntityDocs, Part, SearchDoc, SearchProvider, Visibility};

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const TOM: u128 = 3;

fn provider(fx: &Fx) -> std::sync::Arc<dyn SearchProvider> {
    wrapt_notes::search_provider(fx.test.db().clone())
}

fn cx(fx: &Fx) -> Ctx {
    Ctx::system("notes.tests.search", fx.clock.clone())
}

async fn docs(fx: &Fx, note: &Note) -> Option<EntityDocs> {
    provider(fx)
        .documents(&cx(fx), note.id.as_uuid())
        .await
        .unwrap()
}

fn parts(docs: &EntityDocs) -> Vec<&SearchDoc> {
    docs.docs.iter().filter(|d| d.part == Part::Block).collect()
}

#[tokio::test]
async fn a_page_is_a_main_document_and_one_block_part_for_each_section() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx
        .page_with(
            MAYA,
            &space,
            "Plan",
            "Intro words\n\n# Alpha\n\nfirst words\n\n# Beta\n\nsecond words",
        )
        .await;
    let found = docs(&fx, &page).await.unwrap();
    assert_eq!(found.kind, "note");
    assert_eq!(found.reference.to_string(), page.key);
    assert_eq!(found.source_version, 1);
    let main = &found.docs[0];
    assert_eq!(main.part, Part::Main);
    assert_eq!(main.title, "Plan");
    assert!(main.body.contains("Intro words") && main.body.contains("second words"));
    assert_eq!(main.keywords, vec![page.key.clone()]);
    assert_eq!(main.facets["space_id"], json!(space.id.as_uuid()));
    assert_eq!(main.facets["space_kind"], "workspace");
    assert_eq!(main.facets["created_by_agent"], false);
    assert_eq!(main.affinity, vec![user(MAYA).as_uuid()]);
    assert_eq!(main.acl.visibility, Visibility::Org);

    let blocks = parts(&found);
    assert_eq!(blocks.len(), 3, "the lead-in and two sections");
    assert_eq!(
        blocks[0].title, "Plan",
        "before the first heading: the page title"
    );
    assert_eq!(blocks[1].title, "Alpha");
    assert_eq!(blocks[2].title, "Beta");
    assert!(blocks[1].body.contains("first words") && !blocks[1].body.contains("second"));
    // The anchors are block ids that exist in the page.
    let cx_tom = fx.cx_of(TOM).await;
    let markdown = fx
        .service
        .read_content(
            &cx_tom,
            &page.key,
            ContentRequest {
                block_ids: true,
                ..ContentRequest::default()
            },
        )
        .await
        .unwrap();
    let text = markdown.content.body.as_str().unwrap().to_owned();
    for block in &blocks {
        let Some(Anchor::Block { block_id }) = &block.anchor else {
            panic!("a block part is anchored: {block:?}");
        };
        assert!(
            text.contains(&format!("<!-- id:{block_id} -->")),
            "{block_id}"
        );
    }
    // Every section starts at its heading's id.
    let heading_ids: Vec<String> = markdown
        .content
        .outline
        .iter()
        .map(|o| o.id.clone())
        .collect();
    assert_eq!(
        blocks[1].anchor,
        Some(Anchor::Block {
            block_id: heading_ids[0].clone()
        })
    );
    assert_eq!(
        blocks[2].anchor,
        Some(Anchor::Block {
            block_id: heading_ids[1].clone()
        })
    );
}

#[tokio::test]
async fn the_acl_comes_from_the_row_and_trashed_pages_have_no_documents() {
    let fx = Fx::new().await;
    let team = fx.restricted(MAYA, "Team").await;
    let secret = fx
        .page_with(MAYA, &team, "Secret", "classified words")
        .await;
    let found = docs(&fx, &secret).await.unwrap();
    for doc in &found.docs {
        assert_eq!(doc.acl.visibility, Visibility::Restricted);
        assert_eq!(doc.acl.principals, vec![team.id.as_uuid()]);
    }
    assert_eq!(found.docs[0].facets["space_kind"], "restricted");
    // Moving it to a workspace space changes the ACL of the next rendering.
    let open = fx.workspace("Open").await;
    fx.move_to(MAYA, &secret, crate::support::pages::to_space(&open, true))
        .await
        .unwrap();
    let moved = docs(&fx, &secret).await.unwrap();
    assert_eq!(moved.docs[0].acl.visibility, Visibility::Org);
    assert!(moved.source_version > found.source_version);
    // Trash: nothing; restore: documents again; a purged or unknown id: nothing.
    let cx_maya = fx.cx_of(MAYA).await;
    fx.service.trash(&cx_maya, &secret.key).await.unwrap();
    assert!(docs(&fx, &secret).await.is_none());
    fx.service.restore(&cx_maya, &secret.key).await.unwrap();
    assert!(docs(&fx, &secret).await.is_some());
    let gone = provider(&fx)
        .documents(&cx(&fx), uuid::Uuid::now_v7())
        .await
        .unwrap();
    assert!(gone.is_none());
}

#[tokio::test]
async fn a_trash_or_restore_event_also_names_the_pages_below_its_subject() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let root = fx.note(MAYA, &space, "Root").await;
    let child = fx.child(MAYA, &space, Some(&root), "Child").await;
    let grandchild = fx.child(MAYA, &space, Some(&child), "Grandchild").await;
    let other = fx.note(MAYA, &space, "Other").await;
    let mut below = vec![child.id.as_uuid(), grandchild.id.as_uuid()];
    below.sort_unstable();
    let cx_maya = fx.cx_of(MAYA).await;
    fx.service.trash(&cx_maya, &root.key).await.unwrap();
    for event in ["notes.note.trashed", "notes.note.restored"] {
        let got = provider(&fx)
            .also_affected(&cx(&fx), event, root.id.as_uuid())
            .await
            .unwrap();
        assert_eq!(got, below, "{event}");
    }
    let none = provider(&fx)
        .also_affected(&cx(&fx), "notes.note.updated", root.id.as_uuid())
        .await
        .unwrap();
    assert!(none.is_empty());
    let leaf = provider(&fx)
        .also_affected(&cx(&fx), "notes.note.trashed", other.id.as_uuid())
        .await
        .unwrap();
    assert!(leaf.is_empty());
}

#[tokio::test]
async fn older_trashed_descendants_do_not_crowd_out_the_pages_a_trash_event_changed() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let root = fx.note(MAYA, &space, "Root").await;
    fx.bulk_children(&space, &root, 1100).await;
    // an earlier trash batch: more than the bound, all below the root
    sqlx::query(
        "UPDATE notes.note SET deleted_at = now(), trash_batch = gen_random_uuid() WHERE parent_id = $1",
    )
    .bind(root.id.as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let child = fx.child(MAYA, &space, Some(&root), "Live child").await;
    fx.service
        .trash(&fx.cx_of(MAYA).await, &root.key)
        .await
        .unwrap();
    let got = provider(&fx)
        .also_affected(&cx(&fx), "notes.note.trashed", root.id.as_uuid())
        .await
        .unwrap();
    assert_eq!(got, [child.id.as_uuid()]);
}

#[tokio::test]
async fn edited_pages_are_reindexed_from_the_new_projection_and_list_ids_pages() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let mut ids = Vec::new();
    for n in 0..5 {
        ids.push(fx.note(MAYA, &space, &format!("Page {n}")).await);
    }
    let cx_maya = fx.cx_of(MAYA).await;
    fx.service.trash(&cx_maya, &ids[2].key).await.unwrap();
    let mut live: Vec<uuid::Uuid> = ids
        .iter()
        .filter(|n| n.key != ids[2].key)
        .map(|n| n.id.as_uuid())
        .collect();
    live.sort_unstable();
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = provider(&fx)
            .list_ids(&cx(&fx), "note", after, 3)
            .await
            .unwrap();
        if page.is_empty() {
            break;
        }
        after = page.last().copied();
        seen.extend(page);
    }
    assert_eq!(seen, live);
    assert!(
        provider(&fx)
            .list_ids(&cx(&fx), "task", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    // An edit and its projection change the documents.
    fx.flush(ids[0].id.as_uuid(), MAYA, "Later addition").await;
    fx.drain().await;
    let again = docs(&fx, &ids[0]).await.unwrap();
    assert!(again.docs[0].body.contains("Later addition"));
}

#[tokio::test]
async fn three_hundred_headings_fit_in_at_most_200_documents_and_every_word_is_in_one_part() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let mut body = String::new();
    for i in 0..300 {
        body.push_str(&format!(
            "## Heading {i}\n\nword{i:03}x {}\n\n",
            "filler ".repeat(60)
        ));
    }
    let page = fx.page_with(MAYA, &space, "Many", &body).await;
    let found = docs(&fx, &page).await.unwrap();
    assert!(found.docs.len() <= 200, "{}", found.docs.len());
    let blocks = parts(&found);
    assert!(blocks.len() >= 2 && blocks.len() <= 199);
    for i in 0..300 {
        let word = format!("word{i:03}x");
        let holders = blocks.iter().filter(|b| b.body.contains(&word)).count();
        assert_eq!(holders, 1, "{word} is in exactly one part");
    }
    for block in &blocks {
        assert!(block.body.len() <= 32 * 1024);
    }
}

#[tokio::test]
async fn a_word_forty_kilobytes_into_a_long_section_is_found_through_its_second_part() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    // Eight paragraphs of about 8 KiB: the parts break at 32 KiB, between paragraphs.
    let mut body = String::from("# Long\n\n");
    for n in 0..8 {
        let needle = if n == 5 { " needlexyz " } else { " " };
        body.push_str(&format!("para{n}{needle}{}\n\n", "lorem ".repeat(1_360)));
    }
    let page = fx.page_with(MAYA, &space, "Deep", &body).await;
    let found = docs(&fx, &page).await.unwrap();
    let blocks = parts(&found);
    assert_eq!(
        blocks.len(),
        2,
        "{:?}",
        blocks.iter().map(|b| b.body.len()).collect::<Vec<_>>()
    );
    assert!(!blocks[0].body.contains("needlexyz"));
    assert!(blocks[1].body.contains("needlexyz"));
    assert!(
        !found.docs[0].body.contains("needlexyz"),
        "the main body ends at 32 KiB"
    );
    // The second part is anchored at the first block it holds: the paragraph after the cut.
    let cx_tom = fx.cx_of(TOM).await;
    let mut text = String::new();
    let mut request = ContentRequest {
        block_ids: true,
        section: Some("Long".to_owned()),
        ..ContentRequest::default()
    };
    loop {
        let read = fx
            .service
            .read_content(&cx_tom, &page.key, request)
            .await
            .unwrap();
        text.push_str(read.content.body.as_str().unwrap());
        match read.content.next_cursor {
            Some(cursor) => {
                request = ContentRequest {
                    cursor: Some(cursor),
                    ..ContentRequest::default()
                }
            }
            None => break,
        }
    }
    let second_first = blocks[1].body.split_whitespace().next().unwrap().to_owned();
    let at = text
        .find(&format!("\n{second_first} "))
        .unwrap_or_else(|| panic!("{second_first} in {:?}", &text[..300]));
    let id_line = text[..at].rsplit('\n').next().unwrap().to_owned();
    assert_eq!(
        blocks[1].anchor,
        Some(Anchor::Block {
            block_id: id_line
                .trim_start_matches("<!-- id:")
                .trim_end_matches(" -->")
                .to_owned()
        })
    );
}
