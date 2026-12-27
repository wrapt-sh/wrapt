//! What a key probe found (OV4f plan D5): the result type every crate that owns an encrypted store
//! returns from its probe, so the move can check that an instance can read its own data with the
//! keys it runs with. It lives here so platform crates can return it too.

use serde::{Deserialize, Serialize};

/// What one key's probe found: a store's row is read and decrypted with the key the instance was
/// built with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "reason", rename_all = "snake_case")]
pub enum KeyProbe {
    /// The store holds no rows (or the key has no store).
    Empty,
    /// One row was read and decrypted.
    Ok,
    /// A row could not be decrypted; the text names the store, never a value.
    Failed(String),
}
