//! The Boards module through the assembled HTTP app (plan BD1b task 10): the adapter mounts the
//! routes, registers the settings, the graph prefix, the events and the jobs, and browser
//! sessions exercise the REST API with every JSON answer checked against the generated OpenAPI
//! document. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

pub(crate) mod client;
mod comments;
mod folders;
mod journey;
mod polish;
mod registration;
