//! Where the token lives: the OS keychain in the binary, memory in the tests.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use keyring_core::CredentialStore;

use crate::exit::CliError;

/// The keychain service name.
pub const SERVICE: &str = "wrapt";

/// The keychain service name before the rename (ADR-0113, read for one release, removed in RN2).
pub const LEGACY_SERVICE: &str = "workplace"; // legacy (ADR-0124): removed in WR3

/// The keychain service name of the Harness generation (ADR-0113, ADR-0124; removed in WR3).
pub const HARNESS_SERVICE: &str = "harness"; // legacy (ADR-0124): removed in WR3

/// A bearer token. `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wraps `value`.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret text; use it only to build a request or to store it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Token storage, keyed by the server's origin (`http://127.0.0.1:8080`).
pub trait TokenStore: Send + Sync {
    /// Whether the store can keep a token at all; `auth login` asks before it opens a browser.
    ///
    /// # Errors
    /// [`CliError`] naming why not.
    fn check_writable(&self) -> Result<(), CliError> {
        Ok(())
    }

    /// The stored token for `origin`, if any.
    ///
    /// # Errors
    /// [`CliError`] when the store itself fails.
    fn get(&self, origin: &str) -> Result<Option<Secret>, CliError>;

    /// Stores the token for `origin`, replacing any earlier one.
    ///
    /// # Errors
    /// [`CliError`] when the store itself fails.
    fn set(&self, origin: &str, token: &Secret) -> Result<(), CliError>;

    /// Deletes the token for `origin`; deleting nothing is not an error. Returns whether one
    /// existed.
    ///
    /// # Errors
    /// [`CliError`] when the store itself fails.
    fn delete(&self, origin: &str) -> Result<bool, CliError>;
}

/// A store in memory, for tests.
#[derive(Debug, Default)]
pub struct MemoryStore {
    entries: Mutex<BTreeMap<String, Secret>>,
}

impl MemoryStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Secret>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Every origin that has a token.
    #[must_use]
    pub fn origins(&self) -> Vec<String> {
        self.lock().keys().cloned().collect()
    }
}

impl TokenStore for MemoryStore {
    fn get(&self, origin: &str) -> Result<Option<Secret>, CliError> {
        Ok(self.lock().get(origin).cloned())
    }

    fn set(&self, origin: &str, token: &Secret) -> Result<(), CliError> {
        self.lock().insert(origin.to_owned(), token.clone());
        Ok(())
    }

    fn delete(&self, origin: &str) -> Result<bool, CliError> {
        Ok(self.lock().remove(origin).is_some())
    }
}

/// The OS keychain: the macOS Keychain, or the Linux kernel keyring (keyutils). Service
/// `wrapt`, account = the server origin. Other targets have no store.
pub struct KeyringStore {
    store: Arc<CredentialStore>,
    service: String,
}

impl fmt::Debug for KeyringStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyringStore")
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

fn keyring_error(error: &keyring_core::Error) -> CliError {
    CliError::failure(format!("the OS keychain failed: {error}"))
}

impl KeyringStore {
    /// The store of this target, set as keyring-core's default store, under service `wrapt`.
    ///
    /// # Errors
    /// [`CliError`] on a target without a keychain, or when the store cannot be opened. Then
    /// `WRAPT_TOKEN` is the only source of a token.
    pub fn new() -> Result<Self, CliError> {
        Self::with_service(SERVICE)
    }

    /// Like [`KeyringStore::new`] under another service name (tests use a unique one).
    ///
    /// # Errors
    /// As for [`KeyringStore::new`].
    pub fn with_service(service: &str) -> Result<Self, CliError> {
        let store = platform_store()?;
        keyring_core::set_default_store(store.clone());
        Ok(Self {
            store,
            service: service.to_owned(),
        })
    }

    fn entry(&self, origin: &str) -> Result<keyring_core::Entry, CliError> {
        self.store
            .build(&self.service, origin, None)
            .map_err(|e| keyring_error(&e))
    }
}

