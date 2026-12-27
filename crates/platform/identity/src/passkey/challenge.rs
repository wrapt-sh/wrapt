//! The ceremony-state store (OS6h plan P5). A challenge row holds the serialized `webauthn-rs` state
//! of one ceremony. It is single use: `finish` deletes it first, with the purpose, the owner and the
//! clock in the same statement, so a replayed, expired, wrong-purpose or foreign finish finds nothing
//! and leaves a legitimate person's challenge untouched. A row lives 5 minutes; at most
//! [`LIVE_CAP`] are live per person and per client address (older ones are deleted when a newer one
//! starts); a job sweeps expired rows with `identity.tokens.prune`.
//!
//! The state holds a challenge: never logged, never in an error or an event. The client address is
//! stored only as a SHA-256.

use std::net::IpAddr;
use std::sync::Arc;

use serde_json::Value;
use sqlx::{query, query_scalar};
use uuid::Uuid;
use wrapt_core::Clock;
use wrapt_core::id::UserId;
use wrapt_db::Tx;

use crate::secrets::{plus, sha256};
use crate::{Identity, IdentityError};

/// How long a challenge lives, in seconds.
pub const TTL_SECS: i64 = 300;
/// The most live challenges per person and per client address.
pub const LIVE_CAP: i64 = 20;

/// What a ceremony is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Purpose {
    /// Adding a passkey to the signed-in person.
    Register,
    /// Signing in with a passkey (anonymous).
    Authenticate,
    /// Confirming the signed-in person with a passkey.
    StepUp,
}

impl Purpose {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Register => "register",
            Self::Authenticate => "authenticate",
            Self::StepUp => "step_up",
        }
    }
}

/// The challenge store, bound to the identity clock. Get one from [`Identity::passkey_challenges`].
#[derive(Clone)]
pub struct Challenges {
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Challenges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Challenges").finish_non_exhaustive()
    }
}

fn client_hash(ip: IpAddr) -> Vec<u8> {
    sha256(format!("passkey-ip:{ip}").as_bytes()).to_vec()
}

impl Challenges {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self { clock }
    }

    /// Stores `state` for a ceremony of `purpose`: `user` is the signed-in person for a registration
    /// or a step-up and `None` for the anonymous sign-in; `client` is the caller's address, for the
    /// per-address cap. Deletes this owner's and this address's oldest live challenges beyond the
    /// cap. Returns the challenge id the client sends back.
    ///
    /// # Errors
    /// A database failure.
    pub async fn insert(
        &self,
        tx: &mut Tx,
        purpose: Purpose,
        user: Option<UserId>,
        client: Option<IpAddr>,
        state: &Value,
    ) -> Result<Uuid, IdentityError> {
        let now = self.clock.now();
        let client = client.map(client_hash);
        // Keep one fewer than the cap, so the new row makes it exactly the cap.
        let keep = LIVE_CAP - 1;
        if let Some(user) = user {
            query(
                "DELETE FROM identity.passkey_challenge WHERE id IN ( \
                   SELECT id FROM identity.passkey_challenge WHERE user_id = $1 \
                   ORDER BY created_at DESC, id DESC OFFSET $2)",
            )
            .bind(user.as_uuid())
            .bind(keep)
            .execute(&mut **tx)
            .await?;
        }
        if let Some(hash) = &client {
            query(
                "DELETE FROM identity.passkey_challenge WHERE id IN ( \
                   SELECT id FROM identity.passkey_challenge WHERE client_hash = $1 \
                   ORDER BY created_at DESC, id DESC OFFSET $2)",
            )
            .bind(hash)
            .bind(keep)
            .execute(&mut **tx)
            .await?;
        }
        let id = Uuid::now_v7();
        query(
            "INSERT INTO identity.passkey_challenge \
               (id, purpose, user_id, client_hash, state, created_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(purpose.as_str())
        .bind(user.map(|u| u.as_uuid()))
        .bind(client)
        .bind(state)
        .bind(now)
        .bind(plus(now, TTL_SECS))
        .execute(&mut **tx)
        .await?;
        Ok(id)
    }

    /// Takes the state of challenge `id` if it is live, of `purpose` and owned by `user` (`None` for
    /// the anonymous sign-in), and deletes the row in the same statement. Anything else, including a
    /// replay, answers `None` and consumes nothing. Call it first in `finish`, and commit it even
    /// when the response then fails verification: a challenge is spent by being presented.
    ///
    /// # Errors
    /// A database failure.
    pub async fn consume(
        &self,
        tx: &mut Tx,
        id: Uuid,
        purpose: Purpose,
        user: Option<UserId>,
    ) -> Result<Option<Value>, IdentityError> {
        let state: Option<Value> = query_scalar(
            "DELETE FROM identity.passkey_challenge \
             WHERE id = $1 AND purpose = $2 AND user_id IS NOT DISTINCT FROM $3 AND expires_at > $4 \
             RETURNING state",
        )
        .bind(id)
        .bind(purpose.as_str())
        .bind(user.map(|u| u.as_uuid()))
        .bind(self.clock.now())
        .fetch_optional(&mut **tx)
        .await?;
        Ok(state)
    }

    /// Deletes the expired challenges and returns how many went.
    ///
    /// # Errors
    /// A database failure.
    pub async fn sweep(&self, tx: &mut Tx) -> Result<u64, IdentityError> {
        Ok(
            query("DELETE FROM identity.passkey_challenge WHERE expires_at <= $1")
                .bind(self.clock.now())
                .execute(&mut **tx)
                .await?
                .rows_affected(),
        )
    }
}

impl Identity {
    /// The ceremony-state store of the passkey service.
    #[must_use]
    pub fn passkey_challenges(&self) -> Challenges {
        Challenges::new(self.clock())
    }
}
