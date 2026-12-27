//! Templates (plan BD1b task 7): the built-in portable JSON, instantiation with fresh ids and
//! rewritten references, company templates ("Save as template"), and who may edit them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use serde_json::json;
use uuid::Uuid;
use wrapt_boards::BoardDocs;
use wrapt_boards_api::{
    BoardItem, BoardPatch, BoardVisibility, BoardsError, CreateBoard, ListBoards, SaveAsTemplate,
    SaveFrameAsTemplate, TemplateKind,
};

use crate::support::{ADMIN, Fx, GUEST};

const MAYA: u128 = 2;
const NOOR: u128 = 3;

const BUILTIN_IDS: [&str; 10] = [
    "blank",
    "retro",
    "kanban",
    "storymap",
    "flow",
    "brainstorm",
    "swot",
    "journey",
    "prioritisation",
    "sprint",
];

fn from_template(id: &str) -> CreateBoard {
    CreateBoard {
        template: Some(id.to_owned()),
        ..CreateBoard::default()
    }
}

async fn ids_of(fx: &Fx, board: Uuid) -> BTreeSet<String> {
    fx.docs
        .load_items(board)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect()
}

#[test]
fn every_built_in_template_is_valid_portable_json() {
    let all = wrapt_boards::builtin_templates();
    let ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids, BUILTIN_IDS,
        "the ten templates of BRD-FR-61 (the four V1 ones last), Blank first"
    );
    for template in all {
        template
            .board
            .validate()
            .unwrap_or_else(|e| panic!("{}: {e}", template.id));
        assert!(!template.title.is_empty() && !template.description.is_empty());
        assert!(!template.category.is_empty());
        if template.id == "blank" {
            assert!(template.board.items.is_empty());
        } else {
            assert!(
                template.board.items.len() >= 5,
                "{} is a real starting point",
                template.id
            );
        }
        // Fictional text only: no real domains or addresses.
        let text = serde_json::to_string(&template.board).unwrap();
        assert!(
            !text.contains('@') && !text.contains("http"),
            "{}",
            template.id
        );
    }
    // Frames hold their children and connectors are attached in the structured ones.
    let kanban = all.iter().find(|t| t.id == "kanban").unwrap();
    assert!(kanban.board.items.iter().any(|i| i.t == "frame"));
    assert!(kanban.board.items.iter().any(|i| i.p.is_some()));
    let flow = all.iter().find(|t| t.id == "flow").unwrap();
    assert!(flow.board.items.iter().any(|i| i.t == "connector"));
}

/// The frame model reads a frame's name from `d.title`, never from top-level `text`.
#[test]
fn every_built_in_frame_has_a_title_in_d() {
    for template in wrapt_boards::builtin_templates() {
        let doc = serde_json::to_value(&template.board).unwrap();
        for item in doc["items"].as_array().unwrap() {
            if item["t"] != "frame" {
                continue;
            }
            let title = item["d"]["title"].as_str().unwrap_or("");
            assert!(
                !title.is_empty(),
                "{}: frame {} has no d.title",
                template.id,
                item["id"]
            );
            assert!(
                item.get("text").is_none_or(serde_json::Value::is_null),
                "{}: frame {} keeps its name in top-level text",
                template.id,
                item["id"]
            );
        }
    }
}

