//! [`DbError`]: what a database call can fail with, mapped to error codes (plan D11).

use std::fmt;

use wrapt_core::{ErrorCode, HasErrorCode, VersionConflict};

/// Why the database could not be used right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    /// No connection became free within the acquire timeout.
    PoolTimeout,
    /// The pool is closed.
    PoolClosed,
    /// Connecting to the server or talking to it failed.
    Connection,
    /// A statement ran longer than its statement timeout (SQLSTATE 57014).
    StatementTimeout,
    /// The server refused or ended the session (SQLSTATE class 08, `57P01`..`57P03`, `53300`).
    ServerRefused,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PoolTimeout => "no connection became available in time",
            Self::PoolClosed => "the connection pool is closed",
            Self::Connection => "the connection failed",
            Self::StatementTimeout => "a statement exceeded its timeout",
            Self::ServerRefused => "the server refused or ended the session",
        })
    }
}

/// A database failure. Every variant maps to an [`ErrorCode`] through [`HasErrorCode`]:
///
/// | Variant | Code |
/// |---|---|
/// | [`Unavailable`](DbError::Unavailable) | `service_unavailable` |
/// | [`VersionConflict`](DbError::VersionConflict) | `version_conflict` |
/// | [`NotFound`](DbError::NotFound) | `not_found` |
/// | [`Conflict`](DbError::Conflict) | `conflict` |
/// | everything else | `internal` |
///
/// `Display` never contains the database URL, a password or a row value: it names the kind of
/// failure, the schema or constraint, and the SQLSTATE. `Debug` also shows the underlying sqlx
/// error, for logs and test output.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// The database is unavailable (pool timeout, connection failure, statement timeout).
    #[error("the database is unavailable: {reason}")]
    Unavailable {
        /// What happened.
        reason: Unavailable,
        /// The underlying error (not part of `Display`).
        error: sqlx::Error,
    },
    /// The row's version is not the one the caller expected.
    #[error(transparent)]
    VersionConflict(#[from] VersionConflict),
    /// No such row.
    #[error("not found")]
    NotFound,
    /// A unique constraint was violated (SQLSTATE 23505).
    #[error("conflict: unique constraint {}", constraint.as_deref().unwrap_or("(unnamed)"))]
    Conflict {
        /// The constraint's name, when the server reported one.
        constraint: Option<String>,
        /// The underlying error (not part of `Display`).
        error: sqlx::Error,
    },
    /// The role lacks a privilege (SQLSTATE 42501). A bug in the caller, so `internal`.
    #[error("permission denied (SQLSTATE 42501)")]
    PermissionDenied {
        /// The underlying error (not part of `Display`).
        error: sqlx::Error,
    },
    /// `Tx::begin` could not switch to the schema's role.
    #[error("could not begin a transaction as the role of schema `{schema}`")]
    RoleSwitch {
        /// The schema whose role was requested.
        schema: String,
        /// The underlying error (not part of `Display`).
        error: sqlx::Error,
    },
    /// A delegated scope was refused (`Tx::delegated`): the transaction is already inside one, is
    /// not a caller the delegation was issued for, or is poisoned or failed. A bug in the caller or
    /// the wiring, so `internal`.
    #[error("delegated scope refused: {reason}")]
    Delegation {
        /// Why, in words that name no value.
        reason: &'static str,
    },
    /// A table was used in a transaction of another schema.
    #[error("table `{table}` is not in the transaction's schema `{schema}`")]
    WrongSchema {
        /// The table, `schema.table`.
        table: String,
        /// The transaction's schema.
        schema: String,
    },
    /// The database configuration cannot be used. The value is never shown.
    #[error("the database configuration is not valid: {reason}")]
    Config {
        /// What is wrong.
        reason: &'static str,
    },
    /// The pool sizes of the configuration add up to more than `[db] connections_budget`.
    #[error(
        "the database configuration is not valid: the pools add up to {configured} connections (main, lookup, listener, DDL and plugin pools), over the budget of {budget}; lower a pool size or raise connections_budget"
    )]
    ConnectionBudget {
        /// The sum of the configured pool sizes.
        configured: u32,
        /// `[db] connections_budget`.
        budget: u32,
    },
    /// Any other database error.
    #[error("database error{}", sqlstate_suffix(.sqlstate.as_deref()))]
    Internal {
        /// The SQLSTATE when the server reported one.
        sqlstate: Option<String>,
        /// The underlying error (not part of `Display`).
        error: sqlx::Error,
    },
}

