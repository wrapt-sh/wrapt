//! The crate's error type, the generic form of what Notes calls `NotesError` in its collaboration
//! code.

use wrapt_db::DbError;

/// Why a collaboration step failed.
#[derive(Debug, thiserror::Error)]
pub enum CollabError {
    /// The document does not exist, is trashed, or its row vanished while a transaction used it
    /// (a foreign-key violation on the document id).
    #[error("no such document")]
    DocGone,
    /// Stored bytes are not a valid document.
    #[error("the stored document is corrupt: {0}")]
    Corrupt(String),
    /// A bounded wait (the document's write barrier) ran out.
    #[error("the document is being written; try again")]
    Timeout,
    /// The database failed. The text is for logs; it never contains document contents.
    #[error("database error: {0}")]
    Db(String),
    /// A module hook refused or failed; the transaction it ran in must roll back.
    #[error("hook failed: {0}")]
    Hook(String),
}

impl From<DbError> for CollabError {
    fn from(error: DbError) -> Self {
        Self::Db(error.to_string())
    }
}

impl From<sqlx::Error> for CollabError {
    fn from(error: sqlx::Error) -> Self {
        if matches!(&error, sqlx::Error::Database(e) if e.code().as_deref() == Some("23503")) {
            Self::DocGone
        } else {
            Self::Db(error.to_string())
        }
    }
}
