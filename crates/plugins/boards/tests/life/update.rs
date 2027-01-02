//! The versions of Wrapt that Boards is for, and the way back from a version that does not work.

use crate::pages::{back, page, write_until_it_ends};
use crate::plugin::VERSION;
use crate::world::{Version, Who, World};
use crate::{stickies, sticky};

const TIES: &str = "SELECT count(*) FROM pg_constraint c JOIN pg_class t ON t.oid = c.conrelid \
     JOIN pg_namespace n ON n.oid = t.relnamespace WHERE n.nspname = 'boards'";

#[tokio::test(flavor = "multi_thread")]
async fn a_wrapt_before_0_2_refuses_boards_and_says_which_one_it_needs() {
    let mut world = World::of_release("0.1.9").await;
    world.publish(&[Version::default()]).await;
    let (status, refused) = world.plan(VERSION).await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["module_code"], "version_incompatible", "{refused}");
    let sentence = "boards 0.1.0 needs Wrapt >=0.2.0. This is Wrapt 0.1.9.";
    assert_eq!(refused["detail"], sentence, "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_failed_update_the_old_version_has_every_note_again() {
    let mut world = World::with_plugin().await;
    let (key, board) = world.board(Who::Maya, "Plan the release").await;
    let ties = world.count(TIES).await;
    assert!(ties > 0);
    let mut maya = page(&world, Who::Maya, board).await;
    let broken = Version {
        number: "1.0.0",
        // The old version cannot read this table any more.
        oldest: "1.0.0",
        migration: Some("ALTER TABLE boards.board RENAME COLUMN title TO name;"),
        script: Some("echo 'a broken release' >&2; exit 1"),
        ..Version::default()
    };
    world.publish(&[broken]).await;
    let (notes, ()) = tokio::join!(write_until_it_ends(&mut maya, "m", sticky), async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let (status, answer) = world.update("1.0.0").await;
        assert!((400..600).contains(&status), "{status} {answer}");
        assert!(answer.to_string().contains("a broken release"), "{answer}");
    });
    assert!(!notes.is_empty());
    world.running().await;
    let plugin = world.plugin().await;
    assert_eq!(plugin["program"]["version"], VERSION, "{plugin}");
    assert_eq!(world.title(&key).await.unwrap(), "Plan the release");
    assert_eq!(world.count(TIES).await, ties);
    let shown = stickies(&page(&world, Who::Maya, board).await).join("\n");
    for note in &notes {
        assert!(shown.contains(note.trim_end()), "{note} is lost");
    }
    back(&world, Who::Maya, &mut maya).await;
}
