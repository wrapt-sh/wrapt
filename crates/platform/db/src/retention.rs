//! Batch deletes for retention (retention plan D8).
//!
//! Each module owns its tables (ADR-0002), so each module's housekeeping job calls this helper on
//! its own tables, with its own schema's role. The helper is a mechanism only: it knows nothing
//! about which table to purge, which horizon to use or what makes a row safe to delete. The
//! module states all of that in a [`Rule`].
//!
//! ```ignore
//! // In a module's housekeeping job (`SCHEMA` is the module's own schema):
//! const DEAD_LETTERS: Rule = Rule::new(SCHEMA, "dead_letter", "created_at")
//!     .only_where("resolved_at IS NOT NULL");
//! let report = DEAD_LETTERS
//!     .purge(db, cx, config.retention.events_dead_letter_days, None)
//!     .await?;
//! ```
//!
//! What a rule guarantees:
//!
//! * A horizon of **0 days keeps everything**: [`Rule::purge`] returns without a query.
//! * A row goes only when its timestamp column is **older than** `now - days` and the module's
//!   extra predicate holds. A younger row, a row with a NULL timestamp and a row the predicate
//!   rejects stay.
//! * One statement deletes **at most [`Rule::batch_size`] rows** (default [`BATCH`]), in its own
//!   short transaction that is retried after a serialization failure; rows locked by another
//!   transaction are skipped, not waited for. One call deletes at most [`MAX_BATCHES`] batches,
//!   and the report says whether more remain, so the next scheduled run continues.
//! * The oldest rows go first.
//!
//! A guard that depends on a bound (for example "its event is below the oldest retained outbox
//! event") is passed as the predicate text with `$3` and the value as a [`Bound`]; the predicate
//! text is a `&'static str` written in code, never built from data. Children that must go before
//! their parent are the caller's order of rules (children first), and a parent whose children
//! with a longer horizon still exist is the caller's predicate (`NOT EXISTS (...)`).
//!
//! The ordering column should be indexed; if a table has none, the module's migration adds one
//! (an expand-only change). Partitioned tables work: rows are addressed by `(tableoid, ctid)`.

use futures_core::future::BoxFuture;
use sqlx::AssertSqlSafe;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;

use crate::{Db, DbError, RetryPolicy, Schema, Transient, Tx, retry_tx};

/// The default number of rows one statement deletes.
pub const BATCH: i64 = 5_000;
/// The most batches one [`Rule::purge`] call runs, so a job ends in bounded time.
pub const MAX_BATCHES: u32 = 200;
/// The largest horizon: 100 years. The same ceiling as `wrapt_config::RetentionConfig::MAX_DAYS`.
pub const MAX_DAYS: u32 = 36_500;

/// A value the extra predicate refers to as `$3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// A timestamp, for example "the oldest retained partition".
    Timestamp(Timestamp),
    /// A number, for example a feed sequence.
    Int(i64),
}

/// Why a retention call failed.
#[derive(Debug, thiserror::Error)]
pub enum RetentionError {
    /// The rule is malformed (a bad identifier, or `$3` and the bound do not agree).
    #[error("the retention rule is not valid: {0}")]
    Rule(&'static str),
    /// The number of days is above [`MAX_DAYS`].
    #[error("the retention horizon of {0} days is out of range")]
    Days(u32),
    /// A database error.
    #[error(transparent)]
    Db(#[from] DbError),
}

impl Transient for RetentionError {
    fn transient_sqlstate(&self) -> Option<&str> {
        match self {
            Self::Db(error) => error.transient_sqlstate(),
            _ => None,
        }
    }
}

/// What one [`Rule::purge`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Purged {
    /// Rows deleted.
    pub deleted: u64,
    /// Batches run.
    pub batches: u32,
    /// The horizon was 0, so nothing was looked at.
    pub kept: bool,
    /// The call stopped at [`MAX_BATCHES`] with a full last batch: more rows may be due.
    pub more: bool,
}

/// One table's retention: where the rows are, which column dates them and what else must hold.
#[derive(Debug, Clone)]
pub struct Rule {
    schema: Schema,
    table: &'static str,
    column: &'static str,
    expr: Option<&'static str>,
    predicate: Option<&'static str>,
    batch: i64,
}

const fn identifier_ok(name: &str) -> bool {
    let b = name.as_bytes();
    if b.is_empty() || b.len() > 63 || !b[0].is_ascii_lowercase() {
        return false;
    }
    let mut i = 1;
    while i < b.len() {
        if !(b[i].is_ascii_lowercase() || b[i].is_ascii_digit() || b[i] == b'_') {
            return false;
        }
        i += 1;
    }
    true
}

impl Rule {
    /// A rule for `<schema>.<table>`, dated by `column` (a `timestamptz` column).
    ///
    /// # Panics
    /// When `table` or `column` is not `[a-z][a-z0-9_]*` of at most 63 bytes; in a `const` this is
    /// a compile error.
    #[must_use]
    pub const fn new(schema: Schema, table: &'static str, column: &'static str) -> Rule {
        assert!(
            identifier_ok(table) && identifier_ok(column),
            "invalid retention table or column name"
        );
        Rule {
            schema,
            table,
            column,
            expr: None,
            predicate: None,
            batch: BATCH,
        }
    }