#[cfg(target_os = "macos")]
fn platform_store() -> Result<Arc<CredentialStore>, CliError> {
    let store =
        apple_native_keyring_store::keychain::Store::new().map_err(|e| keyring_error(&e))?;
    Ok(store)
}

#[cfg(target_os = "linux")]
fn platform_store() -> Result<Arc<CredentialStore>, CliError> {
    let store = linux_keyutils_keyring_store::Store::new().map_err(|e| keyring_error(&e))?;
    Ok(store)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform_store() -> Result<Arc<CredentialStore>, CliError> {
    Err(CliError::failure(
        "this platform has no keychain support; set WRAPT_TOKEN instead",
    ))
}

impl TokenStore for KeyringStore {
    fn get(&self, origin: &str) -> Result<Option<Secret>, CliError> {
        match self.entry(origin)?.get_password() {
            Ok(token) => Ok(Some(Secret::new(token))),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(keyring_error(&e)),
        }
    }

    fn set(&self, origin: &str, token: &Secret) -> Result<(), CliError> {
        self.entry(origin)?
            .set_password(token.expose())
            .map_err(|e| keyring_error(&e))
    }

    fn delete(&self, origin: &str) -> Result<bool, CliError> {
        match self.entry(origin)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring_core::Error::NoEntry) => Ok(false),
            Err(e) => Err(keyring_error(&e)),
        }
    }
}

/// A store over the new service that falls back to the old one (ADR-0113, removed in RN2).
///
/// A token found only under the old service is copied to the new one and the old entry is
/// deleted; a token under the new service wins; `delete` (logout) removes both.
#[derive(Debug)]
pub struct MigratingStore<P, L> {
    primary: P,
    legacy: L,
}

impl<P: TokenStore, L: TokenStore> MigratingStore<P, L> {
    /// `primary` is the new service, `legacy` the old one.
    #[must_use]
    pub fn new(primary: P, legacy: L) -> Self {
        Self { primary, legacy }
    }

    /// The new service's store.
    #[must_use]
    pub fn primary(&self) -> &P {
        &self.primary
    }

    /// The old service's store.
    #[must_use]
    pub fn legacy(&self) -> &L {
        &self.legacy
    }
}

impl<P: TokenStore, L: TokenStore> TokenStore for MigratingStore<P, L> {
    fn check_writable(&self) -> Result<(), CliError> {
        self.primary.check_writable()
    }

    fn get(&self, origin: &str) -> Result<Option<Secret>, CliError> {
        if let Some(token) = self.primary.get(origin)? {
            return Ok(Some(token));
        }
        // An unreadable old entry is not an error: there is just no token.
        let Ok(Some(token)) = self.legacy.get(origin) else {
            return Ok(None);
        };
        // Copy first; delete the old entry only when the copy is stored.
        if self.primary.set(origin, &token).is_ok() {
            let _ = self.legacy.delete(origin);
        }
        Ok(Some(token))
    }

    fn set(&self, origin: &str, token: &Secret) -> Result<(), CliError> {
        self.primary.set(origin, token)?;
        let _ = self.legacy.delete(origin);
        Ok(())
    }

    fn delete(&self, origin: &str) -> Result<bool, CliError> {
        let new = self.primary.delete(origin)?;
        let old = self.legacy.delete(origin).unwrap_or(false);
        Ok(new || old)
    }
}

/// A store that always fails, for runs where no keychain exists (the binary falls back to it
/// so `WRAPT_TOKEN` still works and `auth login` explains itself).
#[derive(Debug)]
pub struct UnavailableStore(pub CliError);

impl TokenStore for UnavailableStore {
    fn check_writable(&self) -> Result<(), CliError> {
        Err(self.0.clone())
    }

    fn get(&self, _origin: &str) -> Result<Option<Secret>, CliError> {
        // Reading is not an error: WRAPT_TOKEN or no token at all still works.
        Ok(None)
    }

    fn set(&self, _origin: &str, _token: &Secret) -> Result<(), CliError> {
        Err(self.0.clone())
    }

    fn delete(&self, _origin: &str) -> Result<bool, CliError> {
        Err(self.0.clone())
    }
}
