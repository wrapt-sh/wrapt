//! The per-instance access token store. No Tauri types.
//!
//! Service `wrapt-desktop` (the legacy `workplace-desktop` is read once and moved), account `<instance id>`. The token is only ever read by Rust; no
//! command returns it.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::pkce::Secret;

/// The keychain service name.
pub const SERVICE: &str = "wrapt-desktop";
/// The keychain service of the Workplace-era shell (ADR-0124 shim): entries found here are copied
/// to [`SERVICE`] and then deleted.
pub const LEGACY_SERVICE: &str = "workplace-desktop"; // legacy (ADR-0124): removed in WR3

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("not a valid instance id")]
    InvalidId,
    #[error("the credential store failed: {0}")]
    Store(String),
}

/// The keychain account of an instance: its canonical UUID text.
///
/// # Errors
/// [`TokenError::InvalidId`] for anything that is not a canonical lower-case UUID.
pub fn account(instance_id: &str) -> Result<String, TokenError> {
    match uuid::Uuid::parse_str(instance_id) {
        Ok(u) if u.hyphenated().to_string() == instance_id => Ok(instance_id.to_owned()),
        _ => Err(TokenError::InvalidId),
    }
}

/// Where tokens live, one per instance.
pub trait TokenStore: Send + Sync {
    /// Stores or replaces the token.
    ///
    /// # Errors
    /// [`TokenError`].
    fn set(&self, instance_id: &str, token: &Secret) -> Result<(), TokenError>;
    /// Reads the token, `None` when there is none.
    ///
    /// # Errors
    /// [`TokenError`].
    fn get(&self, instance_id: &str) -> Result<Option<Secret>, TokenError>;
    /// Deletes the token; a missing one is not an error.
    ///
    /// # Errors
    /// [`TokenError`].
    fn delete(&self, instance_id: &str) -> Result<(), TokenError>;
}

impl<T: TokenStore + ?Sized> TokenStore for std::sync::Arc<T> {
    fn set(&self, instance_id: &str, token: &Secret) -> Result<(), TokenError> {
        (**self).set(instance_id, token)
    }
    fn get(&self, instance_id: &str) -> Result<Option<Secret>, TokenError> {
        (**self).get(instance_id)
    }
    fn delete(&self, instance_id: &str) -> Result<(), TokenError> {
        (**self).delete(instance_id)
    }
}

/// The test double.
#[derive(Debug, Default)]
pub struct MemoryTokenStore {
    items: Mutex<HashMap<String, String>>,
}

impl MemoryTokenStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, String>>, TokenError> {
        self.items
            .lock()
            .map_err(|_| TokenError::Store("poisoned".to_owned()))
    }
}

impl TokenStore for MemoryTokenStore {
    fn set(&self, instance_id: &str, token: &Secret) -> Result<(), TokenError> {
        let key = account(instance_id)?;
        self.lock()?.insert(key, token.expose().to_owned());
        Ok(())
    }

    fn get(&self, instance_id: &str) -> Result<Option<Secret>, TokenError> {
        let key = account(instance_id)?;
        Ok(self.lock()?.get(&key).cloned().map(Secret::new))
    }

    fn delete(&self, instance_id: &str) -> Result<(), TokenError> {
        let key = account(instance_id)?;
        self.lock()?.remove(&key);
        Ok(())
    }
}

/// A store that reads `primary` first and falls back to `legacy` (ADR-0124 shim): a token found
/// only in `legacy` is copied to `primary`, and the legacy entry is deleted only after the copy
/// succeeded. Writes go to `primary`; a delete clears both, so a signed-out token cannot come
/// back from the legacy service.
#[derive(Debug)]
pub struct MigratingTokenStore<P, L> {
    primary: P,
    legacy: L,
}

impl<P: TokenStore, L: TokenStore> MigratingTokenStore<P, L> {
    #[must_use]
    pub const fn new(primary: P, legacy: L) -> Self {
        Self { primary, legacy }
    }
}

impl<P: TokenStore, L: TokenStore> TokenStore for MigratingTokenStore<P, L> {
    fn set(&self, instance_id: &str, token: &Secret) -> Result<(), TokenError> {
        self.primary.set(instance_id, token)
    }

