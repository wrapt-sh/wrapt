//! The first answer to every call that writes, for a repeat with the same key.
//!
//! An answer can get lost after the plugin did the work, when its program or the server stops in
//! that moment. The server then asks again with the same key, and gets this answer. What is left:
//! a program that ends between its work and keeping the answer does the work again when the call is
//! repeated after [`LOST`], as the server does with its own calls.
//!
//! The table lies in the plugin's own schema, so it survives a restart of the program and goes
//! with the plugin's data. The runtime creates it, not the plugin's migrations.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::response::Response;
use http::header::{CONTENT_TYPE, ETAG, LOCATION};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use jiff::SignedDuration;
use sha2::{Digest as _, Sha256};
use sqlx::AssertSqlSafe;
use sqlx::types::Json;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, DbError, Schema, Tx};
use wrapt_plugin_link::wire::{FIRST, RECORDS, REPEAT, SHOWN_ONCE};

/// After this time a call without an answer is taken for one that ended with its program.
const LOST: SignedDuration = SignedDuration::from_secs(60);
/// How long an answer is kept.
const KEPT: SignedDuration = SignedDuration::from_hours(24);
/// How often old answers are deleted.
pub(crate) const TIDY: Duration = Duration::from_secs(10 * 60);
/// A longer body is not kept: a repeat only hears that the call was done.
const MAX_BODY: usize = 1024 * 1024;
/// The headers that are kept.
const HEADERS: [HeaderName; 4] = [
    CONTENT_TYPE,
    ETAG,
    LOCATION,
    HeaderName::from_static(RECORDS),
];

#[derive(Debug, Clone)]
pub(crate) struct Replies {
    db: Db,
    schema: Schema,
}

/// A call as its repeat must be: the same method, target, body, and rights of the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fingerprint(Vec<u8>);

impl Fingerprint {
    pub(crate) fn of(parts: &[&[u8]]) -> Self {
        let mut hash = Sha256::new();
        for part in parts {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        Self(hash.finalize().to_vec())
    }
}

/// An answer as it is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Kept {
    status: StatusCode,
    headers: BTreeMap<String, String>,
    /// Missing when the body must not or cannot be kept.
    body: Option<String>,
}

impl Kept {
    /// `None` for a failure of the moment: that is not a result, and the next attempt runs again.
    pub(crate) fn of(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Option<Self> {
        if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
            return None;
        }
        let body = std::str::from_utf8(body)
            .ok()
            .filter(|body| body.len() <= MAX_BODY && !headers.contains_key(SHOWN_ONCE))
            .map(str::to_owned);
        let headers = HEADERS
            .iter()
            .filter_map(|name| {
                let value = headers.get(name)?.to_str().ok()?;
                Some((name.as_str().to_owned(), value.to_owned()))
            })
            .collect();
        Some(Self {
            status,
            headers,
            body,
        })
    }

    /// The answer for a repeat, which says that it is one.
    pub(crate) fn answer(self) -> Response {
        let known = self.body.is_some();
        let mut response = Response::new(self.body.unwrap_or_default().into());
        *response.status_mut() = self.status;
        let headers = response.headers_mut();
        for (name, value) in &self.headers {
            if let (Ok(name), Ok(value)) =
                (HeaderName::try_from(name), HeaderValue::from_str(value))
            {
                headers.insert(name, value);
            }
        }
        headers.insert(REPEAT, HeaderValue::from_static(FIRST));
        if !known {
            headers.insert(SHOWN_ONCE, HeaderValue::from_static("true"));
        }
        response
    }
}

/// What to do with a call.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    /// It is new: do it and keep the answer.
    New,
    /// It was done: answer this.
    Done(Kept),
    /// The first attempt still runs.
    Running,
    /// The key belongs to another call.
    Other,
}

type Row = (
    Vec<u8>,
    Option<i32>,
    Option<Json<BTreeMap<String, String>>>,
    Option<String>,
);

impl Replies {
    pub(crate) const fn new(db: Db, schema: Schema) -> Self {
        Self { db, schema }
    }