/// The V1 templates (plan BD7b A4): their ids, categories, item-id prefixes and shape.
#[test]
fn the_v1_templates_are_well_formed() {
    let all = wrapt_boards::builtin_templates();
    assert_eq!(all.len(), 10);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (id, category, prefix) in [
        ("swot", "Planning", "sw"),
        ("journey", "Flows", "cj"),
        ("prioritisation", "Planning", "pq"),
        ("sprint", "Planning", "sp"),
    ] {
        let template = all.iter().find(|t| t.id == id).unwrap();
        assert_eq!(template.category, category, "{id}");
        assert!(!template.title.is_empty() && !template.description.is_empty());
        let items = &template.board.items;
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        for item in items {
            assert!(item.id.starts_with(prefix), "{id}: {}", item.id);
            assert!(ids.insert(item.id.as_str()), "{id}: duplicate {}", item.id);
            assert!(
                ["text", "frame", "sticky", "card", "shape", "connector"]
                    .contains(&item.t.as_str()),
                "{id}: {}",
                item.t
            );
            assert!(
                item.z.as_deref().is_some_and(|z| z.starts_with('a')),
                "{id}: {} has a rank",
                item.id
            );
        }
        // Ranks increase in item order, as in the other templates.
        let ranks: Vec<&str> = items.iter().filter_map(|i| i.z.as_deref()).collect();
        assert!(
            ranks.windows(2).all(|w| w[0] < w[1]),
            "{id}: ranks increase"
        );
        // Every parent is a frame of the template, frames carry a presentation rank.
        let frames: BTreeSet<&str> = items
            .iter()
            .filter(|i| i.t == "frame")
            .map(|i| i.id.as_str())
            .collect();
        assert!(frames.len() >= 4, "{id}: frames");
        for item in items.iter().filter(|i| i.p.is_some()) {
            assert!(frames.contains(item.p.as_deref().unwrap()), "{id}");
        }
        assert!(
            items
                .iter()
                .filter(|i| i.t == "frame")
                .all(|f| f.pr.is_some())
        );
        // Distinct prefixes across templates: ids never collide between templates.
        for item in items {
            assert!(seen.insert(item.id.clone()), "{id}: {}", item.id);
        }
        assert!(
            items
                .iter()
                .filter(|i| !matches!(i.t.as_str(), "frame" | "connector" | "text"))
                .count()
                >= 8,
            "{id}: content"
        );
    }
    let journey = all.iter().find(|t| t.id == "journey").unwrap();
    assert_eq!(
        journey
            .board
            .items
            .iter()
            .filter(|i| i.t == "frame")
            .count(),
        5
    );
    assert!(journey.board.items.iter().any(|i| i.t == "connector"));
    let sprint = all.iter().find(|t| t.id == "sprint").unwrap();
    assert!(sprint.board.items.iter().any(|i| i.t == "card"));
    assert_eq!(
        sprint.board.items.iter().filter(|i| i.t == "frame").count(),
        4,
        "Backlog, Sprint, Doing, Done"
    );
    let swot = all.iter().find(|t| t.id == "swot").unwrap();
    let names: Vec<&str> = swot
        .board
        .items
        .iter()
        .filter(|i| i.t == "frame")
        .filter_map(|i| i.d.get("title").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(
        names,
        ["Strengths", "Weaknesses", "Opportunities", "Threats"]
    );
}

#[tokio::test]
async fn every_built_in_template_makes_a_board_with_its_item_count_and_a_preview() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let list = fx.service.templates(&cx).await.unwrap();
    for template in wrapt_boards::builtin_templates() {
        let made = fx
            .service
            .create(&cx, from_template(&template.id))
            .await
            .unwrap();
        assert_eq!(
            made.item_count,
            i32::try_from(template.board.items.len()).unwrap(),
            "{}",
            template.id
        );
        assert_eq!(made.title, template.title);
        let entry = list.iter().find(|t| t.id == template.id).unwrap();
        assert_eq!(entry.item_count, made.item_count, "{}", template.id);
        assert_eq!(
            entry.preview.is_some(),
            !template.board.items.is_empty(),
            "{} preview",
            template.id
        );
    }
}

