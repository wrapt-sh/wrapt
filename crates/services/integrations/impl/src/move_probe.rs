//! The move's key probes (OV4f plan D5): read one sealed row of each store this module owns and
//! open it with the key the instance was built with. A move carries the database but not the
//! master key, so the self-check proves the key opens what the database holds, and the target
//! proves the key it received does too.
//!
//! * `integrations.credential`: one credential version, through the envelope of the credential
//!   store;
//! * `integrations.issued_token`: one token that can still be revoked (the sealed columns are
//!   cleared when a row is final).
//!
//! The answers name the store and never a value. Opening writes the credential store's usual
//! audit line with the purpose `move_probe`.

use sqlx::Row as _;
use uuid::Uuid;
use wrapt_core::{Ctx, KeyProbe};
use wrapt_db::Tx;
use wrapt_integrations_api::sdk::CredentialKind;

use crate::SCHEMA;
use crate::crypto::{EncContext, Sealed};
use crate::error::{CoreError, CoreResult};
use crate::service::Integrations;

const PURPOSE: &str = "move_probe";
const CREDENTIAL: &str = "integrations.credential";
const ISSUED: &str = "integrations.issued_token";

fn verdict(store: &str, error: &CoreError) -> KeyProbe {
    match error {
        CoreError::KeyMissing => {
            KeyProbe::Failed(format!("{store} has rows but no key is configured"))
        }
        _ => KeyProbe::Failed(format!("{store} cannot be opened with the configured key")),
    }
}

fn sealed_of(row: &sqlx::postgres::PgRow, key_ref: &str) -> Result<Sealed, sqlx::Error> {
    Ok(Sealed {
        ciphertext: row.try_get("ciphertext")?,
        nonce: row.try_get("nonce")?,
        wrapped_dek: row.try_get("wrapped_dek")?,
        key_ref: row.try_get(key_ref)?,
        enc_version: row.try_get("enc_version")?,
    })
}

impl Integrations {
    /// Opens one stored credential version with the configured key.
    ///
    /// # Errors
    /// A database failure.
    pub async fn probe_credentials(&self, cx: &Ctx) -> CoreResult<KeyProbe> {
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let row = sqlx::query(
            "SELECT id, kind, version, ciphertext, nonce, wrapped_dek, kms_key_arn, enc_version
             FROM integrations.credential ORDER BY active DESC, created_at, id LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(row) = row else {
            return Ok(KeyProbe::Empty);
        };
        let id: Uuid = row.try_get("id")?;
        let kind: String = row.try_get("kind")?;
        let version: i32 = row.try_get("version")?;
        let Some(kind) = CredentialKind::parse(&kind) else {
            return Ok(KeyProbe::Failed(format!(
                "{CREDENTIAL} holds an unknown kind"
            )));
        };
        let sealed = sealed_of(&row, "kms_key_arn")?;
        let sealer = self.0.credentials.sealer_for_probe();
        let Some(sealer) = sealer else {
            return Ok(verdict(CREDENTIAL, &CoreError::KeyMissing));
        };
        Ok(
            match sealer
                .open(
                    &EncContext {
                        credential_id: id,
                        kind,
                    },
                    version,
                    &sealed,
                    PURPOSE,
                )
                .await
            {
                Ok(_) => KeyProbe::Ok,
                Err(error) => verdict(CREDENTIAL, &error.into()),
            },
        )
    }

    /// Opens one issued token that can still be revoked with the configured key.
    ///
    /// # Errors
    /// A database failure.
    pub async fn probe_issued_tokens(&self, cx: &Ctx) -> CoreResult<KeyProbe> {
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let row = sqlx::query(
            "SELECT id, ciphertext, nonce, wrapped_dek, key_ref, enc_version
             FROM integrations.issued_token WHERE ciphertext IS NOT NULL
             ORDER BY issued_at, id LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(row) = row else {
            return Ok(KeyProbe::Empty);
        };
        let id: Uuid = row.try_get("id")?;
        let sealed = sealed_of(&row, "key_ref")?;
        Ok(
            match self
                .0
                .credentials
                .open_aux("issued_token", id, &sealed, PURPOSE)
                .await
            {
                Ok(_) => KeyProbe::Ok,
                Err(error) => verdict(ISSUED, &error),
            },
        )
    }
}
