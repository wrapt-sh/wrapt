//! Conversion of platform failures into [`ProjectsError`]. The cause is logged, never returned.

use wrapt_db::DbError;
use wrapt_projects_api::ProjectsError;

/// An unexpected failure: logged, answered as `internal`.
pub(crate) fn internal(error: &dyn std::fmt::Display) -> ProjectsError {
    tracing::error!(%error, "projects service failure");
    ProjectsError::Internal
}

/// A database failure: unavailable stays unavailable, everything else is `internal`.
pub(crate) fn db(error: &DbError) -> ProjectsError {
    match error {
        DbError::Unavailable { .. } => ProjectsError::Unavailable,
        other => internal(other),
    }
}

/// The name of the violated constraint when `error` is a unique violation.
pub(crate) fn unique_violation(error: &sqlx::Error) -> Option<String> {
    match error {
        sqlx::Error::Database(d) if d.code().as_deref() == Some("23505") => {
            Some(d.constraint().unwrap_or_default().to_owned())
        }
        _ => None,
    }
}

/// Whether `error` is a foreign key violation (SQLSTATE 23503).
pub(crate) fn fk_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(d) if d.code().as_deref() == Some("23503"))
}

/// A sqlx failure that is not a handled constraint.
pub(crate) fn sqlx_err(error: sqlx::Error) -> ProjectsError {
    db(&DbError::from(error))
}