#[tokio::test]
async fn a_built_in_template_makes_a_board_with_fresh_ids_and_rewritten_references() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let template = wrapt_boards::builtin_templates()
        .iter()
        .find(|t| t.id == "flow")
        .unwrap();
    let old: BTreeSet<String> = template.board.items.iter().map(|i| i.id.clone()).collect();

    let one = fx.service.create(&cx, from_template("flow")).await.unwrap();
    let two = fx.service.create(&cx, from_template("flow")).await.unwrap();
    let (a, b) = (
        ids_of(&fx, one.id.as_uuid()).await,
        ids_of(&fx, two.id.as_uuid()).await,
    );
    assert_eq!(a.len(), old.len());
    assert!(a.is_disjoint(&old), "ids are regenerated");
    assert!(a.is_disjoint(&b), "every use gets its own ids");
    // References stay inside the new board: the whole thing validates.
    let items: Vec<BoardItem> = fx.docs.load_items(one.id.as_uuid()).await.unwrap();
    wrapt_boards_api::BoardJson::new(items.clone())
        .validate()
        .unwrap();
    let connectors: Vec<&BoardItem> = items.iter().filter(|i| i.t == "connector").collect();
    assert!(!connectors.is_empty());
    for connector in connectors {
        let c = connector.c.as_ref().unwrap();
        for end in [&c.a, &c.b] {
            if let Some(target) = &end.i {
                assert!(a.contains(target), "an end names an item of the new board");
            }
        }
    }
    for item in items.iter().filter(|i| i.p.is_some()) {
        assert!(a.contains(item.p.as_ref().unwrap()));
    }
    assert!(
        items.iter().all(|i| i.by.is_some() && i.ts.is_some()),
        "authorship stamped"
    );
    // The board: title from the template, source recorded, items counted and indexed.
    assert_eq!(one.title, template.title);
    assert_eq!(one.source, Some(json!({"kind": "template", "ref": "flow"})));
    assert_eq!(one.item_count, i32::try_from(old.len()).unwrap());
    let indexed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM boards.item_index WHERE board_id = $1")
            .bind(one.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        indexed,
        i64::try_from(old.len()).unwrap(),
        "projected before the call returns"
    );
    // The caller's own title wins; the blank template is an empty board.
    let named = fx
        .service
        .create(
            &cx,
            CreateBoard {
                title: Some("Our flow".into()),
                template: Some("flow".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(named.title, "Our flow");
    let blank = fx
        .service
        .create(&cx, from_template("blank"))
        .await
        .unwrap();
    assert_eq!(blank.item_count, 0);
    assert_eq!(
        blank.source,
        Some(json!({"kind": "template", "ref": "blank"}))
    );
    // The created event names the source kind.
    let created = fx.events_of("boards.board.created").await;
    assert!(created.iter().any(|e| e["payload"]["source"] == "template"));
}

#[tokio::test]
async fn an_unknown_template_is_a_validation_error_and_creates_nothing() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    for bad in ["nope", "B-77", "", "../x"] {
        let error = fx
            .service
            .create(&cx, from_template(bad))
            .await
            .unwrap_err();
        assert!(matches!(error, BoardsError::Invalid(_)), "{bad}: {error:?}");
    }
    // A board that is not a template cannot be used as one.
    let plain = fx.board(MAYA, "Plain").await;
    let error = fx
        .service
        .create(&cx, from_template(&plain.key))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    let list = fx.service.list(&cx, ListBoards::default()).await.unwrap();
    assert_eq!(list.items.len(), 1, "only the plain board exists");
}

fn doc() -> Vec<BoardItem> {
    serde_json::from_value(json!([
        {"id": "frame0000001", "t": "frame", "x": 0.0, "y": 0.0, "w": 500.0, "h": 400.0,
         "pr": "a0", "text": "Team"},
        {"id": "child0000001", "t": "sticky", "x": 10.0, "y": 10.0, "w": 100.0, "h": 80.0,
         "p": "frame0000001", "text": "One"},
        {"id": "child0000002", "t": "sticky", "x": 200.0, "y": 10.0, "w": 100.0, "h": 80.0,
         "p": "frame0000001", "text": "Two"},
        {"id": "conn00000001", "t": "connector",
         "c": {"a": {"i": "child0000001", "s": "r", "o": 0.5, "pt": [110.0, 50.0]},
               "b": {"i": "child0000002", "s": "l", "o": 0.5}}}
    ]))
    .unwrap()
}

#[tokio::test]
async fn a_company_template_is_a_copy_that_every_member_can_use() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let source = fx.board(MAYA, "Team board").await;
    fx.docs.seed(source.id.as_uuid(), &doc());

    let template = fx
        .service
        .save_as_template(
            &maya,
            &source.key,
            SaveAsTemplate {
                title: Some("Team layout".into()),
                category: Some("Planning".into()),
                description: Some("A frame with two notes".into()),
            },
        )
        .await
        .unwrap();
    assert!(template.is_template);
    assert_eq!(template.template_scope.as_deref(), Some("company"));
    assert_eq!(template.template_category.as_deref(), Some("Planning"));
    assert_eq!(template.title, "Team layout");
    assert_eq!(template.visibility, BoardVisibility::Org);
    assert_ne!(template.id, source.id);
    // The source board is unchanged: same version, not a template, same document.
    let after = fx.service.get(&maya, &source.key).await.unwrap();
    assert_eq!(after.version, source.version);
    assert!(!after.is_template && after.source == source.source);
    assert_eq!(ids_of(&fx, source.id.as_uuid()).await.len(), 4);
    // The event.
    let saved = fx.events_of("boards.template.saved").await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["subject_ref"], template.key.as_str());
    assert_eq!(saved[0]["payload"]["source_ref"], source.key.as_str());
    assert_eq!(saved[0]["payload"]["category"], "Planning");
    assert_eq!(saved[0]["payload"]["item_count"], 4);

    // Anyone can use it, and the new board is theirs with rewritten references.
    let board = fx
        .service
        .create(&noor, from_template(&template.key))
        .await
        .unwrap();
    assert_eq!(board.owner_id, crate::support::user(NOOR));
    assert!(!board.is_template);
    assert_eq!(
        board.source,
        Some(json!({"kind": "template", "ref": template.key})),
        "source records the template"
    );
    let used = fx.docs.load_items(board.id.as_uuid()).await.unwrap();
    let new_ids: BTreeSet<String> = used.iter().map(|i| i.id.clone()).collect();
    assert_eq!(new_ids.len(), 4);
    assert!(new_ids.is_disjoint(&ids_of(&fx, source.id.as_uuid()).await));
    wrapt_boards_api::BoardJson::new(used.clone())
        .validate()
        .unwrap();
    let frame = used.iter().find(|i| i.t == "frame").unwrap();
    assert_eq!(
        frame.pr.as_deref(),
        Some("a0"),
        "template use keeps the presentation order"
    );
    let children: Vec<_> = used.iter().filter(|i| i.t == "sticky").collect();
    assert!(
        children
            .iter()
            .all(|c| c.p.as_deref() == Some(frame.id.as_str()))
    );
    let conn = used
        .iter()
        .find(|i| i.t == "connector")
        .unwrap()
        .c
        .as_ref()
        .unwrap();
    let ends: BTreeSet<&str> = [&conn.a, &conn.b]
        .iter()
        .map(|e| e.i.as_deref().unwrap())
        .collect();
    assert_eq!(ends, children.iter().map(|c| c.id.as_str()).collect());
    assert_eq!(conn.a.pt, Some([110.0, 50.0]), "the point hint is kept");
    // The picker lists the built-ins and the company template with its metadata.
    let list = fx.service.templates(&noor).await.unwrap();
    let kinds: Vec<(TemplateKind, &str)> = list.iter().map(|t| (t.kind, t.id.as_str())).collect();
    assert_eq!(
        kinds[..10],
        BUILTIN_IDS.map(|id| (TemplateKind::Builtin, id)),
        "built-ins first"
    );
    let company = &list[10];
    assert_eq!(company.kind, TemplateKind::Company);
    assert_eq!(company.id, template.key);
    assert_eq!(company.category, "Planning");
    assert_eq!(company.item_count, 4);
    assert_eq!(company.reference.as_deref(), Some(template.key.as_str()));
    assert!(!company.editable, "Noor does not own it");
    assert!(list[0].preview.is_none() || list[0].item_count == 0);
    let retro = list.iter().find(|t| t.id == "retro").unwrap();
    let preview = retro.preview.as_ref().expect("built-ins carry a preview");
    assert!(preview.width > 0.0 && preview.height > 0.0 && !preview.shapes.is_empty());
    assert!(!retro.editable);
    assert!(fx.service.templates(&maya).await.unwrap()[10].editable);
    // Templates are also a filter of the list; saved templates are not in "All".
    let templates = ListBoards {
        filter: wrapt_boards_api::BoardFilter::Templates,
        ..Default::default()
    };
    assert_eq!(
        fx.service.list(&noor, templates).await.unwrap().items.len(),
        1
    );
    let all = fx.service.list(&noor, ListBoards::default()).await.unwrap();
    assert!(all.items.iter().all(|b| !b.is_template));
}

