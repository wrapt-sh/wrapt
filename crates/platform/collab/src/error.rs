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

/// What a runtime that was told to stop cannot promise. Nothing that a client was told is saved is
/// lost; changes that wait are sent again by the clients that made them, as long as they are there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, thiserror::Error)]
#[error("{documents} documents are not saved (and late writes of the module: {late_writes})")]
pub struct NotSaved {
    /// Documents whose last changes are not saved, or of which nobody knows it.
    pub documents: usize,
    /// Whether the module still writes something by itself.
    pub late_writes: bool,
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
