//! Wrapt's link key (OV4c): the one Ed25519 key an instance presents on the
//! link to every paired runner. Paired machines pin its public half, so it is created once, kept
//! in `threads.runner_link_key` and **never replaced**.
//!
//! The private half is sealed with AES-256-GCM under `[threads] seat_key` (the seat credentials'
//! sealing, with its own associated data), so a copy of the database alone does not open it. The
//! key is never logged, returned by an API or audited; [`WraptLinkKey`]'s `Debug` shows the
//! fingerprint only.
//!
//! [`load_or_create`] is the single entry point: it reads the row, or makes the key and inserts
//! it with `ON CONFLICT DO NOTHING` and reads again, so concurrent first uses agree on one key.

use std::sync::Arc;

use wrapt_core::{Clock, Ctx};
use wrapt_db::{Db, RetryPolicy, retry_tx};
use wrapt_runner_link::LinkKey;
use wrapt_threads_api::ThreadsError;

use crate::seats::SeatSecrets;
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// The associated data of the sealed key: a value sealed for another purpose never opens here.
pub const AAD: &[u8] = b"wrapt.threads.runner-link-key.v1";

/// Why Wrapt's link key cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LinkKeyError {
    /// `[threads] seat_key` is not set.
    #[error(
        "The link to runners needs [threads] seat_key: it seals Wrapt's link key. Set seat_key and restart."
    )]
    NotConfigured,
    /// The stored key does not open under the configured `seat_key` (it was changed). The row is
    /// kept: paired machines pin that key.
    #[error(
        "Wrapt's link key does not open with the configured [threads] seat_key. Restore the seat_key it was created under."
    )]
    DoesNotOpen,
    /// The database or the system random source failed.
    #[error("Wrapt's link key could not be read or created")]
    Failed,
}

impl From<LinkKeyError> for ThreadsError {
    fn from(error: LinkKeyError) -> Self {
        match error {
            LinkKeyError::NotConfigured | LinkKeyError::DoesNotOpen => {
                Self::PairingUnavailable(error.to_string())
            }
            LinkKeyError::Failed => Self::Unavailable,
        }
    }
}

/// Wrapt's link key with its public line and fingerprint.
pub struct WraptLinkKey {
    key: LinkKey,
    public_line: String,
    fingerprint: String,
}

impl std::fmt::Debug for WraptLinkKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WraptLinkKey")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl WraptLinkKey {
    /// The key, for the TLS identity of the link.
    #[must_use]
    pub fn key(&self) -> &LinkKey {
        &self.key
    }

    /// The public key as an OpenSSH line (`ssh-ed25519 ...`): what machines pin.
    #[must_use]
    pub fn public_line(&self) -> &str {
        &self.public_line
    }

    /// The OpenSSH SHA-256 fingerprint (`SHA256:...`).
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

struct Row {
    public_key: String,
    sealed: Vec<u8>,
    nonce: Vec<u8>,
}

async fn read(tx: &mut wrapt_db::Tx) -> Result<Option<Row>, Failure> {
    let row: Option<(String, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT public_key, sealed, nonce FROM threads.runner_link_key WHERE id = 1",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|(public_key, sealed, nonce)| Row {
        public_key,
        sealed,
        nonce,
    }))
}

/// Loads Wrapt's link key, making it on first use.
///
/// # Errors
/// [`LinkKeyError::NotConfigured`] without `[threads] seat_key`; [`LinkKeyError::DoesNotOpen`]
/// (logged at `error`) when the stored key does not open under it, in which case nothing is
/// written; [`LinkKeyError::Failed`].
pub async fn load_or_create(deps: &ThreadsDeps) -> Result<WraptLinkKey, LinkKeyError> {
    load_or_create_with(&deps.db, &deps.seats, &deps.clock).await
}

/// [`load_or_create`] with only what it needs: the database, the seat sealing and a clock. The
/// moved server (OV4g) has no full threads service and uses this.
///
/// # Errors
/// As [`load_or_create`].
pub async fn load_or_create_with(
    db: &Db,
    seats: &Arc<dyn SeatSecrets>,
    clock: &Arc<dyn Clock>,
) -> Result<WraptLinkKey, LinkKeyError> {
    if !seats.configured() {
        return Err(LinkKeyError::NotConfigured);
    }
    let cx = Ctx::system("threads.sandbox", clock.clone());
    let sealing = seats.clone();
    let row = retry_tx(db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let seats = sealing.clone();
        Box::pin(async move {
            if let Some(row) = read(tx).await? {
                return Ok::<_, Failure>(row);
            }
            let fresh = LinkKey::generate();
            let public = fresh.public_key();
            let sealed = seats.seal_bytes(AAD, &fresh.to_pkcs8_der())?;
            sqlx::query(
                "INSERT INTO threads.runner_link_key
                    (id, public_key, fingerprint, sealed, nonce, key_id)
                 VALUES (1, $1, $2, $3, $4, $5) ON CONFLICT (id) DO NOTHING",
            )
            .bind(public.to_openssh())
            .bind(public.fingerprint())
            .bind(&sealed.ciphertext)
            .bind(&sealed.nonce)
            .bind(&sealed.key_id)
            .execute(&mut **tx)
            .await?;
            // Another process may have won: its row is the key.
            read(tx)
                .await?
                .ok_or_else(|| unavailable("runner link key row").into())
        })
    })
    .await
    .map_err(|error| {
        tracing::error!(?error, "reading or creating Wrapt's link key failed");
        LinkKeyError::Failed
    })?;

    let opened = seats
        .open_bytes(AAD, &row.sealed, &row.nonce)
        .ok()
        .and_then(|der| LinkKey::from_pkcs8_der(&der).ok())
        .filter(|key| key.public_key().to_openssh() == row.public_key);
    let Some(key) = opened else {
        tracing::error!(
            "Wrapt's link key does not open with the configured [threads] seat_key; the stored \
             key is kept and the link stays unavailable"
        );
        return Err(LinkKeyError::DoesNotOpen);
    };
    let public = key.public_key();
    Ok(WraptLinkKey {
        public_line: public.to_openssh(),
        fingerprint: public.fingerprint(),
        key,
    })
}
