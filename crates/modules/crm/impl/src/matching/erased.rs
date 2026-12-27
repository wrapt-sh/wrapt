//! The erased-identifier check of ADR-0019 and CC4 D17: an erased person's normalised
//! `match_key` is stored only as `HMAC-SHA256(erasure_key, match_key)`, so matching can refuse to
//! recreate the person without keeping the address. The key is generated once per database; the
//! erase itself (group H) and this check share [`key_hash`].

use hmac::{Hmac, Mac};
use sha2::Sha256;
use wrapt_db::Tx;

/// The stored form of an erased identifier: the HMAC of its normalised `match_key`.
///
/// # Panics
/// Never: HMAC accepts keys of any length.
#[must_use]
pub fn key_hash(erasure_key: &[u8], match_key: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(erasure_key).unwrap_or_else(|_| unreachable!());
    mac.update(match_key.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// Whether `match_key` belongs to an erased person.
pub(crate) async fn is_erased(tx: &mut Tx, match_key: &str) -> Result<bool, sqlx::Error> {
    let key: Option<Vec<u8>> = sqlx::query_scalar("SELECT key FROM crm.erasure_key WHERE id = 1")
        .fetch_optional(&mut **tx)
        .await?;
    let Some(key) = key else { return Ok(false) };
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM crm.erased_identifier WHERE key_hash = $1)")
        .bind(key_hash(&key, match_key))
        .fetch_one(&mut **tx)
        .await
}
