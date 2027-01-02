//! The life of Boards as an installed plugin, on a server without plugins: installing, working,
//! several people on one board while the program ends, pauses, is updated and moves, and erasing a
//! person after it was removed.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CORE_ONLY=1`, `git`, `ssh-keygen` and, for the
//! updates, the Postgres tools in `WRAPT_TEST_PG_BIN`.

// A server with all plugins compiled in has Boards already.
#![cfg(not(feature = "bundled-plugins"))]
// The helpers are those of the example plugin, and not every one is needed here.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    clippy::too_many_lines
)]

#[path = "../../../../services/plugins/impl/tests/support/market.rs"]
mod market;
#[path = "../../../counters/tests/life/packages.rs"]
mod packages;
#[path = "../../../counters/tests/life/pages.rs"]
mod pages;
#[path = "../plugin/mod.rs"]
mod plugin;
#[path = "../../../counters/tests/life/target.rs"]
mod target;
#[path = "../../../counters/tests/life/world.rs"]
mod world;

mod away;
mod live;
mod update;
mod work;

use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_collab::contract::socket::Peer;
use yrs::{Any, GetString as _, Map as _, MapPrelim, Out, Transact as _, XmlFragmentPrelim};
use yrs::{XmlFragment as _, XmlTextPrelim};

use crate::world::{Who, World};

impl World {
    /// Makes a board and gives its key and its id.
    async fn board(&self, who: Who, title: &str) -> (String, Uuid) {
        // Somebody with all projects has to name one as soon as Wrapt keeps projects apart, and it
        // may start to do that at any restart.
        let wish = json!({"title": title, "project": "default"});
        let (status, board) = self.call_as(who, Method::POST, "/boards", wish).await;
        assert_eq!(status, 201, "{board}\n{}", self.log());
        let id = board["id"].as_str().unwrap().parse().unwrap();
        (board["key"].as_str().unwrap().to_owned(), id)
    }

    /// The title of a board, `None` while there is no answer.
    async fn title(&self, key: &str) -> Option<String> {
        let (status, board) = self
            .call(Method::GET, &format!("/boards/{key}"), Value::Null)
            .await;
        (status == 200).then(|| board["title"].as_str().unwrap().to_owned())
    }

    /// What Wrapt says about a record: its state.
    async fn state_of(&self, key: &str) -> String {
        let found = self.get(&format!("/refs:resolve?refs={key}")).await;
        found["items"][0]["state"].as_str().unwrap().to_owned()
    }

    async fn count(&self, sql: &str) -> i64 {
        self.one(sql).await
    }
}

/// Puts a sticky note on the board.
async fn sticky(page: &mut Peer, text: &str) {
    sticky_of(page, Who::Maya, text).await;
}

/// Puts a sticky note of `who` on the board.
async fn sticky_of(page: &mut Peer, who: Who, text: &str) {
    stickies_of(page, who, &[text]).await;
}

/// Puts sticky notes of `who` on the board with one change, as the editor in a browser does.
async fn stickies_of(page: &mut Peer, who: Who, texts: &[&str]) {
    let by = wrapt_identity::FIXTURE_PEOPLE[who as usize].id;
    let items = page.doc.get_or_insert_map("items");
    page.edit(|txn| {
        for text in texts {
            let id: String = Uuid::new_v4().simple().to_string()[..12].to_owned();
            let note = MapPrelim::from([
                ("t", Any::from("sticky")),
                ("z", Any::from("a0")),
                ("by", Any::from(format!("user:{by}"))),
            ]);
            let note = items.insert(txn, id, note);
            let place = Any::from_json("[10.0, 20.0, 160.0, 160.0, 0.0, null]").unwrap();
            note.insert(txn, "g", place);
            note.insert(txn, "s", MapPrelim::from([("c", Any::from("yellow"))]));
            let words = note.insert(txn, "tx", XmlFragmentPrelim::default());
            let words_in = [XmlTextPrelim::new(*text).into()];
            words.push_back(txn, yrs::XmlElementPrelim::new("paragraph", words_in));
        }
    })
    .await;
}

/// What the sticky notes on the board say, as a page shows them.
fn stickies(page: &Peer) -> Vec<String> {
    let items = page.doc.get_or_insert_map("items");
    let txn = page.doc.transact();
    let mut said: Vec<String> = items
        .iter(&txn)
        .filter_map(|(_, item)| match item {
            Out::YMap(item) => match item.get(&txn, "tx") {
                Some(Out::YXmlFragment(words)) => Some(words.get_string(&txn)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    said.sort();
    said
}
