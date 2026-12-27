//! Idempotency keys (DT7a D8).

use std::fmt;

use uuid::Uuid;

use crate::error::StripeError;

const MAX_LEN: usize = 255;

/// The `Idempotency-Key` of one `POST`. The client sends the same key on every retry.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// A fresh random key: a UUIDv7.
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::now_v7().to_string())
    }

    /// A deterministic key of 1 to 255 printable ASCII characters.
    ///
    /// # Errors
    /// [`StripeError::InvalidRequest`] (`invalid_idempotency_key`) for anything else.
    pub fn new(key: &str) -> Result<Self, StripeError> {
        let printable = key.bytes().all(|b| (0x20..=0x7e).contains(&b));
        if key.is_empty() || key.len() > MAX_LEN || !printable {
            return Err(StripeError::invalid_local("invalid_idempotency_key"));
        }
        Ok(Self(key.to_owned()))
    }

    /// The key as sent.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IdempotencyKey({})", self.0)
    }
}

impl fmt::Display for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
