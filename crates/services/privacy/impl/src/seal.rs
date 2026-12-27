//! Sealing of the replay record (plan D10): AES-256-GCM under a key derived from the pepper.
//!
//! The replay record holds the complete erasure selectors (names and handles included) for
//! 40 days, so a restore from a backup can erase the subject again. It is sealed so that the
//! bucket alone does not disclose them. The key is `HKDF-SHA256(pepper, info =
//! "harness-privacy-replay")`; the envelope is `nonce (96 bits) ‖ ciphertext ‖ tag`.

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use aws_lc_rs::rand;

/// The HKDF `info` that binds the derived key to its purpose.
pub const KEY_INFO: &[u8] = b"harness-privacy-replay";

const AAD: &[u8] = b"harness.privacy.replay.v1";
const TAG_LEN: usize = 16;

/// Sealing or opening failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SealError {
    /// The envelope does not authenticate: tampered, truncated, or sealed under another pepper.
    #[error("the replay record does not authenticate")]
    Decrypt,
    /// The envelope is too short to hold a nonce and a tag.
    #[error("the replay record is malformed")]
    Malformed,
    /// The random source or the key derivation failed.
    #[error("crypto failure")]
    Internal,
}

struct Len32;

impl KeyType for Len32 {
    fn len(&self) -> usize {
        32
    }
}

fn key(pepper: &[u8]) -> Result<LessSafeKey, SealError> {
    let prk = Salt::new(HKDF_SHA256, &[]).extract(pepper);
    let okm = prk
        .expand(&[KEY_INFO], Len32)
        .map_err(|_| SealError::Internal)?;
    let mut bytes = [0u8; 32];
    okm.fill(&mut bytes).map_err(|_| SealError::Internal)?;
    let unbound = UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| SealError::Internal)?;
    Ok(LessSafeKey::new(unbound))
}

/// Seals `plaintext` under the key derived from `pepper`, with a random nonce.
///
/// # Errors
/// [`SealError::Internal`] when the random source or the cipher fails.
pub fn seal(pepper: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, SealError> {
    let key = key(pepper)?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::fill(&mut nonce).map_err(|_| SealError::Internal)?;
    let mut buffer = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(AAD),
        &mut buffer,
    )
    .map_err(|_| SealError::Internal)?;
    let mut out = Vec::with_capacity(NONCE_LEN + buffer.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&buffer);
    Ok(out)
}

/// Opens an envelope that [`seal`] produced.
///
/// # Errors
/// [`SealError::Malformed`] for an envelope shorter than a nonce and a tag;
/// [`SealError::Decrypt`] when it does not authenticate (tampered, truncated, wrong pepper).
pub fn open(pepper: &[u8], sealed: &[u8]) -> Result<Vec<u8>, SealError> {
    if sealed.len() < NONCE_LEN + TAG_LEN {
        return Err(if sealed.len() < NONCE_LEN {
            SealError::Malformed
        } else {
            SealError::Decrypt
        });
    }
    let key = key(pepper)?;
    let (nonce, rest) = sealed.split_at(NONCE_LEN);
    let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| SealError::Malformed)?;
    let mut buffer = rest.to_vec();
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(AAD),
            &mut buffer,
        )
        .map_err(|_| SealError::Decrypt)?;
    Ok(plain.to_vec())
}

#[cfg(test)]
mod legacy_pins {
    /// ADR-0113 keep-list: sealed replay inputs are bound to this associated data.
    #[test]
    fn the_replay_associated_data_is_the_pre_rename_text() {
        assert_eq!(super::AAD, b"harness.privacy.replay.v1");
    }
}

#[cfg(test)]
mod compat_tests {
    /// Replay records sealed before the rename were keyed with this HKDF info (ADR-0019, ADR-0113).
    #[test]
    fn the_key_info_is_the_pre_rename_value() {
        assert_eq!(super::KEY_INFO, b"harness-privacy-replay");
    }
}
