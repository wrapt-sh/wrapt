//! Board CRUD through the service (plan BD1b task 4): create, get, patch, list filters, sort,
//! search and paging, star, last opened and duplicate.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_boards_api::{
    BoardFilter, BoardItem, BoardPatch, BoardRole, BoardSort, BoardVisibility, BoardsError,
    CreateBoard, DuplicateBoard, ListBoards,
};
use wrapt_core::Version;

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;

fn titles(page: &wrapt_boards_api::BoardPage) -> Vec<&str> {
    page.items.iter().map(|b| b.title.as_str()).collect()
}

fn list(filter: BoardFilter, sort: BoardSort) -> ListBoards {
    ListBoards {
        filter,
        sort,
        ..ListBoards::default()
    }
}

fn version(n: i64) -> Version {
    Version::try_from(n).unwrap()
}

#[tokio::test]
async fn a_new_board_has_defaults_a_key_and_a_graph_entity() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx
        .service
        .create(&cx, CreateBoard::default())
        .await
        .unwrap();
    assert_eq!(board.key, "B-1");
    assert_eq!(board.reference, "B-1");
    assert_eq!(board.title, "Untitled board");
    assert_eq!(board.visibility, BoardVisibility::Org);
    assert_eq!(board.org_role, BoardRole::Editor);
    assert_eq!(board.owner_id, user(MAYA));
    assert_eq!(board.my_role, Some(BoardRole::Owner));
    assert_eq!(board.version, Version::INITIAL);
    assert!(!board.starred && board.item_count == 0 && board.deleted_at.is_none());
    let (state, visibility, principals, _) = fx.entity(board.id.as_uuid()).await;
    assert_eq!((state.as_str(), visibility.as_str()), ("active", "org"));
    assert_eq!(principals, vec![user(MAYA).as_uuid()]);
    let (title,): (String,) = sqlx::query_as("SELECT title FROM graph.entity WHERE id = $1")
        .bind(board.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Untitled board");
    // The owner is the first member row.
    let members = fx.service.members(&cx, &board.key).await.unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(
        (members[0].principal, members[0].role),
        (user(MAYA).as_uuid(), BoardRole::Owner)
    );
    assert_eq!(fx.events_of("boards.board.created").await.len(), 1);
    // Keys count up and a board is found by key or id.
    let second = fx.board(MAYA, "Second").await;
    assert_eq!(second.key, "B-2");
    let by_id = fx
        .service
        .get(&cx, &board.id.as_uuid().to_string())
        .await
        .unwrap();
    assert_eq!(by_id.id, board.id);
    for bad in ["b-1", "B-01", "B-0x", "T-1", "", "B-999"] {
        assert_eq!(
            fx.service.get(&cx, bad).await.unwrap_err(),
            BoardsError::NotFound,
            "{bad}"
        );
    }
}

#[tokio::test]
async fn bad_input_is_refused_with_field_errors() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Fixture").await;
    for input in [
        CreateBoard {
            title: Some("   ".to_owned()),
            ..CreateBoard::default()
        },
        CreateBoard {
            title: Some("x".repeat(256)),
            ..CreateBoard::default()
        },
        CreateBoard {
            description: Some("x".repeat(10_001)),
            ..CreateBoard::default()
        },
        CreateBoard {
            org_role: Some(BoardRole::Owner),
            ..CreateBoard::default()
        },
    ] {
        let error = fx.service.create(&cx, input).await.unwrap_err();
        assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    }
    let error = fx
        .service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                title: Some(String::new()),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)));
    let error = fx
        .service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                data_class: Some(Some("nonsense".to_owned())),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)));
}

#[tokio::test]
async fn updates_bump_the_version_and_stale_versions_conflict() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Plan").await;
    let renamed = fx
        .service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                title: Some("Plan v2".to_owned()),
                description: Some("Quarterly plan".to_owned()),
                ..BoardPatch::default()
            },
            Some(board.version),
        )
        .await
        .unwrap();
    assert_eq!(renamed.version, version(2));
    assert_eq!(renamed.title, "Plan v2");
    assert_eq!(renamed.description, "Quarterly plan");
    // The graph title follows, and a rename is an event.
    let (title,): (String,) = sqlx::query_as("SELECT title FROM graph.entity WHERE id = $1")
        .bind(board.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Plan v2");
    let renamed_events = fx.events_of("boards.board.renamed").await;
    assert_eq!(renamed_events.len(), 1);
    assert_eq!(renamed_events[0]["payload"]["from"], "Plan");
    assert_eq!(renamed_events[0]["payload"]["to"], "Plan v2");
    // A stale version conflicts and names the current one.
    let stale = fx
        .service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                title: Some("Stale".to_owned()),
                ..BoardPatch::default()
            },
            Some(board.version),
        )
        .await
        .unwrap_err();
    assert_eq!(
        stale,
        BoardsError::VersionConflict {
            current: version(2)
        }
    );
    // A patch that changes nothing keeps the version and emits nothing.
    let same = fx
        .service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                title: Some("Plan v2".to_owned()),
                ..BoardPatch::default()
            },
            Some(version(2)),
        )
        .await
        .unwrap();
    assert_eq!(same.version, version(2));
    assert_eq!(fx.events_of("boards.board.renamed").await.len(), 1);
}