    fn sql(&self, text: &str) -> AssertSqlSafe<String> {
        // A schema name holds lower-case letters, digits and underscores only.
        AssertSqlSafe(text.replace("$schema", self.schema.name()))
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, DbError> {
        Tx::begin(&self.db, self.schema.clone(), cx).await
    }

    /// Creates the table when it is missing and deletes old answers.
    pub(crate) async fn prepare(&self, cx: &Ctx) -> Result<(), DbError> {
        let mut tx = self.begin(cx).await?;
        sqlx::query(self.sql(
            "CREATE TABLE IF NOT EXISTS $schema.wrapt_reply (\
               key text PRIMARY KEY, request bytea NOT NULL, status integer, headers jsonb, \
               body text, at timestamptz NOT NULL)",
        ))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.tidy(cx).await
    }

    /// Deletes old answers.
    pub(crate) async fn tidy(&self, cx: &Ctx) -> Result<(), DbError> {
        let mut tx = self.begin(cx).await?;
        sqlx::query(self.sql("DELETE FROM $schema.wrapt_reply WHERE at < $1"))
            .bind(before(cx.now(), KEPT))
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// Deletes the answers that hold one of these texts, because a person is erased.
    pub(crate) async fn erase(&self, cx: &Ctx, like: &[String]) -> Result<(), DbError> {
        let mut tx = self.begin(cx).await?;
        sqlx::query(self.sql(
            "DELETE FROM $schema.wrapt_reply WHERE body ILIKE ANY ($1) OR headers::text ILIKE ANY ($1)",
        ))
        .bind(like)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    pub(crate) async fn claim(
        &self,
        cx: &Ctx,
        key: &str,
        call: &Fingerprint,
    ) -> Result<Claim, DbError> {
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let new = sqlx::query(self.sql(
            "INSERT INTO $schema.wrapt_reply AS r (key, request, at) VALUES ($1, $2, $3) \
             ON CONFLICT (key) DO UPDATE SET at = $3 \
             WHERE r.status IS NULL AND r.request = $2 AND r.at < $4",
        ))
        .bind(key)
        .bind(&call.0)
        .bind(now)
        .bind(before(now, LOST))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let claim = if new == 1 {
            Claim::New
        } else {
            let (first, status, headers, body): Row = sqlx::query_as(self.sql(
                "SELECT request, status, headers, body FROM $schema.wrapt_reply WHERE key = $1",
            ))
            .bind(key)
            .fetch_one(&mut *tx)
            .await?;
            let status = status
                .and_then(|s| u16::try_from(s).ok())
                .and_then(|s| StatusCode::from_u16(s).ok());
            match status {
                _ if first != call.0 => Claim::Other,
                Some(status) => Claim::Done(Kept {
                    status,
                    headers: headers.map(|Json(h)| h).unwrap_or_default(),
                    body,
                }),
                None => Claim::Running,
            }
        };
        tx.commit().await?;
        Ok(claim)
    }

    /// Keeps the answer; `None` forgets the call, so it can be tried again.
    pub(crate) async fn finish(
        &self,
        cx: &Ctx,
        key: &str,
        answer: Option<&Kept>,
    ) -> Result<(), DbError> {
        let mut tx = self.begin(cx).await?;
        match answer {
            Some(kept) => {
                sqlx::query(self.sql(
                    "UPDATE $schema.wrapt_reply SET status = $2, headers = $3, body = $4 \
                     WHERE key = $1",
                ))
                .bind(key)
                .bind(i32::from(kept.status.as_u16()))
                .bind(Json(&kept.headers))
                .bind(&kept.body)
                .execute(&mut *tx)
                .await?;
            }
            None => {
                sqlx::query(self.sql("DELETE FROM $schema.wrapt_reply WHERE key = $1"))
                    .bind(key)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await
    }
}

fn before(now: Timestamp, by: SignedDuration) -> Timestamp {
    now.as_jiff()
        .checked_sub(by)
        .map_or(now, Timestamp::from_jiff)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(list: &[(&'static str, &'static str)]) -> HeaderMap {
        list.iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    #[test]
    fn a_repeat_gets_the_first_answer_and_hears_that_it_is_one() {
        let first = headers(&[
            ("location", "/api/v1/counters/CNT-1"),
            ("set-cookie", "a=b"),
        ]);
        let kept = Kept::of(StatusCode::CREATED, &first, b"{}").unwrap();
        let answer = kept.answer();
        assert_eq!(answer.status(), StatusCode::CREATED);
        assert_eq!(answer.headers()[LOCATION], "/api/v1/counters/CNT-1");
        assert_eq!(answer.headers()[REPEAT], FIRST);
        assert!(!answer.headers().contains_key("set-cookie"));
        assert!(!answer.headers().contains_key(SHOWN_ONCE));
    }

    #[test]
    fn a_secret_is_not_kept_and_a_failure_of_the_moment_is_no_answer() {
        let secret = headers(&[(SHOWN_ONCE, "true")]);
        let kept = Kept::of(StatusCode::CREATED, &secret, b"{\"token\": \"t\"}").unwrap();
        assert_eq!(kept.body, None);
        assert_eq!(kept.answer().headers()[SHOWN_ONCE], "true");
        for status in [
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::TOO_MANY_REQUESTS,
        ] {
            assert_eq!(Kept::of(status, &HeaderMap::new(), b""), None);
        }
    }

    #[test]
    fn a_call_is_the_same_only_with_the_same_parts() {
        let call = Fingerprint::of(&[b"POST", b"/a"]);
        assert_eq!(call, Fingerprint::of(&[b"POST", b"/a"]));
        assert_ne!(call, Fingerprint::of(&[b"POST/", b"a"]));
    }
}
