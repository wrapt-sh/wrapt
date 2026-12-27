//! Optimistic concurrency (ADR-0003, ADR-0004, plan D10).
//!
//! Modules keep compile-checked SQL; [`finish_update`] interprets its result. The convention:
//!
//! ```sql
//! UPDATE <schema>.<table> SET …, version = version + 1, updated_at = now()
//! WHERE id = $1 AND ($2::int8 IS NULL OR version = $2)
//! RETURNING version
//! ```
//!
//! with `$2` the caller's expected version (`None` means last writer wins, which still bumps the
//! version). The query result goes to [`finish_update`], which returns the new version when a row
//! came back and works out why none did when it did not.
//!
//! ```
//! use wrapt_db::occ::VersionedTable;
//! const TASKS: VersionedTable = VersionedTable::new("tasks.task");
//! assert_eq!(TASKS.schema(), "tasks");
//! ```
//!
//! A bad literal fails the build:
//!
//! ```compile_fail
//! use wrapt_db::occ::VersionedTable;
//! const BAD: VersionedTable = VersionedTable::new("task");
//! ```

use sqlx::{AssertSqlSafe, query_scalar};
use uuid::Uuid;
use wrapt_core::{Version, VersionConflict};

use crate::{DbError, Tx};

/// Why a table name was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TableNameError {
    /// The name is not exactly `schema.table`.
    #[error("a versioned table is named `schema.table`")]
    NotQualified,
    /// The schema part is empty, too long or not `[a-z][a-z0-9_]*`.
    #[error("the schema part must match [a-z][a-z0-9_]* and be at most 55 bytes")]
    BadSchema,
    /// The table part is empty, too long or not `[a-z][a-z0-9_]*`.
    #[error("the table part must match [a-z][a-z0-9_]* and be at most 63 bytes")]
    BadTable,
}

/// A schema-qualified table that has `id` and `version` columns: `"<schema>.<table>"`, both parts
/// `[a-z][a-z0-9_]*`. Declare one per table as a constant; a bad literal fails the build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VersionedTable {
    qualified: &'static str,
    dot: usize,
}

const fn identifier_ok(bytes: &[u8], from: usize, to: usize, max: usize) -> bool {
    if to <= from || to - from > max || !bytes[from].is_ascii_lowercase() {
        return false;
    }
    let mut i = from + 1;
    while i < to {
        let c = bytes[i];
        if !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') {
            return false;
        }
        i += 1;
    }
    true
}

impl VersionedTable {
    /// A table from a `"schema.table"` literal.
    ///
    /// # Panics
    /// Panics when the name is malformed; in a `const` this is a compile error.
    #[must_use]
    pub const fn new(qualified: &'static str) -> VersionedTable {
        match Self::try_new(qualified) {
            Ok(table) => table,
            Err(_) => {
                panic!("invalid versioned table name: expected `schema.table` of [a-z][a-z0-9_]*")
            }
        }
    }

    /// A table from a `"schema.table"` literal.
    ///
    /// # Errors
    /// [`TableNameError`] naming the first rule the name breaks.
    pub const fn try_new(qualified: &'static str) -> Result<VersionedTable, TableNameError> {
        let bytes = qualified.as_bytes();
        let mut dot = None;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'.' {
                if dot.is_some() {
                    return Err(TableNameError::NotQualified);
                }
                dot = Some(i);
            }
            i += 1;
        }
        let Some(dot) = dot else {
            return Err(TableNameError::NotQualified);
        };
        if !identifier_ok(bytes, 0, dot, 55) {
            return Err(TableNameError::BadSchema);
        }
        if !identifier_ok(bytes, dot + 1, bytes.len(), 63) {
            return Err(TableNameError::BadTable);
        }
        Ok(VersionedTable { qualified, dot })
    }

    /// The schema part.
    #[must_use]
    pub fn schema(&self) -> &'static str {
        &self.qualified[..self.dot]
    }

    /// The table part.
    #[must_use]
    pub fn table(&self) -> &'static str {
        &self.qualified[self.dot + 1..]
    }

    /// The whole name, `schema.table`.
    #[must_use]
    pub const fn qualified(&self) -> &'static str {
        self.qualified
    }
}

/// Finishes an optimistic-concurrency update of row `id` in `table`.
///
/// `returned` is what the module's `UPDATE … RETURNING version` produced (see the module
/// documentation) and `expected` the version the caller sent, if any.
///
/// * `returned` is `Some(version)`: the update happened; returns it.
/// * `returned` is `None`: no row matched. The row is looked up (as the transaction's role):
///   present and `expected` given → [`DbError::VersionConflict`] with both versions; absent →
///   [`DbError::NotFound`]. (A row present while `expected` is `None` can only appear after the
///   update ran, by a concurrent insert; it is reported as not found, as the update saw it.)
///
/// # Errors
/// [`DbError::WrongSchema`] when `table` is not in the transaction's schema (checked first,
/// whatever `returned` is), the errors above, and any database error of the lookup.
pub async fn finish_update(
    tx: &mut Tx,
    table: VersionedTable,
    id: Uuid,
    expected: Option<Version>,
    returned: Option<Version>,
) -> Result<Version, DbError> {
    if table.schema() != tx.schema().name() {
        return Err(DbError::WrongSchema {
            table: table.qualified().to_owned(),
            schema: tx.schema().name().to_owned(),
        });
    }
    if let Some(version) = returned {
        return Ok(version);
    }
    // Both parts are validated identifiers, so quoting is enough.
    let lookup = format!(
        "SELECT version FROM \"{}\".\"{}\" WHERE id = $1",
        table.schema(),
        table.table()
    );
    let actual: Option<Version> = query_scalar(AssertSqlSafe(lookup))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    match (actual, expected) {
        (Some(actual), Some(expected)) => Err(DbError::VersionConflict(VersionConflict {
            expected,
            actual,
        })),
        _ => Err(DbError::NotFound),
    }
}
