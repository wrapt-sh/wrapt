//! The Outreach send endpoint and the Sent list through the assembled app with a fake Google on
//! loopback (ML1b T2): the happy path, idempotency, every failure mapping of the send state
//! machine, the principal rules, the list and the kill switch, with every 2xx JSON answer checked
//! against the generated OpenAPI document. Needs `WRAPT_TEST_DATABASE_URL`. Google is never
//! contacted.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod client;
mod drafts;
mod list;
mod logs;
mod principals;
mod producers;
mod recovery;
mod review;
mod send;
