//! The link key and a pinned peer key (D1, D4).

use std::fmt;

use rand::RngCore;
use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use ssh_key::{Algorithm, HashAlg, public::Ed25519PublicKey};
use zeroize::Zeroizing;

use crate::error::LinkError;

/// PKCS#8 prefix of an Ed25519 private key: the 32-byte seed follows.
const PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// An Ed25519 public key a side pins: the raw 32 bytes.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PeerKey(pub [u8; 32]);

impl PeerKey {
    /// Parses `ssh-ed25519 AAAA… [comment]`, the line the pairing crate uses.
    ///
    /// # Errors
    /// [`LinkError::Tls`] for anything but an OpenSSH Ed25519 public key.
    pub fn from_openssh(line: &str) -> Result<Self, LinkError> {
        let invalid = || LinkError::Tls("not a valid OpenSSH Ed25519 public key".into());
        let key = ssh_key::PublicKey::from_openssh(line.trim()).map_err(|_| invalid())?;
        if key.algorithm() != Algorithm::Ed25519 {
            return Err(invalid());
        }
        Ok(Self(key.key_data().ed25519().ok_or_else(invalid)?.0))
    }

    /// The `ssh-ed25519 AAAA…` line (no comment).
    #[must_use]
    pub fn to_openssh(&self) -> String {
        ssh_key::PublicKey::from(Ed25519PublicKey(self.0))
            .to_openssh()
            .unwrap_or_default()
    }

    /// The OpenSSH SHA-256 fingerprint, `SHA256:<43 base64 characters>`.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        ssh_key::PublicKey::from(Ed25519PublicKey(self.0))
            .fingerprint(HashAlg::Sha256)
            .to_string()
    }
}

impl PeerKey {
    /// Whether `signature` (64 bytes) is this key's Ed25519 signature over `message`.
    #[must_use]
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &self.0)
            .verify(message, signature)
            .is_ok()
    }
}

impl fmt::Debug for PeerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PeerKey").field(&self.fingerprint()).finish()
    }
}

/// Our own Ed25519 key with the self-signed certificate made for it at start-up. `Debug` prints
/// only the fingerprint.
pub struct LinkKey {
    pkcs8: Zeroizing<Vec<u8>>,
    public: PeerKey,
    cert: CertificateDer<'static>,
}

impl LinkKey {
    /// The key of a 32-byte Ed25519 seed (the private key of RFC 8032).
    #[must_use]
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let mut der = Zeroizing::new(Vec::with_capacity(48));
        der.extend_from_slice(&PKCS8_PREFIX);
        der.extend_from_slice(&seed);
        // A 32-byte seed is always a valid Ed25519 key.
        Self::from_pkcs8_der(&der).unwrap_or_else(|_| unreachable!("every seed is a valid key"))
    }

    /// The key of a PKCS#8 DER document.
    ///
    /// # Errors
    /// [`LinkError::Tls`] when it is not an Ed25519 PKCS#8 key.
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self, LinkError> {
        let invalid = || LinkError::Tls("not an Ed25519 PKCS#8 key".into());
        let pair = KeyPair::try_from(der).map_err(|_| invalid())?;
        if pair.algorithm() != &PKCS_ED25519 {
            return Err(invalid());
        }
        let raw: [u8; 32] = pair.public_key_raw().try_into().map_err(|_| invalid())?;
        let cert = CertificateParams::new(vec!["wrapt-link.invalid".to_owned()])
            .and_then(|params| params.self_signed(&pair))
            .map_err(|e| LinkError::Tls(format!("certificate: {e}")))?;
        Ok(Self {
            pkcs8: Zeroizing::new(der.to_vec()),
            public: PeerKey(raw),
            cert: cert.der().clone(),
        })
    }

    /// A fresh random key.
    #[must_use]
    pub fn generate() -> Self {
        let mut seed = Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.fill_bytes(&mut seed[..]);
        Self::from_seed(*seed)
    }

    /// The public half, for the peer to pin.
    #[must_use]
    pub fn public_key(&self) -> PeerKey {
        self.public.clone()
    }

    /// The Ed25519 signature (64 bytes) over `message`.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        // The document was validated as an Ed25519 key when the key was made.
        ring::signature::Ed25519KeyPair::from_pkcs8_maybe_unchecked(&self.pkcs8)
            .map(|pair| pair.sign(message).as_ref().to_vec())
            .unwrap_or_default()
    }

    /// The PKCS#8 DER document, for sealing at rest. Handle it as a secret.
    #[must_use]
    pub fn to_pkcs8_der(&self) -> Zeroizing<Vec<u8>> {
        self.pkcs8.clone()
    }

    /// The certificate chain (one self-signed certificate) and the private key, for rustls.
    #[must_use]
    pub fn identity(&self) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
        (
            vec![self.cert.clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.pkcs8.to_vec())),
        )
    }
}

impl fmt::Debug for LinkKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("LinkKey")
            .field(&self.public.fingerprint())
            .finish()
    }
}