#[tokio::test]
async fn lists_filter_sort_search_and_page() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let alpha = fx.board(MAYA, "Alpha retro").await;
    fx.clock.advance(jiff::SignedDuration::from_secs(60));
    let bravo = fx.board(NOOR, "Bravo kanban").await;
    fx.clock.advance(jiff::SignedDuration::from_secs(60));
    let charlie = fx.board(MAYA, "Charlie 100%_ map").await;
    sqlx::query("UPDATE boards.board SET is_template = true WHERE id = $1")
        .bind(bravo.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();

    // All excludes templates; the default order is the caller's last opened, else last edited.
    let all = fx
        .service
        .list(&maya, list(BoardFilter::All, BoardSort::Edited))
        .await
        .unwrap();
    assert_eq!(titles(&all), ["Charlie 100%_ map", "Alpha retro"]);
    let mine = fx
        .service
        .list(&noor, list(BoardFilter::Mine, BoardSort::Title))
        .await
        .unwrap();
    assert!(
        mine.items.is_empty(),
        "the only board of Noor is a template"
    );
    let templates = fx
        .service
        .list(&maya, list(BoardFilter::Templates, BoardSort::Title))
        .await
        .unwrap();
    assert_eq!(titles(&templates), ["Bravo kanban"]);
    let by_title = fx
        .service
        .list(&maya, list(BoardFilter::All, BoardSort::Title))
        .await
        .unwrap();
    assert_eq!(titles(&by_title), ["Alpha retro", "Charlie 100%_ map"]);
    let created = fx
        .service
        .list(&maya, list(BoardFilter::All, BoardSort::Created))
        .await
        .unwrap();
    assert_eq!(titles(&created), ["Charlie 100%_ map", "Alpha retro"]);

    // Starred is per person.
    fx.service.star(&maya, &alpha.key, true).await.unwrap();
    let starred = fx
        .service
        .list(&maya, list(BoardFilter::Starred, BoardSort::Title))
        .await
        .unwrap();
    assert_eq!(titles(&starred), ["Alpha retro"]);
    assert!(starred.items[0].starred);
    let theirs = fx
        .service
        .list(&noor, list(BoardFilter::Starred, BoardSort::Title))
        .await
        .unwrap();
    assert!(theirs.items.is_empty());

    // Title search is a case-insensitive substring; % and _ are literal.
    for (q, expected) in [
        ("RETRO", vec!["Alpha retro"]),
        ("100%_", vec!["Charlie 100%_ map"]),
        ("%", vec!["Charlie 100%_ map"]),
        ("zzz", vec![]),
    ] {
        let found = fx
            .service
            .list(
                &maya,
                ListBoards {
                    q: Some(q.to_owned()),
                    ..list(BoardFilter::All, BoardSort::Title)
                },
            )
            .await
            .unwrap();
        assert_eq!(titles(&found), expected, "{q}");
    }

    // Opened order: a board you opened floats up, and the order is yours alone.
    fx.clock.advance(jiff::SignedDuration::from_secs(60));
    fx.service.opened(&maya, &alpha.key).await.unwrap();
    let opened = fx
        .service
        .list(&maya, list(BoardFilter::All, BoardSort::Opened))
        .await
        .unwrap();
    assert_eq!(titles(&opened), ["Alpha retro", "Charlie 100%_ map"]);
    assert!(opened.items[0].last_opened_at.is_some());
    assert!(opened.items[1].last_opened_at.is_none());
    let noor_view = fx
        .service
        .list(&noor, list(BoardFilter::All, BoardSort::Opened))
        .await
        .unwrap();
    assert_eq!(titles(&noor_view), ["Charlie 100%_ map", "Alpha retro"]);
    assert!(noor_view.items.iter().all(|b| b.last_opened_at.is_none()));

    // Paging: two pages of one, then the end.
    let first = fx
        .service
        .list(
            &maya,
            ListBoards {
                limit: Some(1),
                ..list(BoardFilter::All, BoardSort::Title)
            },
        )
        .await
        .unwrap();
    assert_eq!(titles(&first), ["Alpha retro"]);
    let cursor = first.next_cursor.clone().expect("a next page");
    let second = fx
        .service
        .list(
            &maya,
            ListBoards {
                limit: Some(1),
                cursor: Some(cursor),
                ..list(BoardFilter::All, BoardSort::Title)
            },
        )
        .await
        .unwrap();
    assert_eq!(titles(&second), [charlie.title.as_str()]);
    assert!(second.next_cursor.is_none());
    for bad_limit in [0, 201] {
        let error = fx
            .service
            .list(
                &maya,
                ListBoards {
                    limit: Some(bad_limit),
                    ..ListBoards::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, BoardsError::Invalid(_)));
    }
    let error = fx
        .service
        .list(
            &maya,
            ListBoards {
                cursor: Some("garbage".to_owned()),
                ..ListBoards::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::CursorMismatch);
}

#[tokio::test]
async fn restricted_boards_are_listed_only_for_their_people() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let secret = fx
        .service
        .create(
            &maya,
            CreateBoard {
                title: Some("Secret".to_owned()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    let theirs = fx.service.list(&noor, ListBoards::default()).await.unwrap();
    assert!(theirs.items.is_empty());
    let mine = fx.service.list(&maya, ListBoards::default()).await.unwrap();
    assert_eq!(titles(&mine), ["Secret"]);
    assert_eq!(mine.items[0].id, secret.id);
}

#[tokio::test]
async fn star_and_opened_change_neither_version_nor_edit_time() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Plan").await;
    fx.clock.advance(jiff::SignedDuration::from_secs(600));
    fx.service.star(&cx, &board.key, true).await.unwrap();
    fx.service.star(&cx, &board.key, true).await.unwrap();
    fx.service.opened(&cx, &board.key).await.unwrap();
    let got = fx.service.get(&cx, &board.key).await.unwrap();
    assert!(got.starred);
    assert_eq!(got.version, board.version);
    assert_eq!(got.updated_at, board.updated_at);
    assert!(got.last_opened_at.is_some());
    fx.service.star(&cx, &board.key, false).await.unwrap();
    assert!(!fx.service.get(&cx, &board.key).await.unwrap().starred);
    let (stars,): (Vec<uuid::Uuid>,) =
        sqlx::query_as("SELECT starred_by FROM boards.board WHERE id = $1")
            .bind(board.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(stars.is_empty());
}

fn item(id: &str, text: &str) -> BoardItem {
    serde_json::from_value(serde_json::json!({
        "id": id, "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 100.0, "text": text,
    }))
    .unwrap()
}

#[tokio::test]
async fn duplicate_copies_the_document_with_the_same_item_ids() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let board = fx.board(MAYA, "Retro").await;
    let items = [
        item("aaaaaaaaaaaa", "Went well"),
        item("bbbbbbbbbbbb", "Improve"),
    ];
    fx.docs.seed(board.id.as_uuid(), &items);
    let copy = fx
        .service
        .duplicate(&noor, &board.key, DuplicateBoard::default())
        .await
        .unwrap();
    assert_eq!(copy.title, "Copy of Retro");
    assert_eq!(copy.owner_id, user(NOOR));
    assert_ne!(copy.id, board.id);
    assert_eq!(copy.item_count, 2);
    assert_eq!(copy.source.as_ref().unwrap()["kind"], "copy");
    assert_eq!(copy.source.as_ref().unwrap()["ref"], board.key);
    use wrapt_boards::BoardDocs;
    let copied = fx.docs.load_items(copy.id.as_uuid()).await.unwrap();
    assert_eq!(copied, items);
    // The copy is the caller's: its owner role, its own entity and event.
    assert_eq!(copy.my_role, Some(BoardRole::Owner));
    fx.assert_mirrored(copy.id.as_uuid()).await;
    let created = fx.events_of("boards.board.created").await;
    assert_eq!(created.last().unwrap()["payload"]["source"], "copy");
    // The original is unchanged and the title of the copy can be chosen.
    assert_eq!(fx.docs.load_items(board.id.as_uuid()).await.unwrap(), items);
    let named = fx
        .service
        .duplicate(
            &maya,
            &board.key,
            DuplicateBoard {
                title: Some("Retro 2".to_owned()),
            },
        )
        .await
        .unwrap();
    assert_eq!(named.title, "Retro 2");
}

#[tokio::test]
async fn duplicating_a_restricted_board_keeps_it_restricted_and_a_stranger_cannot_copy() {
    use wrapt_boards_api::AddBoardMember;
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let board = fx
        .service
        .create(
            &maya,
            CreateBoard {
                title: Some("Private".to_owned()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    fx.service
        .add_member(
            &maya,
            &board.key,
            AddBoardMember {
                principal: user(NOOR).as_uuid(),
                role: BoardRole::Viewer,
            },
        )
        .await
        .unwrap();
    let outsider = fx.cx_of(4).await;
    assert_eq!(
        fx.service
            .duplicate(&outsider, &board.key, DuplicateBoard::default())
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    // A viewer may copy; the copy is restricted to the viewer (now its owner) and the people
    // listed, with the original owner demoted to editor.
    let noor = fx.cx_of(NOOR).await;
    let copy = fx
        .service
        .duplicate(&noor, &board.key, DuplicateBoard::default())
        .await
        .unwrap();
    assert_eq!(copy.visibility, BoardVisibility::Restricted);
    let members = fx.service.members(&noor, &copy.key).await.unwrap();
    let role_of = |n: u128| {
        members
            .iter()
            .find(|m| m.principal == user(n).as_uuid())
            .map(|m| m.role)
    };
    assert_eq!(role_of(NOOR), Some(BoardRole::Owner));
    assert_eq!(role_of(MAYA), Some(BoardRole::Editor));
    fx.assert_mirrored(copy.id.as_uuid()).await;
}

#[tokio::test]
async fn paging_is_keyset_so_inserts_and_removals_between_pages_neither_repeat_nor_skip() {
    for sort in [
        BoardSort::Title,
        BoardSort::Created,
        BoardSort::Edited,
        BoardSort::Opened,
    ] {
        let fx = Fx::new().await;
        let maya = fx.cx_of(MAYA).await;
        let mut keys = Vec::new();
        for title in ["B1", "B3", "B5", "B7"] {
            keys.push(fx.board(MAYA, title).await.key);
            fx.clock.advance(jiff::SignedDuration::from_secs(1));
        }
        let page = |cursor: Option<String>| ListBoards {
            limit: Some(2),
            cursor,
            ..list(BoardFilter::All, sort)
        };
        let first = fx.service.list(&maya, page(None)).await.unwrap();
        let first_titles: Vec<String> = first.items.iter().map(|b| b.title.clone()).collect();
        let last_of_first = first_titles.last().unwrap().clone();
        let cursor = first.next_cursor.clone().expect("a next page");
        // Between the pages a board arrives at the front of every order and one of the
        // not-yet-seen boards is removed.
        fx.clock.advance(jiff::SignedDuration::from_secs(1));
        fx.board(MAYA, "B0").await;
        let remaining: Vec<&str> = ["B1", "B3", "B5", "B7"]
            .into_iter()
            .filter(|t| !first_titles.iter().any(|f| f == t))
            .collect();
        let gone = remaining[0];
        let gone_key = keys[["B1", "B3", "B5", "B7"]
            .iter()
            .position(|t| *t == gone)
            .unwrap()]
        .clone();
        fx.service.delete(&maya, &gone_key, None).await.unwrap();
        let second = fx.service.list(&maya, page(Some(cursor))).await.unwrap();
        let second_titles = titles(&second);
        assert!(
            !second_titles.contains(&last_of_first.as_str()) && !second_titles.contains(&"B0"),
            "{sort:?}: repeated a row: {second_titles:?}"
        );
        assert_eq!(
            second_titles.len(),
            1,
            "{sort:?}: the page after the removal holds the one board left: {second_titles:?}"
        );
        assert!(second.next_cursor.is_none(), "{sort:?}");
    }
}

#[tokio::test]
async fn a_cursor_is_bound_to_its_query_and_caller() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    for title in ["Alpha", "Beta", "Gamma"] {
        fx.board(MAYA, title).await;
    }
    let base = ListBoards {
        limit: Some(1),
        ..list(BoardFilter::All, BoardSort::Title)
    };
    let first = fx.service.list(&maya, base.clone()).await.unwrap();
    let cursor = first.next_cursor.unwrap();
    // The page size is not part of the query: a cursor continues with another limit.
    let again = fx
        .service
        .list(
            &maya,
            ListBoards {
                limit: Some(2),
                cursor: Some(cursor.clone()),
                ..base.clone()
            },
        )
        .await
        .unwrap();
    assert_eq!(titles(&again), ["Beta", "Gamma"]);
    let different = [
        (
            &maya,
            ListBoards {
                sort: BoardSort::Created,
                ..base.clone()
            },
        ),
        (
            &maya,
            ListBoards {
                filter: BoardFilter::Mine,
                ..base.clone()
            },
        ),
        (
            &maya,
            ListBoards {
                q: Some("a".to_owned()),
                ..base.clone()
            },
        ),
        (&noor, base.clone()),
    ];
    for (who, query) in different {
        let error = fx
            .service
            .list(
                who,
                ListBoards {
                    cursor: Some(cursor.clone()),
                    ..query.clone()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(error, BoardsError::CursorMismatch, "{query:?}");
    }
}
