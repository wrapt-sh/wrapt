//! The machine's identity: an Ed25519 key in OpenSSH format (D1).

use std::{fmt, io::Write, path::Path};

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use ssh_key::{
    Algorithm, HashAlg, LineEnding, PrivateKey, private::Ed25519Keypair, public::Ed25519PublicKey,
};

use zeroize::Zeroizing;

use crate::wire::{b64, random};

/// Key handling failures. Never carries key material.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The operating system's randomness is unavailable.
    #[error("OS randomness unavailable")]
    Randomness,
    /// A token session has no code to show.
    #[error("this session pairs with a token and has no code")]
    NoCode,
    /// A key line or file is not a valid OpenSSH Ed25519 key.
    #[error("not a valid OpenSSH Ed25519 key")]
    InvalidKey,
    /// The key file could not be read or written.
    #[error("key file error: {0}")]
    Io(#[from] std::io::Error),
}

/// An Ed25519 public key, as an OpenSSH line and raw bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct PublicKey {
    bytes: [u8; 32],
    line: String,
}

impl PublicKey {
    /// Parses `ssh-ed25519 AAAA… [comment]`.
    ///
    /// # Errors
    /// [`Error::InvalidKey`] for anything but an OpenSSH Ed25519 public key.
    pub fn parse(line: &str) -> Result<Self, Error> {
        let key = ssh_key::PublicKey::from_openssh(line.trim()).map_err(|_| Error::InvalidKey)?;
        if key.algorithm() != Algorithm::Ed25519 {
            return Err(Error::InvalidKey);
        }
        let bytes = key.key_data().ed25519().ok_or(Error::InvalidKey)?.0;
        Self::from_bytes(bytes)
    }

    /// Builds a key from its 32 raw bytes.
    ///
    /// # Errors
    /// [`Error::InvalidKey`] when the bytes are not a point on the curve.
    pub fn from_bytes(bytes: [u8; 32]) -> Result<Self, Error> {
        VerifyingKey::from_bytes(&bytes).map_err(|_| Error::InvalidKey)?;
        let line = ssh_key::PublicKey::from(Ed25519PublicKey(bytes))
            .to_openssh()
            .map_err(|_| Error::InvalidKey)?;
        Ok(Self { bytes, line })
    }

    /// The raw key.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    /// The OpenSSH public key line (no comment).
    #[must_use]
    pub fn line(&self) -> &str {
        &self.line
    }

    /// The OpenSSH SHA-256 fingerprint, `SHA256:<43 base64 characters>`.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        ssh_key::PublicKey::from(Ed25519PublicKey(self.bytes))
            .fingerprint(HashAlg::Sha256)
            .to_string()
    }

    /// The first 12 characters after `SHA256:` (the mDNS hint, D8).
    #[must_use]
    pub fn fingerprint_hint(&self) -> String {
        self.fingerprint()
            .trim_start_matches("SHA256:")
            .chars()
            .take(12)
            .collect()
    }

    /// Verifies an Ed25519 signature.
    #[must_use]
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let Ok(vk) = VerifyingKey::from_bytes(&self.bytes) else {
            return false;
        };
        let Ok(sig) = Signature::from_slice(signature) else {
            return false;
        };
        vk.verify(message, &sig).is_ok()
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PublicKey")
            .field(&self.fingerprint())
            .finish()
    }
}

/// The machine's key pair. `Debug` prints only the fingerprint.
pub struct MachineKey {
    signing: SigningKey,
    public: PublicKey,
}