fn sqlstate_suffix(code: Option<&str>) -> String {
    code.map_or_else(String::new, |c| format!(" (SQLSTATE {c})"))
}

/// What an sqlx error means, computed from a borrow so the error can then be moved.
enum Class {
    Unavailable(Unavailable),
    Conflict(Option<String>),
    Permission,
    Other(Option<String>),
}

fn classify(error: &sqlx::Error) -> Class {
    match error {
        sqlx::Error::PoolTimedOut => Class::Unavailable(Unavailable::PoolTimeout),
        sqlx::Error::PoolClosed | sqlx::Error::WorkerCrashed => {
            Class::Unavailable(Unavailable::PoolClosed)
        }
        sqlx::Error::Io(_) | sqlx::Error::Tls(_) => Class::Unavailable(Unavailable::Connection),
        sqlx::Error::Database(db) => {
            let code = db.code().map(std::borrow::Cow::into_owned);
            match code.as_deref() {
                Some("57014") => Class::Unavailable(Unavailable::StatementTimeout),
                Some("23505") => Class::Conflict(db.constraint().map(str::to_owned)),
                Some("42501") => Class::Permission,
                Some(c)
                    if c.starts_with("08")
                        || matches!(c, "57P01" | "57P02" | "57P03" | "53300") =>
                {
                    Class::Unavailable(Unavailable::ServerRefused)
                }
                _ => Class::Other(code),
            }
        }
        _ => Class::Other(None),
    }
}

impl DbError {
    /// Classifies an sqlx error by its kind and SQLSTATE (plan D11).
    #[must_use]
    pub fn from_sqlx(error: sqlx::Error) -> Self {
        match classify(&error) {
            Class::Unavailable(reason) => Self::Unavailable { reason, error },
            Class::Conflict(constraint) => Self::Conflict { constraint, error },
            Class::Permission => Self::PermissionDenied { error },
            Class::Other(sqlstate) => Self::Internal { sqlstate, error },
        }
    }
}

fn sqlx_sqlstate(error: &sqlx::Error) -> Option<&str> {
    match error {
        sqlx::Error::Database(db) => db
            .try_downcast_ref::<sqlx::postgres::PgDatabaseError>()
            .map(sqlx::postgres::PgDatabaseError::code),
        _ => None,
    }
}

impl DbError {
    /// The SQLSTATE the server reported, when this error carries one.
    ///
    /// Present for [`Internal`](DbError::Internal), [`Conflict`](DbError::Conflict),
    /// [`PermissionDenied`](DbError::PermissionDenied), [`RoleSwitch`](DbError::RoleSwitch) and
    /// [`Unavailable`](DbError::Unavailable) when the server sent a code.
    #[must_use]
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::Internal { sqlstate, .. } => sqlstate.as_deref(),
            Self::Conflict { .. } => Some("23505"),
            Self::PermissionDenied { .. } => Some("42501"),
            Self::RoleSwitch { error, .. } | Self::Unavailable { error, .. } => {
                sqlx_sqlstate(error)
            }
            Self::VersionConflict(_)
            | Self::NotFound
            | Self::WrongSchema { .. }
            | Self::Delegation { .. }
            | Self::ConnectionBudget { .. }
            | Self::Config { .. } => None,
        }
    }

    /// Whether the transaction failed in a way that running it again can fix: `40001`
    /// (serialization failure) or `40P01` (deadlock detected).
    #[must_use]
    pub fn is_transient_conflict(&self) -> bool {
        matches!(self.sqlstate(), Some("40001" | "40P01"))
    }
}

