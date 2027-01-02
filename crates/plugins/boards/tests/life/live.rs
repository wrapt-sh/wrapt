//! Two people on one board, through the real server and the real program.

use std::time::Duration;

use serde_json::json;
use uuid::Uuid;
use wrapt_collab::contract::socket::Peer;

use crate::pages::{an_attempt, back, listen, open, page, write_until_it_ends};
use crate::target::{Target, start, switch};
use crate::world::{Version, Who, World};
use crate::{stickies, sticky};

const MOMENT: Duration = Duration::from_millis(20);

/// Both pages show the same.
async fn same(one: &mut Peer, other: &mut Peer) {
    for _ in 0..200 {
        listen(one, MOMENT).await;
        listen(other, MOMENT).await;
        if stickies(one) == stickies(other) {
            return;
        }
    }
    panic!("{:?} and {:?}", stickies(one), stickies(other));
}

/// What a page shows that is opened now has every note that the pages were told is saved.
async fn has_all(world: &World, board: Uuid, notes: &[Vec<String>]) {
    let now = page(world, Who::Maya, board).await;
    let shown = stickies(&now).join("\n");
    for note in notes.iter().flatten() {
        assert!(shown.contains(note.trim_end()), "{note} is lost");
    }
}

/// Both put notes on the board until their sockets end, because of `event` a second later.
async fn while_they_write(
    maya: &mut Peer,
    tom: &mut Peer,
    name: &str,
    event: impl Future<Output = ()>,
) -> [Vec<String>; 2] {
    let (for_maya, for_tom) = (format!("m{name}"), format!("t{name}"));
    let (by_maya, by_tom, ()) = tokio::join!(
        write_until_it_ends(maya, &for_maya, sticky),
        write_until_it_ends(tom, &for_tom, sticky),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            event.await;
        }
    );
    println!("PHASE {name}: {} {} of {} {} end {:?} {:?}", by_maya.len(), by_tom.len(), maya.sent, tom.sent, maya.end, tom.end);
    if by_maya.is_empty() || by_tom.is_empty() { tokio::time::sleep(Duration::from_secs(1)).await; panic!("LOG {}", std::fs::read_dir(std::env::temp_dir()).is_ok()); }
    [by_maya, by_tom]
}

#[tokio::test(flavor = "multi_thread")]
async fn no_saved_note_is_lost_when_the_program_ends_pauses_or_is_updated() {
    let mut world = World::with_plugin().await;
    let (key, board) = world.board(Who::Maya, "Plan the release").await;
    let mut maya = page(&world, Who::Maya, board).await;
    let mut tom = page(&world, Who::Tom, board).await;
    tokio::join!(sticky(&mut maya, "milk"), sticky(&mut tom, "sugar"));
    tokio::join!(maya.await_saved(), tom.await_saved());
    same(&mut maya, &mut tom).await;
    assert_eq!(stickies(&maya).len(), 2);

    // The program ends in the middle of their work.
    let notes = while_they_write(&mut maya, &mut tom, "k", async {
        world.kill();
    })
    .await;
    has_all(&world, board, &notes).await;
    sticky(&mut maya, "honey").await;
    tokio::join!(
        back(&world, Who::Maya, &mut maya),
        back(&world, Who::Tom, &mut tom)
    );
    same(&mut maya, &mut tom).await;
    assert!(stickies(&tom).iter().any(|n| n.contains("honey")));

    // A pause for a copy of the instance: the pages hear that they should come back, and nothing
    // is saved until the plugin goes on.
    let id = an_attempt(&world).await;
    let freezer = world.app().freezer();
    let notes = while_they_write(&mut maya, &mut tom, "p", async {
        freezer.freeze(id).await.unwrap();
    })
    .await;
    assert_eq!((maya.end, tom.end), (Some(Some(1012)), Some(Some(1012))));
    assert_eq!(open(&world, Who::Maya).await.err(), Some(503));
    freezer.unfreeze(id).await.unwrap();
    has_all(&world, board, &notes).await;
    tokio::join!(
        back(&world, Who::Maya, &mut maya),
        back(&world, Who::Tom, &mut tom)
    );

    // A new version, whose tables change.
    world
        .publish(&[Version {
            number: "0.2.0",
            migration: Some("ALTER TABLE boards.doc_update ADD COLUMN reason text;"),
            ..Version::default()
        }])
        .await;
    let notes = while_they_write(&mut maya, &mut tom, "u", async {
        println!("PLUGINLOG\n{}", world.log());
        let (status, answer) = world.update("0.2.0").await;
        assert_eq!(status, 200, "{answer}\n{}", world.log());
    })
    .await;
    world.running().await;
    has_all(&world, board, &notes).await;
    tokio::join!(
        back(&world, Who::Maya, &mut maya),
        back(&world, Who::Tom, &mut tom)
    );
    same(&mut maya, &mut tom).await;

    // What the pages wrote is also on the board that an agent reads.
    world
        .until("the agent reads the last note", async || {
            let token = world.token(None).await;
            let read = json!({"key": key, "q": "honey"});
            let read = world.tool_with(&token, "boards_read_items", read).await;
            read.to_string().contains("honey").then_some(())
        })
        .await;
}

/// Two people write while the instance moves to another server, and go on there.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_takes_along_every_note_that_a_page_saw_as_saved() {
    let target = Target::new().await;
    let mut world = World::with_plugin_and(Some(target.hooks())).await;
    let (key, board) = world.board(Who::Maya, "Plan the release").await;
    let mut maya = page(&world, Who::Maya, board).await;
    let mut tom = page(&world, Who::Tom, board).await;
    target.connect(&world).await;
    let notes = while_they_write(&mut maya, &mut tom, "", async {
        start(&world, "ready").await;
    })
    .await;
    sticky(&mut maya, "honey").await;

    switch(&world, &target, false).await.cancel();
    world.hooks = None;
    world.arrive(target).await;
    world.running().await;
    assert_eq!(world.title(&key).await.unwrap(), "Plan the release");
    has_all(&world, board, &notes).await;
    tokio::join!(
        back(&world, Who::Maya, &mut maya),
        back(&world, Who::Tom, &mut tom)
    );
    same(&mut maya, &mut tom).await;
    assert!(stickies(&tom).iter().any(|n| n.contains("honey")));
    assert_eq!(world.board(Who::Tom, "Tell everybody").await.0, "B-2");
}

/// Somebody is taken off a board that is open.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_taken_off_a_board_loses_the_open_board() {
    let world = World::with_plugin().await;
    let (key, board) = world.board(Who::Maya, "Salaries").await;
    let tom = wrapt_identity::FIXTURE_PEOPLE[1].id;
    let only = json!({"visibility": "restricted"});
    let (status, answer) = world
        .call(reqwest::Method::PATCH, &format!("/boards/{key}"), only)
        .await;
    assert_eq!(status, 200, "{answer}");
    let member = json!({"principal": tom, "role": "editor"});
    world.post(&format!("/boards/{key}/members"), member).await;
    let mut by_tom = page(&world, Who::Tom, board).await;
    sticky(&mut by_tom, "sugar").await;
    by_tom.await_saved().await;

    let member = format!("/boards/{key}/members/{tom}");
    let (status, answer) = world
        .call(reqwest::Method::DELETE, &member, json!(null))
        .await;
    assert!(status < 300, "{answer}");
    by_tom
        .until(Duration::from_secs(5), |p| p.closed.is_some())
        .await;
    let (status, _) = world
        .call_as(
            Who::Tom,
            reqwest::Method::GET,
            &format!("/boards/{key}"),
            json!(null),
        )
        .await;
    assert_eq!(status, 404);
}