impl MachineKey {
    /// The key of a 32-byte Ed25519 seed (the private key of RFC 8032).
    #[must_use]
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let signing = SigningKey::from_bytes(&seed);
        let bytes = signing.verifying_key().to_bytes();
        // A verifying key derived from a seed is always on the curve, so this never falls back.
        let public = PublicKey::from_bytes(bytes).unwrap_or_else(|_| PublicKey {
            bytes,
            line: String::new(),
        });
        Self { signing, public }
    }

    /// The seed, wiped when dropped. Never log it.
    #[must_use]
    pub fn seed(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.signing.to_bytes())
    }

    /// The private key as PKCS#8 v2 DER (RFC 8410, with the public key), the form rustls and
    /// ring load as an Ed25519 key. Wiped when dropped; keep it in memory only.
    #[must_use]
    pub fn to_pkcs8_der(&self) -> Zeroizing<Vec<u8>> {
        // SEQUENCE { INTEGER 1, SEQUENCE { OID 1.3.101.112 }, OCTET STRING { OCTET STRING seed },
        // [1] { BIT STRING public } }
        const PREFIX: [u8; 16] = [
            0x30, 0x53, 0x02, 0x01, 0x01, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ];
        const MIDDLE: [u8; 5] = [0xa1, 0x23, 0x03, 0x21, 0x00];
        let mut der = Zeroizing::new(Vec::with_capacity(85));
        der.extend_from_slice(&PREFIX);
        der.extend_from_slice(&self.signing.to_bytes());
        der.extend_from_slice(&MIDDLE);
        der.extend_from_slice(self.public.as_bytes());
        der
    }

    /// A fresh random key.
    ///
    /// # Errors
    /// [`Error::Randomness`] when the OS has no randomness.
    pub fn generate() -> Result<Self, Error> {
        Ok(Self::from_seed(random::<32>()?))
    }

    /// Loads the OpenSSH private key at `path`, or creates it (mode `0600`) with a
    /// `<path>.pub` line (mode `0644`). A missing or changed `.pub` is rewritten.
    ///
    /// # Errors
    /// I/O failures and a file that is not an Ed25519 OpenSSH private key.
    pub fn load_or_create(path: &Path) -> Result<Self, Error> {
        let key = match std::fs::read_to_string(path) {
            Ok(text) => {
                let private = PrivateKey::from_openssh(&text).map_err(|_| Error::InvalidKey)?;
                let pair = private.key_data().ed25519().ok_or(Error::InvalidKey)?;
                Self::from_seed(pair.private.to_bytes())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = Self::generate()?;
                key.write_private(path)?;
                key
            }
            Err(e) => return Err(e.into()),
        };
        key.write_public(path)?;
        Ok(key)
    }

    fn write_private(&self, path: &Path) -> Result<(), Error> {
        let private = PrivateKey::from(Ed25519Keypair::from_seed(&self.signing.to_bytes()));
        let text = private
            .to_openssh(LineEnding::LF)
            .map_err(|_| Error::InvalidKey)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_file(path, text.as_bytes(), 0o600)
    }

    fn write_public(&self, path: &Path) -> Result<(), Error> {
        let mut name = path.as_os_str().to_owned();
        name.push(".pub");
        let pub_path = std::path::PathBuf::from(name);
        let want = format!("{}\n", self.public.line());
        if std::fs::read_to_string(&pub_path).is_ok_and(|have| have == want) {
            return Ok(());
        }
        write_file(&pub_path, want.as_bytes(), 0o644)
    }

    /// The public key.
    #[must_use]
    pub fn public(&self) -> &PublicKey {
        &self.public
    }

    /// The OpenSSH public key line.
    #[must_use]
    pub fn public_line(&self) -> String {
        self.public.line().to_string()
    }

    /// `SHA256:<base64>`, equal to `ssh-keygen -lf <path>.pub`.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        self.public.fingerprint()
    }

    /// The 12-character hint of D8.
    #[must_use]
    pub fn fingerprint_hint(&self) -> String {
        self.public.fingerprint_hint()
    }

    /// Signs `message`.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing.sign(message).to_bytes()
    }

    /// Signs `message`; the signature as base64url without padding.
    #[must_use]
    pub fn sign_b64(&self, message: &[u8]) -> String {
        b64(&self.sign(message))
    }
}

impl fmt::Debug for MachineKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MachineKey")
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

/// Writes through a same-directory temporary file created with `mode`, then renames it.
fn write_file(path: &Path, bytes: &[u8], mode: u32) -> Result<(), Error> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp_name);
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
