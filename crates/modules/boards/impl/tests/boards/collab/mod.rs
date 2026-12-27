//! Integration tests of the Boards collaboration on a real Postgres database
//! (`WRAPT_TEST_DATABASE_URL`): the BD1a contract suite over Boards' store and authority, and
//! Boards' own tests of access, the normalizer, the flush hook and the document operations.

mod access;
mod contract;
mod plugin;
mod runtime;
mod support;
mod viewers;