    fn get(&self, instance_id: &str) -> Result<Option<Secret>, TokenError> {
        if let Some(token) = self.primary.get(instance_id)? {
            return Ok(Some(token));
        }
        let Some(token) = self.legacy.get(instance_id)? else {
            return Ok(None);
        };
        // Delete the old entry only once the new one is written; on a failed copy the token is
        // still returned and the old entry stays for the next start.
        if self.primary.set(instance_id, &token).is_ok() {
            let _ = self.legacy.delete(instance_id);
        }
        Ok(Some(token))
    }

    fn delete(&self, instance_id: &str) -> Result<(), TokenError> {
        let primary = self.primary.delete(instance_id);
        let legacy = self.legacy.delete(instance_id);
        primary.and(legacy)
    }
}

/// The OS keychain: macOS Keychain, Windows Credential Manager, Secret Service on Linux.
#[derive(Debug)]
pub struct KeyringTokenStore {
    service: &'static str,
}

impl Default for KeyringTokenStore {
    fn default() -> Self {
        Self::new()
    }
}

/// What the app uses: the `wrapt-desktop` service, migrating from `workplace-desktop`.
pub type DesktopTokenStore = MigratingTokenStore<KeyringTokenStore, KeyringTokenStore>;

impl KeyringTokenStore {
    /// The store of the current service, [`SERVICE`].
    #[must_use]
    pub const fn new() -> Self {
        Self { service: SERVICE }
    }

    /// The store of the Workplace-era service, [`LEGACY_SERVICE`].
    #[must_use]
    pub const fn legacy() -> Self {
        Self {
            service: LEGACY_SERVICE,
        }
    }

    /// The app's token store: current service first, legacy entries moved on first read.
    #[must_use]
    pub fn desktop() -> DesktopTokenStore {
        MigratingTokenStore::new(Self::new(), Self::legacy())
    }

    fn entry(&self, instance_id: &str) -> Result<keyring::Entry, TokenError> {
        keyring::Entry::new(self.service, &account(instance_id)?)
            .map_err(|e| TokenError::Store(e.to_string()))
    }
}

impl TokenStore for KeyringTokenStore {
    fn set(&self, instance_id: &str, token: &Secret) -> Result<(), TokenError> {
        self.entry(instance_id)?
            .set_password(token.expose())
            .map_err(|e| TokenError::Store(e.to_string()))
    }

