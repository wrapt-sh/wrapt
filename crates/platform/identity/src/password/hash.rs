//! argon2id hashing (ADR-0120 section 3): PHC strings that carry their parameters, so they can be
//! raised and old hashes upgraded at the next sign-in. Every hash and verification runs in
//! `spawn_blocking` behind a semaphore, so the endpoint cannot exhaust memory or the async threads.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use argon2::password_hash::{PasswordHash, PasswordHasher as _, PasswordVerifier as _, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use tokio::sync::Semaphore;

use crate::IdentityError;
use crate::config::PasswordConfig;
use crate::secrets::{b64, random};

/// The result of checking a password against a stored hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verified {
    /// The password matches.
    pub ok: bool,
    /// It matches and the stored hash is weaker than the configured parameters: store a new one.
    pub needs_upgrade: bool,
}

const FAILED: Verified = Verified {
    ok: false,
    needs_upgrade: false,
};

/// Hashes and verifies passwords with the configured argon2id parameters.
#[derive(Debug, Clone)]
pub struct Hasher {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    params: Params,
    semaphore: Arc<Semaphore>,
    /// Hash of a random value nobody learns, built on first use.
    dummy: OnceLock<String>,
    in_flight: AtomicUsize,
    peak: AtomicUsize,
    verifications: AtomicUsize,
}

impl Hasher {
    /// A hasher for `config`. Parameters argon2 rejects fall back to the OWASP baseline (the
    /// configuration is validated before this runs).
    #[must_use]
    pub fn new(config: &PasswordConfig) -> Self {
        let params = Params::new(
            config.memory_kib,
            config.iterations,
            config.parallelism,
            None,
        )
        .or_else(|_| Params::new(19_456, 2, 1, None))
        .unwrap_or_default();
        let permits = usize::try_from(config.max_concurrent_hashes)
            .unwrap_or(1)
            .max(1);
        Self {
            inner: Arc::new(Inner {
                params,
                semaphore: Arc::new(Semaphore::new(permits)),
                dummy: OnceLock::new(),
                in_flight: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
                verifications: AtomicUsize::new(0),
            }),
        }
    }

    /// Hashes `password` with a random salt: a PHC string.
    ///
    /// # Errors
    /// [`IdentityError::Internal`] when hashing or the random source fails.
    pub async fn hash(&self, password: &str) -> Result<String, IdentityError> {
        let params = self.inner.params.clone();
        let password = password.to_owned();
        self.run(move || hash_sync(&params, password.as_bytes()))
            .await?
    }

    /// Checks `password` against the PHC string `phc`. A string that is not an argon2id PHC string
    /// never verifies (and is not an error).
    ///
    /// # Errors
    /// [`IdentityError::Internal`] when the blocking task fails.
    pub async fn verify(&self, password: &str, phc: &str) -> Result<Verified, IdentityError> {
        self.inner.verifications.fetch_add(1, Ordering::SeqCst);
        let wanted = self.inner.params.clone();
        let password = password.to_owned();
        let phc = phc.to_owned();
        self.run(move || verify_sync(&wanted, password.as_bytes(), &phc))
            .await
    }

    /// The work of a verification for an email that has no credential, so the answer takes about
    /// as long as for one that has. The result is discarded.
    pub async fn dummy_verify(&self, password: &str) {
        self.inner.verifications.fetch_add(1, Ordering::SeqCst);
        let inner = self.inner.clone();
        let password = password.to_owned();
        let _ = self
            .run(move || {
                // The dummy is the hash of a random value nobody learns; verifying against it costs
                // the same as a real verification, which is its whole job.
                let dummy = inner.dummy.get_or_init(|| {
                    random::<32>()
                        .ok()
                        .and_then(|secret| hash_sync(&inner.params, b64(&secret).as_bytes()).ok())
                        .unwrap_or_default()
                });
                verify_sync(&inner.params, password.as_bytes(), dummy)
            })
            .await;
    }

    /// How many verifications ran (real and dummy): tests prove timing uniformity by counting
    /// work, not by measuring time.
    #[must_use]
    pub fn verifications(&self) -> usize {
        self.inner.verifications.load(Ordering::SeqCst)
    }

    /// The highest number of hashes that ran at once since the hasher was built.
    #[must_use]
    pub fn peak_in_flight(&self) -> usize {
        self.inner.peak.load(Ordering::SeqCst)
    }

    /// How many hashes run now.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.inner.in_flight.load(Ordering::SeqCst)
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, IdentityError> {
        let permit = self
            .inner
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| IdentityError::Internal("the hashing gate is closed"))?;
        let now = self.inner.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.inner.peak.fetch_max(now, Ordering::SeqCst);
        let inner = self.inner.clone();
        // The permit and the count move into the blocking task and go when the hashing really
        // ends: a request that is dropped while it waits cannot free a slot that work still holds.
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _running = InFlight(inner);
            work()
        })
        .await
        .map_err(|_| IdentityError::Internal("the hashing task failed"))
    }
}

/// Counts one running hash down when dropped (also when the work panics).
struct InFlight(Arc<Inner>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

fn hash_sync(params: &Params, password: &[u8]) -> Result<String, IdentityError> {
    let salt = SaltString::encode_b64(&random::<16>()?)
        .map_err(|_| IdentityError::Internal("the salt could not be encoded"))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params.clone());
    argon
        .hash_password(password, &salt)
        .map(|h| h.to_string())
        .map_err(|_| IdentityError::Internal("hashing the password failed"))
}

fn verify_sync(wanted: &Params, password: &[u8], phc: &str) -> Verified {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return FAILED;
    };
    if parsed.algorithm != Algorithm::Argon2id.ident() {
        return FAILED;
    }
    // The parameters come from the stored hash.
    if Argon2::default()
        .verify_password(password, &parsed)
        .is_err()
    {
        return FAILED;
    }
    let weaker = Params::try_from(&parsed).map_or(true, |stored| {
        stored.m_cost() < wanted.m_cost()
            || stored.t_cost() < wanted.t_cost()
            || stored.p_cost() < wanted.p_cost()
    });
    Verified {
        ok: true,
        needs_upgrade: weaker,
    }
}
