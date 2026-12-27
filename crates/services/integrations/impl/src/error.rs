//! The crate's internal error and its mapping to the public [`IntegrationsError`]. Details are
//! logged where the conversion happens and never returned.

use wrapt_integrations_api::IntegrationsError;

use crate::crypto::CryptoError;

/// What can go wrong inside the service. Never crosses the crate boundary as is.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// A query failed.
    #[error("database: {0}")]
    Sqlx(#[from] sqlx::Error),
    /// Beginning or committing a transaction failed.
    #[error("database: {0}")]
    Db(#[from] wrapt_db::DbError),
    /// Sealing or opening a credential failed.
    #[error("crypto: {0}")]
    Crypto(#[from] CryptoError),
    /// Writing an event failed.
    #[error("events: {0}")]
    Events(#[from] wrapt_events::EventsError),
    /// Enqueueing or limiting failed.
    #[error("jobs: {0}")]
    Jobs(#[from] wrapt_jobs::JobsError),
    /// A stored or produced JSON value is not what the code expects.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    /// No encryption key is configured.
    #[error("no encryption key is configured")]
    KeyMissing,
    /// No such connection (or credential).
    #[error("not found")]
    NotFound,
    /// The jobs registry is not bound (or already dropped).
    #[error("the jobs registry is not available")]
    JobsUnavailable,
    /// The resource router could not answer (the item is retried, never emitted unstamped).
    #[error("resource router: {0}")]
    Router(String),
    /// A stored row breaks an invariant (an unknown status string, for example).
    #[error("invariant: {0}")]
    Invariant(String),
}

impl From<CoreError> for IntegrationsError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::KeyMissing => Self::KeyMissing,
            CoreError::NotFound => Self::NotFound,
            CoreError::Sqlx(_)
            | CoreError::Db(_)
            | CoreError::Router(_)
            | CoreError::JobsUnavailable => {
                tracing::warn!(%error, "integrations: dependency unavailable");
                Self::Unavailable
            }
            other => {
                tracing::error!(error = %other, "integrations: internal error");
                Self::Internal
            }
        }
    }
}

/// Shorthand for results inside the crate.
pub type CoreResult<T> = Result<T, CoreError>;