#[tokio::test]
async fn only_the_owner_and_admins_save_edit_or_remove_company_templates() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let admin = fx.cx_of(ADMIN).await;
    let guest = fx.cx_of(GUEST).await;
    let source = fx.board(MAYA, "Team board").await; // org board, everyone edits
    fx.docs.seed(source.id.as_uuid(), &doc());

    // Saving: the owner of the board (admins are owners of org boards); not an editor, a guest,
    // or an agent.
    for (who, cx) in [("editor", &noor), ("guest", &guest)] {
        let error = fx
            .service
            .save_as_template(cx, &source.key, SaveAsTemplate::default())
            .await
            .unwrap_err();
        assert!(
            matches!(error, BoardsError::Forbidden | BoardsError::NotFound),
            "{who}: {error:?}"
        );
    }
    let agent = fx.agent_cx(MAYA);
    let error = fx
        .service
        .save_as_template(&agent, &source.key, SaveAsTemplate::default())
        .await
        .unwrap_err();
    assert!(
        matches!(error, BoardsError::Forbidden | BoardsError::Denied(_)),
        "{error:?}"
    );
    assert!(fx.events_of("boards.template.saved").await.is_empty());

    // Defaults: the board's title, `Company`, the board's description.
    let template = fx
        .service
        .save_as_template(&maya, &source.key, SaveAsTemplate::default())
        .await
        .unwrap();
    assert_eq!(template.title, "Team board");
    assert_eq!(template.template_category.as_deref(), Some("Company"));
    // A category over 64 characters is refused.
    let error = fx
        .service
        .save_as_template(
            &maya,
            &source.key,
            SaveAsTemplate {
                category: Some("x".repeat(65)),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");

    // Editing and removing: a member who may use it may not edit it, even with an editor row.
    let patch = BoardPatch {
        title: Some("Mine now".into()),
        ..Default::default()
    };
    let error = fx
        .service
        .update(&noor, &template.key, patch.clone(), None)
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::Forbidden);
    fx.service
        .add_member(
            &maya,
            &template.key,
            wrapt_boards_api::AddBoardMember {
                principal: crate::support::user(NOOR).as_uuid(),
                role: wrapt_boards_api::BoardRole::Editor,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .update(&noor, &template.key, patch.clone(), None)
            .await
            .unwrap_err(),
        BoardsError::Forbidden,
        "an editor row does not make a company template editable"
    );
    assert_eq!(
        fx.service
            .create_version(&noor, &template.key, "mine")
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    assert_eq!(
        fx.service
            .delete(&noor, &template.key, None)
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    // The owner and an admin may.
    fx.service
        .update(&maya, &template.key, patch.clone(), None)
        .await
        .unwrap();
    let renamed = fx
        .service
        .update(
            &admin,
            &template.key,
            BoardPatch {
                title: Some("Admin's".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(renamed.title, "Admin's");
    fx.service
        .delete(&admin, &template.key, None)
        .await
        .unwrap();
    // A removed template leaves the picker and cannot be used.
    assert_eq!(fx.service.templates(&noor).await.unwrap().len(), 10);
    let error = fx
        .service
        .create(&noor, from_template(&template.key))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
}

#[tokio::test]
async fn a_template_made_from_a_restricted_board_is_published_company_wide() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let source = fx
        .service
        .create(
            &maya,
            CreateBoard {
                title: Some("Secret".into()),
                visibility: Some(BoardVisibility::Restricted),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    fx.docs.seed(source.id.as_uuid(), &doc());
    let template = fx
        .service
        .save_as_template(&maya, &source.key, SaveAsTemplate::default())
        .await
        .unwrap();
    // The saver chose to publish it company-wide: it is org visible and carries no members.
    assert_eq!(template.visibility, BoardVisibility::Org);
    assert!(
        fx.service
            .templates(&noor)
            .await
            .unwrap()
            .iter()
            .any(|t| t.id == template.key)
    );
}

#[tokio::test]
async fn a_classified_template_keeps_its_data_class_in_new_boards_and_copies() {
    use wrapt_boards_api::DuplicateBoard;
    use wrapt_core::principal::{DataClass, DataClassSet};
    let fx = Fx::new().await;
    let classes = DataClassSet::from_iter([DataClass::CrmPii]);
    let maya = fx.cx_of(MAYA).await;
    let maya_classed = fx.cx(maya.principal().clone().with_data_classes(classes));
    let noor = fx.cx_of(NOOR).await;
    let noor_classed = fx.cx(noor.principal().clone().with_data_classes(classes));
    let source = fx.board(MAYA, "Customer list").await;
    fx.docs.seed(source.id.as_uuid(), &doc());
    fx.service
        .update(
            &maya_classed,
            &source.key,
            BoardPatch {
                data_class: Some(Some("crm.pii".to_owned())),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let template = fx
        .service
        .save_as_template(&maya_classed, &source.key, SaveAsTemplate::default())
        .await
        .unwrap();
    assert_eq!(template.data_class.as_deref(), Some("crm.pii"));

    // A reader who holds the class makes a board from it: the class travels with the content.
    let board = fx
        .service
        .create(&noor_classed, from_template(&template.key))
        .await
        .unwrap();
    assert_eq!(board.data_class.as_deref(), Some("crm.pii"));
    let (_, _, class) = fx.row_acl(board.id.as_uuid()).await;
    assert_eq!(class.as_deref(), Some("crm.pii"));
    let (_, _, _, entity_class) = fx.entity(board.id.as_uuid()).await;
    assert_eq!(entity_class.as_deref(), Some("crm.pii"));
    // Someone without the class cannot read it, even though the board is org visible.
    assert_eq!(
        fx.service.get(&noor, &board.key).await.unwrap_err(),
        BoardsError::NotFound
    );

    // A copy keeps the class as well.
    let copy = fx
        .service
        .duplicate(&noor_classed, &board.key, DuplicateBoard::default())
        .await
        .unwrap();
    assert_eq!(copy.data_class.as_deref(), Some("crm.pii"));
    assert_eq!(
        fx.service.get(&noor, &copy.key).await.unwrap_err(),
        BoardsError::NotFound
    );
}

#[tokio::test]
async fn every_built_in_template_makes_a_board_in_one_batch() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    for template in wrapt_boards::builtin_templates() {
        let old: BTreeSet<String> = template.board.items.iter().map(|i| i.id.clone()).collect();
        let before = fx.docs.applied().len();
        let board = fx
            .service
            .create(&cx, from_template(&template.id))
            .await
            .unwrap();
        let ids = ids_of(&fx, board.id.as_uuid()).await;
        assert_eq!(ids.len(), old.len(), "{}", template.id);
        assert!(ids.is_disjoint(&old) || old.is_empty(), "{}", template.id);
        assert_eq!(board.item_count, i32::try_from(old.len()).unwrap());
        assert_eq!(
            board.source,
            Some(json!({"kind": "template", "ref": template.id})),
            "{}",
            template.id
        );
        let calls = fx.docs.applied();
        let expected = usize::from(!old.is_empty());
        assert_eq!(calls.len() - before, expected, "one batch: {}", template.id);
        if let Some(call) = calls.last().filter(|_| expected == 1) {
            assert_eq!(call.board, board.id.as_uuid());
            assert_eq!(call.ops.len(), old.len(), "all items in the one batch");
        }
    }
}

#[tokio::test]
async fn a_saved_company_template_has_a_preview_and_instantiates_in_one_batch() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let source = fx.board(MAYA, "Team board").await;
    fx.docs.seed(source.id.as_uuid(), &doc());
    let template = fx
        .service
        .save_as_template(&maya, &source.key, SaveAsTemplate::default())
        .await
        .unwrap();
    let list = fx.service.templates(&noor).await.unwrap();
    let company = list.iter().find(|t| t.id == template.key).unwrap();
    let preview = company
        .preview
        .as_ref()
        .expect("a company template has a preview");
    assert!(preview.width > 0.0 && preview.height > 0.0 && !preview.shapes.is_empty());
    // An empty company template has none.
    let empty = fx.board(MAYA, "Empty").await;
    let empty_template = fx
        .service
        .save_as_template(&maya, &empty.key, SaveAsTemplate::default())
        .await
        .unwrap();
    let list = fx.service.templates(&noor).await.unwrap();
    assert!(
        list.iter()
            .find(|t| t.id == empty_template.key)
            .unwrap()
            .preview
            .is_none()
    );

    let before = fx.docs.applied().len();
    let board = fx
        .service
        .create(&noor, from_template(&template.key))
        .await
        .unwrap();
    assert_eq!(board.item_count, 4);
    assert_eq!(ids_of(&fx, board.id.as_uuid()).await.len(), 4);
    assert_eq!(
        board.source,
        Some(json!({"kind": "template", "ref": template.key}))
    );
    let calls = fx.docs.applied();
    assert_eq!(calls.len() - before, 1, "one batch");
    assert_eq!(calls.last().unwrap().ops.len(), 4);
}

// ---------------------------------------------------------------- frame templates (BD7c2 T4)

/// Two frames, an outside note, an inside connector, a connector leaving the frame and one
/// that never touches it.
fn frames_doc() -> Vec<BoardItem> {
    serde_json::from_value(json!([
        {"id": "frame0000001", "t": "frame", "x": 0.0, "y": 0.0, "w": 500.0, "h": 400.0,
         "pr": "a0", "d": {"title": "Retro"}},
        {"id": "child0000001", "t": "sticky", "x": 10.0, "y": 10.0, "w": 100.0, "h": 80.0,
         "p": "frame0000001", "text": "One"},
        {"id": "child0000002", "t": "sticky", "x": 200.0, "y": 10.0, "w": 100.0, "h": 80.0,
         "p": "frame0000001", "text": "Two"},
        {"id": "frame0000002", "t": "frame", "x": 800.0, "y": 0.0, "w": 300.0, "h": 300.0,
         "pr": "a1", "d": {"title": "Other"}},
        {"id": "child0000003", "t": "sticky", "x": 10.0, "y": 10.0, "w": 100.0, "h": 80.0,
         "p": "frame0000002", "text": "Three"},
        {"id": "loose0000001", "t": "sticky", "x": 600.0, "y": 500.0, "w": 100.0, "h": 80.0,
         "text": "Outside"},
        {"id": "conn00000001", "t": "connector",
         "c": {"a": {"i": "child0000001", "s": "r", "o": 0.5},
               "b": {"i": "child0000002", "s": "l", "o": 0.5}}},
        {"id": "conn00000002", "t": "connector",
         "c": {"a": {"i": "child0000002", "s": "b", "o": 0.5, "pt": [250.0, 90.0]},
               "b": {"i": "loose0000001", "s": "t", "o": 0.5, "pt": [650.0, 500.0]}}},
        {"id": "conn00000003", "t": "connector",
         "c": {"a": {"i": "child0000003", "s": "r", "o": 0.5},
               "b": {"i": "loose0000001", "s": "l", "o": 0.5}}}
    ]))
    .unwrap()
}

fn save_frame(frame_id: &str) -> SaveFrameAsTemplate {
    SaveFrameAsTemplate {
        frame_id: frame_id.to_owned(),
        title: Some("Retro frame".into()),
        category: Some("Frames".into()),
        description: Some("A retro".into()),
    }
}

#[tokio::test]
async fn saving_a_frame_keeps_its_subtree_and_frees_the_connector_ends_outside() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let source = fx.board(MAYA, "Team board").await;
    fx.docs.seed(source.id.as_uuid(), &frames_doc());

    let template = fx
        .service
        .save_frame_as_template(&maya, &source.key, save_frame("frame0000001"))
        .await
        .unwrap();
    assert!(template.is_template);
    assert_eq!(template.template_scope.as_deref(), Some("company"));
    assert_eq!(template.template_category.as_deref(), Some("Frames"));
    assert_eq!(template.title, "Retro frame");
    assert_eq!(template.visibility, BoardVisibility::Org);
    assert_eq!(template.item_count, 5, "frame, two notes, two connectors");
    assert_eq!(
        ids_of(&fx, source.id.as_uuid()).await.len(),
        9,
        "source untouched"
    );

    let items = fx.docs.load_items(template.id.as_uuid()).await.unwrap();
    assert_eq!(items.len(), 5);
    let texts: BTreeSet<&str> = items.iter().filter_map(|i| i.text.as_deref()).collect();
    assert_eq!(texts, BTreeSet::from(["One", "Two"]));
    let frame = items.iter().find(|i| i.t == "frame").unwrap();
    assert_eq!(frame.d["title"], "Retro");
    assert!(frame.p.is_none());
    assert!(
        items
            .iter()
            .filter(|i| i.t == "sticky")
            .all(|i| i.p.as_deref() == Some(frame.id.as_str()))
    );
    assert!(
        !ids_of(&fx, source.id.as_uuid()).await.contains(&frame.id),
        "the copy has fresh ids"
    );
    let ids: BTreeSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let mut free = 0;
    for conn in items.iter().filter_map(|i| i.c.as_ref()) {
        for end in [&conn.a, &conn.b] {
            match end.i.as_deref() {
                Some(i) => assert!(ids.contains(i), "attached ends stay inside"),
                None => {
                    free += 1;
                    assert_eq!((end.x, end.y), (Some(650.0), Some(500.0)));
                }
            }
        }
    }
    assert_eq!(
        free, 1,
        "the connector that left the frame ends free; the third was dropped"
    );
    wrapt_boards_api::BoardJson::new(items).validate().unwrap();

    let saved = fx.events_of("boards.template.saved").await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["payload"]["source_ref"], source.key.as_str());
    assert_eq!(saved[0]["payload"]["item_count"], 5);

    // The board picker does not list it; the frame list does, for any member.
    let boards = fx.service.templates(&noor).await.unwrap();
    assert!(boards.iter().all(|t| t.id != template.key));
    let frames = fx.service.frame_templates(&noor).await.unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].id, template.key);
    assert_eq!(frames[0].kind, TemplateKind::Company);
    assert!(!frames[0].editable);
    assert!(fx.service.frame_templates(&maya).await.unwrap()[0].editable);
    // And it cannot start a board.
    let error = fx
        .service
        .create(&noor, from_template(&template.key))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
}

#[tokio::test]
async fn the_content_endpoint_returns_the_portable_json_of_a_template() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let guest = fx.cx_of(GUEST).await;
    let source = fx.board(MAYA, "Team board").await;
    fx.docs.seed(source.id.as_uuid(), &frames_doc());
    let template = fx
        .service
        .save_frame_as_template(&maya, &source.key, save_frame("frame0000002"))
        .await
        .unwrap();

    let json = fx
        .service
        .template_items(&noor, &template.key)
        .await
        .unwrap();
    json.validate().unwrap();
    // The REST body is the engine's portable format: every item carries `s`, `d` and `text`,
    // even when they are empty (the web paste validator requires all three).
    let body = json.to_portable_value();
    for item in body["items"].as_array().unwrap() {
        assert!(item["s"].is_object(), "s missing: {item}");
        assert!(item["d"].is_object(), "d missing: {item}");
        assert!(item["text"].is_string(), "text missing: {item}");
    }
    assert_eq!(json.format, "harness-board");
    assert_eq!(
        json.items.len(),
        2,
        "frame and one note; the connector to an outside note without a point hint is dropped"
    );
    assert_eq!(json.items.iter().filter(|i| i.t == "frame").count(), 1);
    assert_eq!(
        json.items.len(),
        fx.docs
            .load_items(template.id.as_uuid())
            .await
            .unwrap()
            .len()
    );
    // A plain board is not a template, and a private template board is hidden: both 404.
    let error = fx
        .service
        .template_items(&noor, &source.key)
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::NotFound);
    let error = fx
        .service
        .template_items(&noor, "B-9999")
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::NotFound);
    let error = fx.service.template_items(&noor, "nope").await.unwrap_err();
    assert_eq!(error, BoardsError::NotFound);
    // A guest cannot read company content.
    let error = fx
        .service
        .template_items(&guest, &template.key)
        .await
        .unwrap_err();
    assert!(
        matches!(error, BoardsError::NotFound | BoardsError::Forbidden),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_editor_saves_a_frame_but_a_viewer_and_a_commenter_do_not() {
    use wrapt_boards_api::{AddBoardMember, BoardRole};

    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;

    // Org board, everyone edits: an editor who is not the owner saves a frame.
    let source = fx.board(MAYA, "Team board").await;
    fx.docs.seed(source.id.as_uuid(), &frames_doc());
    let template = fx
        .service
        .save_frame_as_template(&noor, &source.key, save_frame("frame0000001"))
        .await
        .unwrap();
    assert!(template.is_template);
    assert_eq!(fx.events_of("boards.template.saved").await.len(), 1);

    // Viewers and commenters are refused (org-wide role, and an explicit member row).
    let read_only = fx
        .service
        .create(
            &maya,
            CreateBoard {
                title: Some("Read only for all".into()),
                org_role: Some(BoardRole::Viewer),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    fx.docs.seed(read_only.id.as_uuid(), &frames_doc());
    let error = fx
        .service
        .save_frame_as_template(&noor, &read_only.key, save_frame("frame0000001"))
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::Forbidden);

    let restricted = fx
        .service
        .create(
            &maya,
            CreateBoard {
                title: Some("Restricted".into()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    fx.docs.seed(restricted.id.as_uuid(), &frames_doc());
    fx.service
        .add_member(
            &maya,
            &restricted.key,
            AddBoardMember {
                principal: crate::support::user(NOOR).as_uuid(),
                role: BoardRole::Commenter,
            },
        )
        .await
        .unwrap();
    let error = fx
        .service
        .save_frame_as_template(&noor, &restricted.key, save_frame("frame0000001"))
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::Forbidden);

    // Agents stay out of it, as for a whole-board template.
    let agent = fx.agent_cx(MAYA);
    let error = fx
        .service
        .save_frame_as_template(&agent, &source.key, save_frame("frame0000001"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, BoardsError::Forbidden | BoardsError::Denied(_)),
        "{error:?}"
    );
    assert_eq!(fx.events_of("boards.template.saved").await.len(), 1);
}

#[tokio::test]
async fn saving_a_frame_needs_a_real_frame() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let admin = fx.cx_of(ADMIN).await;
    let source = fx.board(MAYA, "Team board").await;
    fx.docs.seed(source.id.as_uuid(), &frames_doc());
    let private = fx
        .service
        .create(
            &maya,
            CreateBoard {
                title: Some("Private".into()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    fx.docs.seed(private.id.as_uuid(), &frames_doc());

    // No access: 404, whatever the frame.
    let error = fx
        .service
        .save_frame_as_template(&noor, &private.key, save_frame("frame0000001"))
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::NotFound);
    // A sticky is not a frame: 422. A missing id: 404.
    let error = fx
        .service
        .save_frame_as_template(&maya, &source.key, save_frame("child0000001"))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    let error = fx
        .service
        .save_frame_as_template(&maya, &source.key, save_frame("conn00000001"))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    let error = fx
        .service
        .save_frame_as_template(&maya, &source.key, save_frame("nothere00001"))
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::NotFound);
    assert!(fx.events_of("boards.template.saved").await.is_empty());
    assert!(fx.service.frame_templates(&maya).await.unwrap().is_empty());

    // Only the owner and admins edit or remove it, as for board templates.
    let template = fx
        .service
        .save_frame_as_template(&maya, &source.key, save_frame("frame0000001"))
        .await
        .unwrap();
    let patch = BoardPatch {
        title: Some("Mine now".into()),
        ..Default::default()
    };
    let error = fx
        .service
        .update(&noor, &template.key, patch.clone(), None)
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::Forbidden);
    assert_eq!(
        fx.service
            .delete(&noor, &template.key, None)
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    fx.service
        .update(&admin, &template.key, patch, None)
        .await
        .unwrap();
    fx.service.delete(&maya, &template.key, None).await.unwrap();
    assert!(fx.service.frame_templates(&noor).await.unwrap().is_empty());
}