impl From<sqlx::Error> for DbError {
    fn from(error: sqlx::Error) -> Self {
        Self::from_sqlx(error)
    }
}

impl HasErrorCode for DbError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Unavailable { .. } => ErrorCode::ServiceUnavailable,
            Self::VersionConflict(_) => ErrorCode::VersionConflict,
            Self::NotFound => ErrorCode::NotFound,
            Self::Conflict { .. } => ErrorCode::Conflict,
            Self::PermissionDenied { .. }
            | Self::RoleSwitch { .. }
            | Self::WrongSchema { .. }
            | Self::Delegation { .. }
            | Self::Config { .. }
            | Self::ConnectionBudget { .. }
            | Self::Internal { .. } => ErrorCode::Internal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(e: sqlx::Error) -> ErrorCode {
        DbError::from_sqlx(e).error_code()
    }

    fn internal(code: Option<&str>) -> DbError {
        DbError::Internal {
            sqlstate: code.map(str::to_owned),
            error: sqlx::Error::RowNotFound,
        }
    }

    #[test]
    fn sqlstate_is_reported_when_the_error_carries_one() {
        assert_eq!(internal(Some("40001")).sqlstate(), Some("40001"));
        assert_eq!(internal(None).sqlstate(), None);
        assert_eq!(DbError::NotFound.sqlstate(), None);
        assert_eq!(
            DbError::Conflict {
                constraint: None,
                error: sqlx::Error::RowNotFound
            }
            .sqlstate(),
            Some("23505")
        );
        assert_eq!(
            DbError::PermissionDenied {
                error: sqlx::Error::RowNotFound
            }
            .sqlstate(),
            Some("42501")
        );
        assert_eq!(
            DbError::Unavailable {
                reason: Unavailable::PoolTimeout,
                error: sqlx::Error::PoolTimedOut
            }
            .sqlstate(),
            None
        );
    }

    #[test]
    fn only_serialization_failures_and_deadlocks_are_transient() {
        assert!(internal(Some("40001")).is_transient_conflict());
        assert!(internal(Some("40P01")).is_transient_conflict());
        for code in ["23505", "42501", "57014", "40002", "40000", "XX000"] {
            assert!(!internal(Some(code)).is_transient_conflict(), "{code}");
        }
        assert!(!internal(None).is_transient_conflict());
        assert!(!DbError::NotFound.is_transient_conflict());
    }

    #[test]
    fn connection_and_pool_failures_are_service_unavailable() {
        for e in [
            sqlx::Error::PoolTimedOut,
            sqlx::Error::PoolClosed,
            sqlx::Error::WorkerCrashed,
            sqlx::Error::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused)),
        ] {
            assert_eq!(code(e), ErrorCode::ServiceUnavailable);
        }
    }

    #[test]
    fn other_errors_are_internal_and_display_names_no_value() {
        let e = DbError::from_sqlx(sqlx::Error::Protocol("secret detail".to_owned()));
        assert_eq!(e.error_code(), ErrorCode::Internal);
        assert_eq!(e.to_string(), "database error");
        let e = DbError::from_sqlx(sqlx::Error::RowNotFound);
        assert_eq!(e.error_code(), ErrorCode::Internal);
    }

    #[test]
    fn the_domain_variants_map_to_their_codes() {
        use wrapt_core::Version;
        let v = |n| Version::try_from(n).unwrap();
        assert_eq!(
            DbError::VersionConflict(VersionConflict {
                expected: v(1),
                actual: v(2)
            })
            .error_code(),
            ErrorCode::VersionConflict
        );
        assert_eq!(DbError::NotFound.error_code(), ErrorCode::NotFound);
        assert_eq!(
            DbError::Config { reason: "x" }.error_code(),
            ErrorCode::Internal
        );
    }
}
