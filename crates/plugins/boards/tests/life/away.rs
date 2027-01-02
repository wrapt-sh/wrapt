//! Boards switched off, removed and purged: what it still answers for, and what is left.

use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_boards_api::{MAX_DOC_BYTES, MAX_TEXT_CHARS};
use wrapt_collab::contract::socket::Peer;
use wrapt_identity::FIXTURE_PEOPLE;
use yrs::updates::encoder::Encode as _;
use yrs::{Map as _, MapPrelim, MapRef, ReadTxn as _, Transact as _};

use crate::pages::{SOON, back, page};
use crate::plugin::ID;
use crate::world::{Who, World};
use crate::{stickies, stickies_of, sticky, sticky_of};

async fn switched(world: &World, how: &str) {
    world.post(&format!("/plugins/{ID}:{how}"), json!({})).await;
    world
        .until("the program stops", async || {
            world.pids().is_empty().then_some(())
        })
        .await;
}

/// Makes the board larger than people can make it, with a note that names `who`. Only an older
/// Wrapt or several large pastes at once leave such a board; people can read it and not change it.
async fn is_too_large(world: &World, board: Uuid, who: &str) {
    let doc = yrs::Doc::new();
    let items = doc.get_or_insert_map("items");
    let filler = "x".repeat(1024 * 1024);
    let mut txn = doc.transact_mut();
    for n in 0..=MAX_DOC_BYTES / filler.len() + 1 {
        let item: MapRef = items.insert(&mut txn, format!("filler{n:06}"), MapPrelim::default());
        item.insert(&mut txn, "t", "sticky");
        let data: MapRef = item.insert(&mut txn, "d", MapPrelim::default());
        let note = if n == 0 { who } else { &filler };
        data.insert(&mut txn, "note", note);
    }
    drop(txn);
    let txn = doc.transact();
    let state = txn.encode_state_as_update_v1(&yrs::StateVector::default());
    assert!(state.len() > MAX_DOC_BYTES);
    sqlx::query(
        "INSERT INTO boards.doc_snapshot (doc_id, upto_seq, state, state_vector, created_at) \
         VALUES ($1, 0, $2, $3, now()) ON CONFLICT (doc_id) DO UPDATE \
         SET state = EXCLUDED.state, state_vector = EXCLUDED.state_vector",
    )
    .bind(board)
    .bind(zstd::bulk::compress(&state, 3).unwrap())
    .bind(txn.state_vector().encode_v1())
    .execute(world.test.admin())
    .await
    .unwrap();
}

/// Whether the stored board says `word`.
async fn says(world: &World, board: Uuid, word: &str) -> bool {
    let state: Vec<u8> =
        sqlx::query_scalar("SELECT state FROM boards.doc_snapshot WHERE doc_id = $1")
            .bind(board)
            .fetch_one(world.test.admin())
            .await
            .unwrap();
    let state = zstd::stream::decode_all(state.as_slice()).unwrap();
    state.windows(word.len()).any(|w| w == word.as_bytes())
}

#[tokio::test(flavor = "multi_thread")]
async fn while_boards_is_off_it_answers_for_people_and_its_keys_say_that_it_is_not_there() {
    let world = World::with_plugin().await;
    let (key, board) = world.board(Who::Tom, "Tom's plan for the release").await;
    let mut by_tom = page(&world, Who::Tom, board).await;
    sticky_of(&mut by_tom, Who::Tom, "Ask the printer").await;
    by_tom.await_saved().await;
    switched(&world, "disable").await;
    by_tom.until(SOON, |p| p.end.is_some()).await;
    for path in ["/boards", "/board-folders"] {
        let (status, off) = world.call(Method::GET, path, Value::Null).await;
        assert_eq!(status, 404, "{off}");
        assert_eq!(off["module_code"], "plugin_unavailable", "{off}");
    }
    assert_eq!(world.state_of(&key).await, "unavailable");

    let request = world.privacy(json!({"request_type": "access"})).await;
    let export = world.get(&format!("{request}/export")).await.to_string();
    assert!(export.contains("Tom's plan for the release"), "{export}");
    assert!(export.contains("Ask the printer"), "{export}");

    world
        .post(&format!("/plugins/{ID}:enable"), json!({}))
        .await;
    world.running().await;
    assert!(world.title(&key).await.is_some());
    assert_eq!(world.state_of(&key).await, "active");
    back(&world, Who::Tom, &mut by_tom).await;
    assert_eq!(stickies(&by_tom).len(), 1);
}

