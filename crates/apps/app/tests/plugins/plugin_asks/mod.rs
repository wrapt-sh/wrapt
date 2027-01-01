//! What a plugin that is a program of its own learns and changes through `/_core/v0`, path by path.
//!
//! The program is made up: the tests hold its key and send what they like, as a broken or hostile
//! one could. Its manifest says it is Tasks, and the Tasks of this build stand in for what such a
//! program registers. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod callers;
mod limits;
mod reads;
mod world;
mod writes;