    /// Also requires `predicate`, a SQL boolean over the table's own columns (for example
    /// `resolved_at IS NOT NULL`). It may use `$3`, the [`Bound`] passed to [`Rule::purge`] or
    /// [`Rule::delete_batch`]; `$1` and `$2` are taken.
    #[must_use]
    pub const fn only_where(mut self, predicate: &'static str) -> Rule {
        self.predicate = Some(predicate);
        self
    }

    /// Dates the rows by a SQL expression over the table's own columns instead of the column
    /// (for example `least(expires_at, coalesce(revoked_at, expires_at))`, the moment a credential
    /// ended). The expression is compared with the cutoff and used for the ordering, so an
    /// expression index on it keeps the scan cheap. A constant of the module, never user input.
    #[must_use]
    pub const fn dated_by(mut self, expr: &'static str) -> Rule {
        self.expr = Some(expr);
        self
    }

    /// Sets the batch size, from 1 to [`BATCH`] (5,000, the housekeeping ceiling).
    ///
    /// # Panics
    /// When `size` is below 1 or above [`BATCH`]; in a `const` this is a compile error.
    #[must_use]
    pub const fn batch(mut self, size: i64) -> Rule {
        assert!(
            size >= 1 && size <= BATCH,
            "a retention batch is between 1 and 5,000 rows"
        );
        self.batch = size;
        self
    }

    /// The most rows one statement deletes.
    #[must_use]
    pub const fn batch_size(&self) -> i64 {
        self.batch
    }

    /// The cutoff for a horizon: `None` for 0 days (keep), else `now - days`.
    ///
    /// # Errors
    /// [`RetentionError::Days`] above [`MAX_DAYS`].
    pub fn cutoff(now: Timestamp, days: u32) -> Result<Option<Timestamp>, RetentionError> {
        if days == 0 {
            return Ok(None);
        }
        if days > MAX_DAYS {
            return Err(RetentionError::Days(days));
        }
        let span = i64::from(days) * 86_400_000_000;
        now.as_microsecond()
            .checked_sub(span)
            .and_then(|us| Timestamp::from_microsecond(us).ok())
            .map(Some)
            .ok_or(RetentionError::Days(days))
    }

    fn check(&self, bound: Option<Bound>) -> Result<(), RetentionError> {
        let uses = self.predicate.is_some_and(|p| p.contains("$3"));
        match (uses, bound.is_some()) {
            (true, false) => Err(RetentionError::Rule(
                "the predicate uses $3 but no bound was given",
            )),
            (false, true) => Err(RetentionError::Rule(
                "a bound was given but the predicate has no $3",
            )),
            _ => Ok(()),
        }
    }

    /// The statement: delete one batch of the oldest due rows, skipping locked ones.
    #[must_use]
    pub fn delete_sql(&self) -> String {
        let (s, t) = (self.schema.name(), self.table);
        let c = self.expr.unwrap_or(self.column);
        let extra = self
            .predicate
            .map_or_else(String::new, |p| format!(" AND ({p})"));
        format!(
            "DELETE FROM {s}.{t} WHERE (tableoid, ctid) IN ( \
               SELECT tableoid, ctid FROM {s}.{t} WHERE {c} < $1{extra} \
               ORDER BY {c} LIMIT $2 FOR UPDATE SKIP LOCKED)"
        )
    }

    /// Deletes one batch inside `tx`: at most [`Rule::batch_size`] rows with the column older than
    /// `before` and the predicate true. Returns how many went.
    ///
    /// # Errors
    /// [`RetentionError::Rule`] when `$3` and `bound` disagree; a database error.
    pub async fn delete_batch(
        &self,
        tx: &mut Tx,
        before: Timestamp,
        bound: Option<Bound>,
    ) -> Result<u64, RetentionError> {
        self.check(bound)?;
        let sql = self.delete_sql();
        let query = sqlx::query(AssertSqlSafe(sql))
            .bind(before)
            .bind(self.batch);
        let query = match bound {
            None => query,
            Some(Bound::Timestamp(ts)) => query.bind(ts),
            Some(Bound::Int(n)) => query.bind(n),
        };
        let done = query.execute(&mut **tx).await.map_err(DbError::from)?;
        Ok(done.rows_affected())
    }

    /// Purges what is older than `days` (0 keeps everything): batches, each in its own
    /// transaction as the rule's schema role, until a batch is short or [`MAX_BATCHES`] ran.
    ///
    /// # Errors
    /// [`RetentionError::Days`], [`RetentionError::Rule`] or a database error. Batches already
    /// committed stay deleted.
    pub async fn purge(
        &self,
        db: &Db,
        cx: &Ctx,
        days: u32,
        bound: Option<Bound>,
    ) -> Result<Purged, RetentionError> {
        self.check(bound)?;
        let Some(before) = Self::cutoff(cx.now(), days)? else {
            return Ok(Purged {
                kept: true,
                ..Purged::default()
            });
        };
        let mut report = Purged::default();
        let full = u64::try_from(self.batch).unwrap_or(u64::MAX);
        while report.batches < MAX_BATCHES {
            let deleted = retry_tx(
                db,
                self.schema.clone(),
                cx,
                &RetryPolicy::default(),
                |tx: &mut Tx| -> BoxFuture<'_, Result<u64, RetentionError>> {
                    let rule = self.clone();
                    Box::pin(async move { rule.delete_batch(tx, before, bound).await })
                },
            )
            .await?;
            report.deleted += deleted;
            report.batches += 1;
            if deleted < full {
                return Ok(report);
            }
        }
        report.more = true;
        Ok(report)
    }
}
