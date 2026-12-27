//! The Notes module through the assembled HTTP app (WK2a C3/C4): the adapter mounts the routes,
//! registers the settings, the graph prefix and identity's membership provider, and browser
//! sessions exercise the spaces and members API. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod access;
mod client;
mod collab_access;
mod collab_kit;
mod collab_socket;
mod comments;
mod composed;
mod content;
mod edits;
mod files;
mod inbox;
mod kill_switch;
mod pages;
mod project_move;
mod project_scope;
mod proposals;
mod purge;
mod registration;
mod search;
mod seeding;
mod sharing;
mod space_replay;
mod spaces;