/// What Boards holds about Tom, as the administrator gets it: the titles of his boards, how many
/// bytes the largest of them takes, and how many she may not see.
async fn export_of_tom(world: &World) -> (Vec<String>, usize, Value) {
    let request = world.privacy(json!({"request_type": "access"})).await;
    let export = world.get(&format!("{request}/export")).await;
    let modules = export["modules"].as_array().unwrap();
    let boards = modules.iter().find(|m| m["module"] == "boards").unwrap();
    let rows = boards["sections"][0]["rows"].as_array().unwrap();
    let title = |row: &Value| row["data"]["title"].as_str().unwrap().to_owned();
    let largest = rows.iter().map(|row| row.to_string().len()).max();
    let titles = rows.iter().map(title).collect();
    (titles, largest.unwrap(), export["withheld"].clone())
}

/// Everything of one person can be far more than another answer of a program may have, and already
/// one board can. Who may see a board travels with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_export_arrives_whole_also_when_boards_was_removed() {
    let world = World::with_plugin().await;
    let (_, large) = world.board(Who::Tom, "Everything of last year").await;
    let mut by_tom = page(&world, Who::Tom, large).await;
    let long = "x".repeat(MAX_TEXT_CHARS);
    for _ in 0..6 {
        stickies_of(&mut by_tom, Who::Tom, &[long.as_str(); 100]).await;
        by_tom.await_saved().await;
    }
    let his = json!({"title": "Only for me", "project": "default", "visibility": "restricted"});
    let (status, answer) = world.call_as(Who::Tom, Method::POST, "/boards", his).await;
    assert_eq!(status, 201, "{answer}");
    for removed in [false, true] {
        if removed {
            switched(&world, "remove").await;
        }
        let (titles, largest, withheld) = export_of_tom(&world).await;
        assert_eq!(titles, ["Everything of last year"], "removed: {removed}");
        assert!(largest > 10 * 1024 * 1024, "{largest}");
        assert_eq!(withheld[0]["store"], "boards.board", "{withheld}");
        assert_eq!(withheld[0]["count"], 1, "{withheld}");
    }
}

/// Fills the board with 600 long texts that are full of `name`.
async fn is_full_of(page: &mut Peer, name: &str) {
    let text = format!("{name} ").repeat(MAX_TEXT_CHARS / (name.len() + 1));
    for _ in 0..10 {
        stickies_of(page, Who::Maya, &[text.trim_end(); 60]).await;
    }
    page.await_saved().await;
}

/// A short name becomes a longer word, so an erasure can write more than one row of the database
/// takes. It works all the same, also when Boards was removed, and the board still opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_fills_a_large_board_is_erased() {
    let world = World::with_plugin().await;
    let mut boards = Vec::new();
    for name in ["Ada", "Bob"] {
        let (_, board) = world.board(Who::Maya, "Who was there").await;
        let mut open = page(&world, Who::Maya, board).await;
        is_full_of(&mut open, name).await;
        boards.push((name, board, open));
    }
    let gone = |said: &[String], name: &str| {
        said.len() == 600
            && said
                .iter()
                .all(|s| s.contains("[erased]") && !s.contains(name))
    };
    for (at, (name, board, mut open)) in boards.into_iter().enumerate() {
        if at == 1 {
            switched(&world, "remove").await;
        }
        let erasure = json!({"request_type": "erasure", "erase_mode": "pseudonymize"});
        world.privacy_of(json!({"names": [name]}), erasure).await;
        if at == 0 {
            open.until(SOON, |p| gone(&stickies(p), name)).await;
            assert!(open.end.is_none(), "{:?}", open.end);
            let anew = page(&world, Who::Tom, board).await;
            assert!(gone(&stickies(&anew), name));
        }
        let left = format!(
            "SELECT count(*) FROM boards.doc_update \
             WHERE doc_id = '{board}' AND position('{name}'::bytea IN update) > 0"
        );
        assert_eq!(world.count(&left).await, 0, "{name}");
        assert!(!says(&world, board, name).await, "{name}");
        assert!(says(&world, board, "[erased]").await, "{name}");
    }
}

