//! Pushes a `wrapt_authz::SqlFragment` onto a sqlx query (ADR-0009, ADR-0002).
//!
//! `wrapt-authz` is pure and returns parts; this layer-2 crate may use sqlx, so the conversion
//! to binds lives here.

use sqlx::{Postgres, QueryBuilder};
use wrapt_authz::{SqlFragment, SqlPart, SqlValue};

/// Pushes the fragment's text and one `push_bind` per value onto `qb`.
pub fn push(qb: &mut QueryBuilder<Postgres>, fragment: &SqlFragment) {
    for part in fragment.parts() {
        match part {
            SqlPart::Sql(text) => {
                qb.push(text.as_str());
            }
            SqlPart::Bind(SqlValue::Bool(b)) => {
                qb.push_bind(*b);
            }
            SqlPart::Bind(SqlValue::UuidArray(ids)) => {
                qb.push_bind(ids.clone());
            }
            SqlPart::Bind(SqlValue::TextArray(texts)) => {
                qb.push_bind(texts.clone());
            }
        }
    }
}