    fn get(&self, instance_id: &str) -> Result<Option<Secret>, TokenError> {
        match self.entry(instance_id)?.get_password() {
            Ok(p) => Ok(Some(Secret::new(p))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(TokenError::Store(e.to_string())),
        }
    }

    fn delete(&self, instance_id: &str) -> Result<(), TokenError> {
        match self.entry(instance_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(TokenError::Store(e.to_string())),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const A: &str = "0192a000-0000-7000-8000-000000000001";
    const B: &str = "0192a000-0000-7000-8000-000000000002";

    fn tok(s: &str) -> Secret {
        Secret::new(s.to_owned())
    }

    #[test]
    fn set_get_delete() {
        let s = MemoryTokenStore::new();
        assert!(s.get(A).unwrap().is_none());
        s.set(A, &tok("t1")).unwrap();
        assert_eq!(s.get(A).unwrap().unwrap().expose(), "t1");
        s.set(A, &tok("t2")).unwrap();
        assert_eq!(s.get(A).unwrap().unwrap().expose(), "t2");
        s.delete(A).unwrap();
        assert!(s.get(A).unwrap().is_none());
        s.delete(A).unwrap();
    }

    #[test]
    fn one_entry_per_instance_no_cross_read() {
        let s = MemoryTokenStore::new();
        s.set(A, &tok("ta")).unwrap();
        assert!(s.get(B).unwrap().is_none());
        s.set(B, &tok("tb")).unwrap();
        s.delete(A).unwrap();
        assert!(s.get(A).unwrap().is_none());
        assert_eq!(s.get(B).unwrap().unwrap().expose(), "tb");
    }

    #[test]
    fn ids_must_be_uuids() {
        let s = MemoryTokenStore::new();
        assert!(matches!(
            s.set("../x", &tok("t")),
            Err(TokenError::InvalidId)
        ));
        assert!(matches!(s.get(""), Err(TokenError::InvalidId)));
        assert!(matches!(s.delete("a b"), Err(TokenError::InvalidId)));
    }

    #[test]
    fn account_name_is_the_instance_id() {
        assert_eq!(SERVICE, "wrapt-desktop");
        assert_eq!(LEGACY_SERVICE, "workplace-desktop");
        assert_eq!(account(A).unwrap(), A);
    }

    /// A store that fails every write, to see that a failed copy keeps the legacy entry.
    struct ReadOnly(MemoryTokenStore);

    impl TokenStore for ReadOnly {
        fn set(&self, _: &str, _: &Secret) -> Result<(), TokenError> {
            Err(TokenError::Store("read only".to_owned()))
        }
        fn get(&self, id: &str) -> Result<Option<Secret>, TokenError> {
            self.0.get(id)
        }
        fn delete(&self, id: &str) -> Result<(), TokenError> {
            self.0.delete(id)
        }
    }

    #[test]
    fn a_legacy_entry_is_copied_to_the_new_service_then_deleted() {
        let new = Arc::new(MemoryTokenStore::new());
        let old = Arc::new(MemoryTokenStore::new());
        old.set(A, &tok("legacy-token")).unwrap();
        let s = MigratingTokenStore::new(Arc::clone(&new), Arc::clone(&old));
        assert_eq!(s.get(A).unwrap().unwrap().expose(), "legacy-token");
        assert_eq!(new.get(A).unwrap().unwrap().expose(), "legacy-token");
        assert!(old.get(A).unwrap().is_none(), "the old entry is gone");
        // Idempotent: the second read comes from the new service.
        assert_eq!(s.get(A).unwrap().unwrap().expose(), "legacy-token");
        assert!(s.get(B).unwrap().is_none());
    }

    #[test]
    fn the_new_entry_wins_and_the_legacy_one_is_left_alone() {
        let new = Arc::new(MemoryTokenStore::new());
        let old = Arc::new(MemoryTokenStore::new());
        new.set(A, &tok("new-token")).unwrap();
        old.set(A, &tok("legacy-token")).unwrap();
        let s = MigratingTokenStore::new(Arc::clone(&new), Arc::clone(&old));
        assert_eq!(s.get(A).unwrap().unwrap().expose(), "new-token");
        assert_eq!(old.get(A).unwrap().unwrap().expose(), "legacy-token");
    }

    #[test]
    fn a_failed_copy_keeps_the_legacy_entry() {
        let old = Arc::new(MemoryTokenStore::new());
        old.set(A, &tok("legacy-token")).unwrap();
        let s = MigratingTokenStore::new(ReadOnly(MemoryTokenStore::new()), Arc::clone(&old));
        assert_eq!(s.get(A).unwrap().unwrap().expose(), "legacy-token");
        assert_eq!(old.get(A).unwrap().unwrap().expose(), "legacy-token");
    }

    #[test]
    fn writes_go_to_the_new_service_and_delete_clears_both() {
        let new = Arc::new(MemoryTokenStore::new());
        let old = Arc::new(MemoryTokenStore::new());
        let s = MigratingTokenStore::new(Arc::clone(&new), Arc::clone(&old));
        s.set(A, &tok("t")).unwrap();
        assert!(old.get(A).unwrap().is_none());
        old.set(A, &tok("stale")).unwrap();
        s.delete(A).unwrap();
        assert!(new.get(A).unwrap().is_none() && old.get(A).unwrap().is_none());
        assert!(
            s.get(A).unwrap().is_none(),
            "a signed-out token does not come back"
        );
    }

    /// Needs a real keychain session: `cargo test -- --ignored`.
    #[test]
    #[ignore = "needs a real OS keychain"]
    fn keyring_round_trip() {
        let s = KeyringTokenStore::new();
        let id = uuid::Uuid::new_v4().to_string();
        assert!(s.get(&id).unwrap().is_none());
        s.set(&id, &tok("secret")).unwrap();
        assert_eq!(s.get(&id).unwrap().unwrap().expose(), "secret");
        s.delete(&id).unwrap();
        assert!(s.get(&id).unwrap().is_none());
    }
}