/// Removed, it forgets a person with its own document engine: in a live board of somebody else,
/// and in a board that is too large to be changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_boards_forgets_a_person_and_a_purge_leaves_nothing() {
    let mut world = World::with_plugin().await;
    let tom = &FIXTURE_PEOPLE[1];
    let title = format!("Ask {} about the release", tom.email);
    let (key, board) = world.board(Who::Maya, &title).await;
    let mut by_tom = page(&world, Who::Tom, board).await;
    sticky(&mut by_tom, &format!("{} brings the cake", tom.email)).await;
    by_tom.await_saved().await;
    let (_, large) = world.board(Who::Maya, "Everything of last year").await;
    is_too_large(&world, large, &format!("Ask {}", tom.email)).await;
    world
        .until("the search knows the board", async || {
            let known = "SELECT EXISTS (SELECT 1 FROM search.document WHERE module = 'boards')";
            world.is(known).await.then_some(())
        })
        .await;
    switched(&world, "remove").await;
    world.restart().await;
    assert_eq!(world.plugin().await["state"], "maintenance");

    let named = format!(
        "SELECT (SELECT count(*) FROM boards.board WHERE title LIKE '%{0}%') \
              + (SELECT count(*) FROM graph.entity WHERE title LIKE '%{0}%') \
              + (SELECT count(*) FROM boards.doc_update WHERE position('{0}'::bytea IN update) > 0)",
        tom.email
    );
    assert!(world.count(&named).await >= 2);
    assert!(says(&world, large, &tom.email).await);
    let erasure = json!({"request_type": "erasure", "erase_mode": "pseudonymize"});
    world.privacy(erasure).await;
    assert_eq!(world.count(&named).await, 0);
    assert!(!says(&world, large, &tom.email).await);
    assert!(says(&world, large, "Ask ").await);

    let purge = format!("/plugins/{ID}:purge");
    let purged = world.post(&purge, json!({"confirm": ID})).await;
    assert_eq!(purged["state"], "purged", "{purged}");
    for (what, sql) in [
        (
            "the schema",
            "SELECT count(*) FROM pg_namespace WHERE nspname = 'boards'",
        ),
        (
            "jobs",
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'boards.%'",
        ),
        (
            "schedules",
            "SELECT count(*) FROM jobs.schedule WHERE kind LIKE 'boards.%'",
        ),
        (
            "places in the feed",
            "SELECT count(*) FROM events.consumer WHERE name LIKE 'boards.%'",
        ),
        (
            "what the search finds",
            "SELECT count(*) FROM search.document WHERE module = 'boards'",
        ),
        (
            "a title",
            "SELECT count(*) FROM graph.entity WHERE module = 'boards' AND title <> ''",
        ),
        (
            "Inbox items",
            "SELECT count(*) FROM shell.inbox_item WHERE type_id LIKE 'boards.%'",
        ),
    ] {
        assert_eq!(world.count(sql).await, 0, "{what} is still there");
    }
    assert_eq!(world.state_of(&key).await, "unavailable");

    // Installed again it starts empty, and no key is given out a second time.
    let (status, installed) = world.install(crate::plugin::VERSION).await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
    world.running().await;
    assert_ne!(world.board(Who::Maya, "Begin again").await.0, key);
}
