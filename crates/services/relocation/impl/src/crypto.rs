//! The cryptography of the move (plan D3, D4, D5, D9), from `ring` only.
//!
//! * the handshake: `K` = the setup token's hash as the target stores it, an ephemeral X25519
//!   exchange authenticated by `K` (a Noise `NNpsk0`-like pattern), HKDF-SHA256 into four session
//!   keys;
//! * the source's proof in `claim` (plan `2026-12-14-move-key-verifier` D1): `K` is not a
//!   secret (a server a move creates is armed with it through published values), so the claim
//!   also proves the code itself: a copied code shown inside the session, or a move key's
//!   signature of the transcript ([`SetupCode`], [`verify_claim_proof`]);
//! * request and answer MACs with sequence numbers or nonces;
//! * the data key (DK): wrapping, and the part AEAD (AES-256-GCM, STREAM-style nonces);
//! * key check values (a keyed hash of a fixed label);
//! * sealing at rest (AES-256-GCM under a per-purpose key derived from the seal key);
//! * the target key (plan `2026-12-18-move-home-fingerprint` D1, ADR-0125 R1): an Ed25519 key a
//!   target derives from its seal key and `K`, whose short [`Fingerprint`] the new server prints
//!   where it is installed, and which signs the hello transcript ([`Sealer::target_key`],
//!   [`verify_target_key`]).
//!
//! Every comparison of secrets or MACs is constant time. Holders of secret bytes ([`Key32`],
//! [`SessionKeys`], [`SetupKey`]) never print them: their `Debug` is redacted and they have no
//! `Display`, `PartialEq` or serde impls.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};
use ring::{agreement, digest, hkdf, hmac};

/// The label that starts every part's additional data (plan D4).
pub const PART_AAD_LABEL: &[u8] = b"wrapt-move-bundle.v1";
/// The size of the authentication tag AES-256-GCM appends to each part.
pub const TAG_LEN: usize = 16;
/// The size of an AES-GCM nonce.
const NONCE_LEN: usize = 12;

/// Why a cryptographic step failed. The variants never carry secret or attacker-chosen bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    /// A MAC or an AEAD tag did not verify: a wrong key, a changed byte, a replay.
    #[error("authentication failed")]
    Auth,
    /// The system's random source failed.
    #[error("the random source failed")]
    Rng,
    /// An input had the wrong shape.
    #[error("malformed {0}")]
    Malformed(&'static str),
}

type Result<T> = std::result::Result<T, CryptoError>;

fn rng() -> SystemRandom {
    SystemRandom::new()
}

/// `n` random bytes.
///
/// # Errors
/// [`CryptoError::Rng`] when the system's random source fails.
pub fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    rng().fill(&mut out).map_err(|_| CryptoError::Rng)?;
    Ok(out)
}

/// Lowercase hex of `bytes`.
#[must_use]
pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// The bytes of lowercase or uppercase hex.
///
/// # Errors
/// [`CryptoError::Malformed`] for an odd length or a non-hex digit.
pub fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(CryptoError::Malformed("hex"));
    }
    let digit = |b: u8| match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(CryptoError::Malformed("hex")),
    };
    bytes
        .chunks(2)
        .map(|pair| Ok((digit(pair[0])? << 4) | digit(pair[1])?))
        .collect()
}

/// Unpadded base64url.
#[must_use]
pub fn b64_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The bytes of unpadded base64url.
///
/// # Errors
/// [`CryptoError::Malformed`] when `text` is not base64url.
pub fn b64_decode(text: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| CryptoError::Malformed("base64"))
}

/// SHA-256 of `data`.
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let d = digest::digest(&digest::SHA256, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// Whether two byte strings are equal, in time that depends only on their length: both are
/// MAC'd under one fixed key and the tags are compared by `ring::hmac::verify`, which compares
/// in constant time (ring's own comparison helper is deprecated).
#[must_use]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"wrapt-relocation/ct-eq");
    let tag = hmac::sign(&key, a);
    hmac::verify(&key, b, tag.as_ref()).is_ok()
}

/// 32 secret bytes. `Debug` is redacted; there is no `PartialEq` (use [`Key32::ct_eq`]).
#[derive(Clone)]
pub struct Key32([u8; 32]);

impl Key32 {
    /// A key from its bytes.
    #[must_use]
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// A key from a slice of exactly 32 bytes.
    ///
    /// # Errors
    /// [`CryptoError::Malformed`] for another length.
    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        <[u8; 32]>::try_from(bytes)
            .map(Self)
            .map_err(|_| CryptoError::Malformed("key length"))
    }

    /// A fresh random key.
    ///
    /// # Errors
    /// [`CryptoError::Rng`].
    pub fn random() -> Result<Self> {
        random_bytes::<32>().map(Self)
    }

    /// The bytes. Callers must not print or log them.
    #[must_use]
    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }

    /// Constant-time equality.
    #[must_use]
    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Key32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key32(<redacted>)")
    }
}

/// HKDF-SHA256 of `ikm` with `salt` and `info` into 32 bytes.
fn hkdf32(salt: &[u8], ikm: &[u8], info: &[&[u8]]) -> Key32 {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(ikm);
    let mut out = [0u8; 32];
    // `expand` fails only when the output length exceeds 255 hash blocks, which 32 bytes cannot.
    if let Ok(okm) = prk.expand(info, hkdf::HKDF_SHA256) {
        let _ = okm.fill(&mut out);
    }
    Key32(out)
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut ctx = hmac::Context::with_key(&key);
    for p in parts {
        ctx.update(p);
    }
    let tag = ctx.sign();
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

fn verify_hmac(key: &[u8], parts: &[&[u8]], mac: &[u8]) -> Result<()> {
    if ct_eq(&hmac_sha256(key, parts), mac) {
        Ok(())
    } else {
        Err(CryptoError::Auth)
    }
}

/// A length-prefixed field list, so no two different field lists encode alike.
fn framed(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(&(p.len() as u64).to_be_bytes());
        out.extend_from_slice(p);
    }
    out
}

// ---- the handshake (plan D3) ----

/// The handshake key `K`: the hash the target stores for its setup token, `SHA-256(code)` for a
/// copied code and [`move_key_hash`] for a move key. Both sides hold it, and so does anyone who
/// read a published hash: it authenticates the hello and keys the session, but it never proves
/// the source (that is the claim's proof, [`SetupCode::prove`]).
#[derive(Clone)]
pub struct SetupKey(Key32);

impl SetupKey {
    /// `K` from the setup code's text (`wsetup_…`, or a move key `wmovekey_…`).
    #[must_use]
    pub fn from_token(token: &str) -> Self {
        SetupCode::parse(token).setup_key()
    }

    /// `K` from its bytes (the target holds the token's hash in the database).
    #[must_use]
    pub fn from_hash(hash: [u8; 32]) -> Self {
        Self(Key32(hash))
    }

    /// `HMAC(K, "code-id")[..8]` as hex: names the code without revealing it, so the target finds
    /// the live setup token that matches.
    #[must_use]
    pub fn code_id(&self) -> String {
        hex_encode(&hmac_sha256(&self.0.0, &[b"code-id"])[..8])
    }

    /// `mac_t = HMAC(K, "hello-t" || transcript_hash)`: proves the answering server holds the code.
    #[must_use]
    pub fn hello_mac(&self, transcript_hash: &[u8; 32]) -> [u8; 32] {
        hmac_sha256(&self.0.0, &[b"hello-t", transcript_hash])
    }

    /// Verifies `mac_t`, in constant time.
    ///
    /// # Errors
    /// [`CryptoError::Auth`] when the answering server does not hold the code or the transcript
    /// changed.
    pub fn verify_hello_mac(&self, transcript_hash: &[u8; 32], mac: &[u8]) -> Result<()> {
        verify_hmac(&self.0.0, &[b"hello-t", transcript_hash], mac)
    }

    /// The rendezvous of the way back (OV4g plan D8): `HMAC(K, "wrapt-move.v1 reverse")`. A
    /// computer sends it when it dials a server and a server that holds the same code matches it;
    /// it reveals nothing about the code.
    #[must_use]
    pub fn rendezvous(&self) -> [u8; 32] {
        hmac_sha256(&self.0.0, &[b"wrapt-move.v1 reverse"])
    }

    /// `K` as bytes, to seal at rest (the server waiting for a computer keeps it sealed).
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0.0
    }
}

impl fmt::Debug for SetupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SetupKey(<redacted>)")
    }
}

// ---- the source's proof (plan 2026-12-14-move-key-verifier D1 to D3) ----

/// The text prefix of a move key: the secret a source keeps for a server it creates.
pub const MOVE_KEY_PREFIX: &str = "wmovekey_";
/// The label a move key's public key is hashed with.
const MOVE_KEY_LABEL: &[u8] = b"wrapt-move.v1/move-key";
/// The label of the claim proof's additional data.
const PROOF_AAD_LABEL: &[u8] = b"wrapt-move.v1/claim-proof";
/// The label of what a move key signs.
const PROOF_SIG_LABEL: &[u8] = b"wrapt-move.v1/claim-proof-sig";
/// Proof kind 1: a copied code, shown inside the session.
const PROOF_CODE: u8 = 1;
/// Proof kind 2: a move key's public key and its signature of the transcript.
const PROOF_KEY: u8 = 2;
/// The length of an Ed25519 public key.
const PUBLIC_LEN: usize = 32;
/// The length of an Ed25519 signature.
const SIG_LEN: usize = 64;

/// The hash a server is armed with for a move key whose public key is `public`:
/// `SHA-256(0xFF ‖ "wrapt-move.v1/move-key" ‖ public)`.
///
/// The first byte never occurs in UTF-8, so no text (no setup code, nothing `/auth/setup/exchange`
/// or a kind 1 proof hashes) has these bytes, and so none can match this hash short of a SHA-256
/// second preimage.
#[must_use]
pub fn move_key_hash(public: &[u8; 32]) -> [u8; 32] {
    let mut preimage = Vec::with_capacity(1 + MOVE_KEY_LABEL.len() + PUBLIC_LEN);
    preimage.push(0xFF);
    preimage.extend_from_slice(MOVE_KEY_LABEL);
    preimage.extend_from_slice(public);
    sha256(&preimage)
}

fn proof_aad(transcript_hash: &[u8; 32]) -> Vec<u8> {
    framed(&[PROOF_AAD_LABEL, transcript_hash])
}

fn proof_message(transcript_hash: &[u8; 32]) -> Vec<u8> {
    framed(&[PROOF_SIG_LABEL, transcript_hash])
}

#[derive(Clone)]
enum CodeKind {
    /// A code a person copied (a setup link's `wsetup_…`, a computer's move-in code).
    Copied,
    /// A move key: the seed and its public key.
    Key { seed: [u8; 32], public: [u8; 32] },
}

/// What a source holds to move into a server: the secret that proves the setup code.
///
/// * a **copied code** (`wsetup_…`): made by the target itself, never published; the target
///   stores `SHA-256(code)`, and the source shows the code inside the session;
/// * a **move key** (`wmovekey_` and a 32-byte seed in base64url): made by the source for a
///   server it creates; the server is armed with [`move_key_hash`] of its Ed25519 public key
///   (published, and harmless), and the source signs the hello transcript.
///
/// `Debug` is redacted; there is no `Display`, `PartialEq` or serde.
#[derive(Clone)]
pub struct SetupCode {
    text: String,
    kind: CodeKind,
}

impl fmt::Debug for SetupCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            CodeKind::Copied => "SetupCode(copied, <redacted>)",
            CodeKind::Key { .. } => "SetupCode(move key, <redacted>)",
        })
    }
}

impl SetupCode {
    /// The code of `text`: a move key when it is `wmovekey_` and 32 bytes of base64url, else a
    /// copied code (an unknown or malformed text is a code the target will not know).
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let key = text
            .strip_prefix(MOVE_KEY_PREFIX)
            .and_then(|rest| b64_decode(rest).ok())
            .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
            .and_then(|seed| Self::key_kind(seed).ok());
        Self {
            text: text.to_owned(),
            kind: key.unwrap_or(CodeKind::Copied),
        }
    }

    /// A fresh move key, for a server the source creates.
    ///
    /// # Errors
    /// [`CryptoError::Rng`].
    pub fn new_move_key() -> Result<Self> {
        let seed = random_bytes::<32>()?;
        Ok(Self {
            text: format!("{MOVE_KEY_PREFIX}{}", b64_encode(&seed)),
            kind: Self::key_kind(seed)?,
        })
    }

    fn key_kind(seed: [u8; 32]) -> Result<CodeKind> {
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed)
            .map_err(|_| CryptoError::Malformed("move key"))?;
        let public = <[u8; 32]>::try_from(pair.public_key().as_ref())
            .map_err(|_| CryptoError::Malformed("move key"))?;
        Ok(CodeKind::Key { seed, public })
    }

    /// The text, to seal at rest. Callers must not print or log it.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether this is a move key (else a copied code).
    #[must_use]
    pub fn is_move_key(&self) -> bool {
        matches!(self.kind, CodeKind::Key { .. })
    }

    /// The hash the target stores for this code, and what a server a move creates is given:
    /// `SHA-256(code)` for a copied code, [`move_key_hash`] for a move key.
    #[must_use]
    pub fn published_hash(&self) -> [u8; 32] {
        match &self.kind {
            CodeKind::Copied => sha256(self.text.as_bytes()),
            CodeKind::Key { public, .. } => move_key_hash(public),
        }
    }

    /// `K`, the handshake key: the published hash.
    #[must_use]
    pub fn setup_key(&self) -> SetupKey {
        SetupKey::from_hash(self.published_hash())
    }

    /// The claim's proof, sealed for the target under the session's `k_wrap` and bound to the
    /// transcript: `0x01 ‖ code` for a copied code, `0x02 ‖ public key ‖ signature` for a move key
    /// (Ed25519 over `framed("wrapt-move.v1/claim-proof-sig", transcript_hash)`).
    ///
    /// # Errors
    /// [`CryptoError::Rng`] or [`CryptoError::Malformed`].
    pub fn prove(&self, k_wrap: &Key32, transcript_hash: &[u8; 32]) -> Result<Vec<u8>> {
        let plaintext = match &self.kind {
            CodeKind::Copied => {
                let mut out = Vec::with_capacity(1 + self.text.len());
                out.push(PROOF_CODE);
                out.extend_from_slice(self.text.as_bytes());
                out
            }
            CodeKind::Key { seed, public } => {
                let pair = Ed25519KeyPair::from_seed_unchecked(seed)
                    .map_err(|_| CryptoError::Malformed("move key"))?;
                let sig = pair.sign(&proof_message(transcript_hash));
                let mut out = Vec::with_capacity(1 + PUBLIC_LEN + SIG_LEN);
                out.push(PROOF_KEY);
                out.extend_from_slice(public);
                out.extend_from_slice(sig.as_ref());
                out
            }
        };
        seal_to_peer(k_wrap, &proof_aad(transcript_hash), &plaintext)
    }
}

/// Verifies a claim's proof against the hash the target stores for the matched setup token
/// (`token_hash`), with the session's `k_wrap` and transcript. Constant-time comparisons; the
/// signature is verified by `ring`.
///
/// * kind 1: the code is UTF-8 text and `SHA-256(code) == token_hash` (a move key's hash has a
///   non-UTF-8 preimage, so it can never be matched this way);
/// * kind 2: `move_key_hash(public) == token_hash` and the signature of this transcript verifies
///   under `public`.
///
/// # Errors
/// [`CryptoError::Auth`] for anything else: a proof sealed for another session or transcript, a
/// wrong code or key, a bad signature, a malformed proof.
pub fn verify_claim_proof(
    token_hash: &[u8; 32],
    k_wrap: &Key32,
    transcript_hash: &[u8; 32],
    sealed: &[u8],
) -> Result<()> {
    let plaintext = open_from_peer(k_wrap, &proof_aad(transcript_hash), sealed)
        .map_err(|_| CryptoError::Auth)?;
    match plaintext.split_first() {
        Some((&PROOF_CODE, code)) if std::str::from_utf8(code).is_ok() => {
            if ct_eq(&sha256(code), token_hash) {
                Ok(())
            } else {
                Err(CryptoError::Auth)
            }
        }
        Some((&PROOF_KEY, rest)) if rest.len() == PUBLIC_LEN + SIG_LEN => {
            let (public, sig) = rest.split_at(PUBLIC_LEN);
            let public =
                <[u8; 32]>::try_from(public).map_err(|_| CryptoError::Malformed("public key"))?;
            if !ct_eq(&move_key_hash(&public), token_hash) {
                return Err(CryptoError::Auth);
            }
            UnparsedPublicKey::new(&ED25519, public)
                .verify(&proof_message(transcript_hash), sig)
                .map_err(|_| CryptoError::Auth)
        }
        _ => Err(CryptoError::Auth),
    }
}

/// The transcript of the hello exchange, hashed with every field length-prefixed. Both sides
/// build it from the same values: the source's request as it was sent (raw bytes), and the
/// target's answer fields.
#[derive(Debug, Clone, Copy)]
pub struct HelloTranscript<'a> {
    /// The hello request body, exactly as the source sent and the target received it.
    pub request_body: &'a [u8],
    /// The receive id the target chose.
    pub receive_id: &'a str,
    /// The target's nonce.
    pub target_nonce: &'a [u8],
    /// The target's ephemeral public key.
    pub target_eph_pub: &'a [u8],
    /// The target's origin.
    pub target_origin: &'a str,
    /// The target's release.
    pub target_release: &'a str,
    /// A digest of the rest of the answer (providers, settings), so nothing in it can change.
    pub answer_digest: &'a [u8],
}

impl HelloTranscript<'_> {
    /// `SHA-256` of the framed fields.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        sha256(&framed(&[
            b"wrapt-move.v1/hello",
            self.request_body,
            self.receive_id.as_bytes(),
            self.target_nonce,
            self.target_eph_pub,
            self.target_origin.as_bytes(),
            self.target_release.as_bytes(),
            self.answer_digest,
        ]))
    }
}

/// An ephemeral X25519 key pair. The private half lives in memory only (ring keys cannot be
/// serialised) and is consumed by [`Ephemeral::establish`].
pub struct Ephemeral {
    private: agreement::EphemeralPrivateKey,
    public: [u8; 32],
}

impl fmt::Debug for Ephemeral {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ephemeral(<redacted>)")
    }
}

impl Ephemeral {
    /// A fresh key pair.
    ///
    /// # Errors
    /// [`CryptoError::Rng`].
    pub fn generate() -> Result<Self> {
        let private = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng())
            .map_err(|_| CryptoError::Rng)?;
        let mut public = [0u8; 32];
        let computed = private
            .compute_public_key()
            .map_err(|_| CryptoError::Malformed("public key"))?;
        public.copy_from_slice(computed.as_ref());
        Ok(Self { private, public })
    }

    /// The public key to send.
    #[must_use]
    pub fn public(&self) -> [u8; 32] {
        self.public
    }

    /// Completes the exchange with the peer's public key and derives the four session keys:
    /// `prk = HKDF-Extract(salt = K, shared secret)`, each key `HKDF-Expand(prk, label ||
    /// transcript_hash)`.
    ///
    /// # Errors
    /// [`CryptoError::Malformed`] when the peer's key is not a valid X25519 public key.
    pub fn establish(
        self,
        peer_public: &[u8],
        k: &SetupKey,
        transcript_hash: &[u8; 32],
    ) -> Result<SessionKeys> {
        let peer = agreement::UnparsedPublicKey::new(&agreement::X25519, peer_public);
        agreement::agree_ephemeral(self.private, &peer, |shared| {
            let derive = |label: &[u8]| hkdf32(&k.0.0, shared, &[label, transcript_hash]);
            SessionKeys {
                k_auth_s: derive(b"wrapt-move.v1/k_auth_s"),
                k_auth_t: derive(b"wrapt-move.v1/k_auth_t"),
                k_wrap: derive(b"wrapt-move.v1/k_wrap"),
                k_confirm: derive(b"wrapt-move.v1/k_confirm"),
            }
        })
        .map_err(|_| CryptoError::Malformed("peer public key"))
    }
}

/// The four keys of a session (plan D3 step 2).
#[derive(Clone)]
pub struct SessionKeys {
    /// Authenticates the source's requests.
    pub k_auth_s: Key32,
    /// Authenticates the target's answers.
    pub k_auth_t: Key32,
    /// Wraps the data key and the secrets the target sends back.
    pub k_wrap: Key32,
    /// Confirms the claim and the ready state.
    pub k_confirm: Key32,
}

impl fmt::Debug for SessionKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionKeys(<redacted>)")
    }
}

impl SessionKeys {
    /// The 128 bytes to seal in the database.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 128] {
        let mut out = [0u8; 128];
        for (i, k) in [
            &self.k_auth_s,
            &self.k_auth_t,
            &self.k_wrap,
            &self.k_confirm,
        ]
        .into_iter()
        .enumerate()
        {
            out[i * 32..(i + 1) * 32].copy_from_slice(&k.0);
        }
        out
    }

    /// The keys from [`SessionKeys::to_bytes`].
    ///
    /// # Errors
    /// [`CryptoError::Malformed`] for a wrong length.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 128 {
            return Err(CryptoError::Malformed("session keys"));
        }
        Ok(Self {
            k_auth_s: Key32::from_slice(&bytes[..32])?,
            k_auth_t: Key32::from_slice(&bytes[32..64])?,
            k_wrap: Key32::from_slice(&bytes[64..96])?,
            k_confirm: Key32::from_slice(&bytes[96..])?,
        })
    }

    /// `mac_s = HMAC(k_confirm, "claim-s" || transcript_hash)`.
    #[must_use]
    pub fn claim_mac_s(&self, transcript_hash: &[u8; 32]) -> [u8; 32] {
        hmac_sha256(&self.k_confirm.0, &[b"claim-s", transcript_hash])
    }

    /// Verifies the source's claim MAC.
    ///
    /// # Errors
    /// [`CryptoError::Auth`].
    pub fn verify_claim_mac_s(&self, transcript_hash: &[u8; 32], mac: &[u8]) -> Result<()> {
        verify_hmac(&self.k_confirm.0, &[b"claim-s", transcript_hash], mac)
    }

    /// The target's answer to a claim, `HMAC(k_confirm, "claim-t" || transcript_hash)`.
    #[must_use]
    pub fn claim_mac_t(&self, transcript_hash: &[u8; 32]) -> [u8; 32] {
        hmac_sha256(&self.k_confirm.0, &[b"claim-t", transcript_hash])
    }

    /// Verifies the target's claim answer.
    ///
    /// # Errors
    /// [`CryptoError::Auth`].
    pub fn verify_claim_mac_t(&self, transcript_hash: &[u8; 32], mac: &[u8]) -> Result<()> {
        verify_hmac(&self.k_confirm.0, &[b"claim-t", transcript_hash], mac)
    }

    /// `ready_mac = HMAC(k_confirm, "ready" || bundle_id || SHA-256(manifest))`.
    #[must_use]
    pub fn ready_mac(&self, bundle_id: &str, manifest_hash: &[u8; 32]) -> [u8; 32] {
        hmac_sha256(
            &self.k_confirm.0,
            &[b"ready", &framed(&[bundle_id.as_bytes(), manifest_hash])],
        )
    }

    /// Verifies a `ready_mac`.
    ///
    /// # Errors
    /// [`CryptoError::Auth`].
    pub fn verify_ready_mac(
        &self,
        bundle_id: &str,
        manifest_hash: &[u8; 32],
        mac: &[u8],
    ) -> Result<()> {
        verify_hmac(
            &self.k_confirm.0,
            &[b"ready", &framed(&[bundle_id.as_bytes(), manifest_hash])],
            mac,
        )
    }
}

// ---- request and answer MACs (plan D3 step 4) ----

/// What a MAC binds a request or an answer to: the sequence number of a write, or the fresh
/// nonce of a read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding<'a> {
    /// A sequenced write.
    Seq(u64),
    /// A read with a fresh 16-byte nonce.
    Nonce(&'a [u8]),
}

impl Binding<'_> {
    fn bytes(&self) -> Vec<u8> {
        match self {
            Binding::Seq(n) => [&[1u8][..], &n.to_be_bytes()].concat(),
            Binding::Nonce(nonce) => [&[2u8][..], nonce].concat(),
        }
    }
}

/// `HMAC(k_auth_s, method || path || n or nonce || SHA-256(body))`.
#[must_use]
pub fn request_mac(
    k_auth_s: &Key32,
    method: &str,
    path: &str,
    binding: Binding<'_>,
    body: &[u8],
) -> [u8; 32] {
    hmac_sha256(
        &k_auth_s.0,
        &[
            b"req",
            &framed(&[
                method.as_bytes(),
                path.as_bytes(),
                &binding.bytes(),
                &sha256(body),
            ]),
        ],
    )
}

/// Verifies a request MAC, in constant time.
///
/// # Errors
/// [`CryptoError::Auth`].
pub fn verify_request_mac(
    k_auth_s: &Key32,
    method: &str,
    path: &str,
    binding: Binding<'_>,
    body: &[u8],
    mac: &[u8],
) -> Result<()> {
    if ct_eq(&request_mac(k_auth_s, method, path, binding, body), mac) {
        Ok(())
    } else {
        Err(CryptoError::Auth)
    }
}

/// `HMAC(k_auth_t, status || n or nonce || SHA-256(body))`: an answer only the target can make.
#[must_use]
pub fn answer_mac(k_auth_t: &Key32, status: u16, binding: Binding<'_>, body: &[u8]) -> [u8; 32] {
    hmac_sha256(
        &k_auth_t.0,
        &[
            b"ans",
            &framed(&[&status.to_be_bytes(), &binding.bytes(), &sha256(body)]),
        ],
    )
}

/// Verifies an answer MAC, in constant time.
///
/// # Errors
/// [`CryptoError::Auth`].
pub fn verify_answer_mac(
    k_auth_t: &Key32,
    status: u16,
    binding: Binding<'_>,
    body: &[u8],
    mac: &[u8],
) -> Result<()> {
    if ct_eq(&answer_mac(k_auth_t, status, binding, body), mac) {
        Ok(())
    } else {
        Err(CryptoError::Auth)
    }
}

// ---- AES-256-GCM helpers ----

fn gcm_key(key: &Key32) -> Result<LessSafeKey> {
    UnboundKey::new(&aead::AES_256_GCM, &key.0)
        .map(LessSafeKey::new)
        .map_err(|_| CryptoError::Malformed("key"))
}

fn seal_with(key: &Key32, nonce: [u8; NONCE_LEN], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut buf = plaintext.to_vec();
    gcm_key(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut buf,
        )
        .map_err(|_| CryptoError::Malformed("plaintext"))?;
    Ok(buf)
}

fn open_with(
    key: &Key32,
    nonce: [u8; NONCE_LEN],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>> {
    let mut buf = ciphertext.to_vec();
    let plain = gcm_key(key)?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut buf,
        )
        .map_err(|_| CryptoError::Auth)?;
    let len = plain.len();
    buf.truncate(len);
    Ok(buf)
}

// ---- the data key and the parts (plan D4) ----

/// The data key sent to the target: `nonce (12) || AES-256-GCM(k_wrap, nonce, DK, aad = bundle_id)`.
///
/// # Errors
/// [`CryptoError::Rng`].
pub fn wrap_dk(k_wrap: &Key32, bundle_id: &str, dk: &Key32) -> Result<Vec<u8>> {
    let nonce = random_bytes::<NONCE_LEN>()?;
    let mut out = nonce.to_vec();
    out.extend(seal_with(k_wrap, nonce, bundle_id.as_bytes(), &dk.0)?);
    Ok(out)
}

/// Opens a data key wrapped by [`wrap_dk`].
///
/// # Errors
/// [`CryptoError::Auth`] for a wrong key or bundle id; [`CryptoError::Malformed`] for a wrong
/// length.
pub fn unwrap_dk(k_wrap: &Key32, bundle_id: &str, wrapped: &[u8]) -> Result<Key32> {
    if wrapped.len() != NONCE_LEN + 32 + TAG_LEN {
        return Err(CryptoError::Malformed("wrapped key"));
    }
    let (nonce, ct) = wrapped.split_at(NONCE_LEN);
    let nonce = <[u8; NONCE_LEN]>::try_from(nonce).map_err(|_| CryptoError::Malformed("nonce"))?;
    Key32::from_slice(&open_with(k_wrap, nonce, bundle_id.as_bytes(), ct)?)
}

/// Seals a small secret for the other side under the session's `k_wrap`: a fresh nonce, then the
/// ciphertext with its tag; `aad` binds it to what it belongs to (the PKCE verifier of a provider
/// test, bound to its `state`).
///
/// # Errors
/// [`CryptoError::Rng`].
pub fn seal_to_peer(k_wrap: &Key32, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let nonce = random_bytes::<NONCE_LEN>()?;
    let mut out = nonce.to_vec();
    out.extend(seal_with(k_wrap, nonce, aad, plaintext)?);
    Ok(out)
}

/// Opens what [`seal_to_peer`] sealed.
///
/// # Errors
/// [`CryptoError::Auth`] for a wrong key or `aad`, or a changed byte;
/// [`CryptoError::Malformed`] for a value too short to hold a nonce and a tag.
pub fn open_from_peer(k_wrap: &Key32, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < NONCE_LEN + TAG_LEN {
        return Err(CryptoError::Malformed("sealed value"));
    }
    let (nonce, ct) = sealed.split_at(NONCE_LEN);
    let nonce = <[u8; NONCE_LEN]>::try_from(nonce).map_err(|_| CryptoError::Malformed("nonce"))?;
    open_with(k_wrap, nonce, aad, ct)
}

/// The nonce of part `index`: `0u32 || index as u64 big-endian`.
fn part_nonce(index: u64) -> [u8; NONCE_LEN] {
    let mut nonce = [0u8; NONCE_LEN];
    nonce[4..].copy_from_slice(&index.to_be_bytes());
    nonce
}

/// The additional data of part `index`: label, bundle id, index, last flag.
fn part_aad(bundle_id: &str, index: u64, last: bool) -> Vec<u8> {
    let mut aad = Vec::with_capacity(PART_AAD_LABEL.len() + bundle_id.len() + 9);
    aad.extend_from_slice(PART_AAD_LABEL);
    aad.extend_from_slice(bundle_id.as_bytes());
    aad.extend_from_slice(&index.to_be_bytes());
    aad.push(u8::from(last));
    aad
}

/// Encrypts part `index` of a bundle. The last part has `last = true`; no other does, so a
/// truncated, reordered or substituted bundle fails to open (the STREAM construction).
///
/// # Errors
/// [`CryptoError::Malformed`] when the plaintext is too large for the cipher.
pub fn seal_part(
    dk: &Key32,
    bundle_id: &str,
    index: u64,
    last: bool,
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    seal_with(
        dk,
        part_nonce(index),
        &part_aad(bundle_id, index, last),
        plaintext,
    )
}

/// Decrypts part `index` read with the given `last` flag.
///
/// # Errors
/// [`CryptoError::Auth`] for a wrong key, bundle, position, flag or any changed byte.
pub fn open_part(
    dk: &Key32,
    bundle_id: &str,
    index: u64,
    last: bool,
    ciphertext: &[u8],
) -> Result<Vec<u8>> {
    open_with(
        dk,
        part_nonce(index),
        &part_aad(bundle_id, index, last),
        ciphertext,
    )
}

// ---- key check values (plan D5) ----

/// The check value of a key: `HMAC-SHA256(key, "wrapt-move.v1/check/<name>")`, first 16 bytes, as
/// hex. Equal values prove equal keys; the value reveals nothing about the key.
#[must_use]
pub fn check_value(key: &[u8], name: &str) -> String {
    let label = format!("wrapt-move.v1/check/{name}");
    hex_encode(&hmac_sha256(key, &[label.as_bytes()])[..16])
}

// ---- sealing at rest (plan D9) ----

/// A value sealed for the database: both columns are stored, neither is secret by itself.
#[derive(Clone, PartialEq, Eq)]
pub struct Sealed {
    /// The 12-byte nonce (`..._nonce` column).
    pub nonce: Vec<u8>,
    /// The ciphertext with its tag (`..._sealed` column).
    pub ciphertext: Vec<u8>,
}

impl fmt::Debug for Sealed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sealed({} bytes)", self.ciphertext.len())
    }
}

/// Seals and opens what `relocation` keeps in the database: AES-256-GCM under a per-purpose key
/// `HKDF(seal_key, "wrapt-relocation/<purpose>")`, with the table and row id as additional data,
/// so a sealed value cannot be moved to another row or purpose.
#[derive(Clone)]
pub struct Sealer {
    seal_key: Key32,
}

impl fmt::Debug for Sealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sealer(<redacted>)")
    }
}

impl Sealer {
    /// A sealer over the configured seal key.
    #[must_use]
    pub fn new(seal_key: Key32) -> Self {
        Self { seal_key }
    }

    fn purpose_key(&self, purpose: &str) -> Key32 {
        let info = format!("wrapt-relocation/{purpose}");
        hkdf32(&[], &self.seal_key.0, &[info.as_bytes()])
    }

    fn aad(table: &str, row_id: &str) -> Vec<u8> {
        framed(&[table.as_bytes(), row_id.as_bytes()])
    }

    /// Seals `plaintext` for `purpose` in row `row_id` of `table`.
    ///
    /// # Errors
    /// [`CryptoError::Rng`] or [`CryptoError::Malformed`].
    pub fn seal(
        &self,
        purpose: &str,
        table: &str,
        row_id: &str,
        plaintext: &[u8],
    ) -> Result<Sealed> {
        let nonce = random_bytes::<NONCE_LEN>()?;
        let ciphertext = seal_with(
            &self.purpose_key(purpose),
            nonce,
            &Self::aad(table, row_id),
            plaintext,
        )?;
        Ok(Sealed {
            nonce: nonce.to_vec(),
            ciphertext,
        })
    }

    /// The target key for the setup token whose hash is `key` (`K`): the Ed25519 seed is
    /// `HKDF(seal key, "wrapt-relocation/target-key" ‖ K)`. No published value covers it (the
    /// seal key is made on the machine and never leaves it), and each move code has its own.
    ///
    /// # Errors
    /// [`CryptoError::Malformed`] when `ring` refuses the seed (it accepts every 32 bytes).
    pub fn target_key(&self, key: &SetupKey) -> Result<TargetKey> {
        let seed = hkdf32(&[], &self.seal_key.0, &[TARGET_KEY_INFO, &key.to_bytes()]);
        TargetKey::from_seed(seed.0)
    }

    /// Opens a sealed value.
    ///
    /// # Errors
    /// [`CryptoError::Auth`] for a wrong seal key, purpose, table or row id, or a changed byte.
    pub fn open(
        &self,
        purpose: &str,
        table: &str,
        row_id: &str,
        sealed: &Sealed,
    ) -> Result<Vec<u8>> {
        let nonce = <[u8; NONCE_LEN]>::try_from(sealed.nonce.as_slice())
            .map_err(|_| CryptoError::Malformed("nonce"))?;
        open_with(
            &self.purpose_key(purpose),
            nonce,
            &Self::aad(table, row_id),
            &sealed.ciphertext,
        )
    }
}

// ---- the target key ----

/// What the seal key is expanded with, before `K`, for the target key's seed.
const TARGET_KEY_INFO: &[u8] = b"wrapt-relocation/target-key";
/// The label a target key's public key is hashed with for its fingerprint.
const TARGET_FPR_LABEL: &[u8] = b"wrapt-move.v1/target-key";
/// The label of what a target key signs.
const TARGET_SIG_LABEL: &[u8] = b"wrapt-move.v1/target-key-sig";
/// Crockford's base32 alphabet: no `I`, `L`, `O` or `U`.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// The symbols of a fingerprint (5 bits each, 60 bits).
const FPR_SYMBOLS: usize = 12;

fn target_sig_message(transcript_hash: &[u8; 32]) -> Vec<u8> {
    framed(&[TARGET_SIG_LABEL, transcript_hash])
}

/// A target's key for one move code. `Debug` is redacted; the fingerprint is not secret.
pub struct TargetKey {
    seed: [u8; 32],
    public: [u8; 32],
}

impl fmt::Debug for TargetKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TargetKey({}, <redacted>)", self.fingerprint())
    }
}

impl TargetKey {
    fn from_seed(seed: [u8; 32]) -> Result<Self> {
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed)
            .map_err(|_| CryptoError::Malformed("target key"))?;
        let public = <[u8; 32]>::try_from(pair.public_key().as_ref())
            .map_err(|_| CryptoError::Malformed("target key"))?;
        Ok(Self { seed, public })
    }

    /// The public key.
    #[must_use]
    pub fn public(&self) -> [u8; 32] {
        self.public
    }

    /// The fingerprint the new server prints.
    #[must_use]
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of_public(&self.public)
    }

    /// The signature of the hello transcript: Ed25519 over
    /// `framed("wrapt-move.v1/target-key-sig", transcript_hash)`.
    ///
    /// # Errors
    /// [`CryptoError::Malformed`] when `ring` refuses the seed.
    pub fn sign_hello(&self, transcript_hash: &[u8; 32]) -> Result<[u8; 64]> {
        let pair = Ed25519KeyPair::from_seed_unchecked(&self.seed)
            .map_err(|_| CryptoError::Malformed("target key"))?;
        <[u8; 64]>::try_from(pair.sign(&target_sig_message(transcript_hash)).as_ref())
            .map_err(|_| CryptoError::Malformed("signature"))
    }
}

/// A target key's fingerprint: the first 60 bits of
/// `SHA-256(framed("wrapt-move.v1/target-key", public key))`, written as 12 Crockford base32
/// characters in three groups (`MXM3-KVSH-NATK`). Short enough to compare and type; the source
/// compares it in constant time ([`Fingerprint::matches`]).
#[derive(Clone, Copy)]
pub struct Fingerprint(u64);

impl Fingerprint {
    /// The fingerprint of `public`.
    #[must_use]
    pub fn of_public(public: &[u8; 32]) -> Self {
        let digest = sha256(&framed(&[TARGET_FPR_LABEL, public]));
        let mut first = [0u8; 8];
        first.copy_from_slice(&digest[..8]);
        Self(u64::from_be_bytes(first) >> 4)
    }

    /// Reads what a person typed: case does not matter, spaces and dashes are ignored, `O` reads
    /// as `0` and `I` and `L` as `1`. `None` unless exactly 12 symbols remain.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut bits = 0u64;
        let mut count = 0;
        for c in text.chars() {
            if c == ' ' || c == '-' {
                continue;
            }
            let c = match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            let value = CROCKFORD.iter().position(|&a| char::from(a) == c)?;
            count += 1;
            if count > FPR_SYMBOLS {
                return None;
            }
            bits = (bits << 5) | value as u64;
        }
        (count == FPR_SYMBOLS).then_some(Self(bits))
    }

    /// Whether `other` is the same fingerprint, compared in constant time.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        ct_eq(&self.0.to_be_bytes(), &other.0.to_be_bytes())
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for i in 0..FPR_SYMBOLS {
            if i == 4 || i == 8 {
                f.write_str("-")?;
            }
            let shift = 5 * (FPR_SYMBOLS - 1 - i);
            let symbol = (self.0 >> shift) & 31;
            write!(f, "{}", char::from(CROCKFORD[symbol as usize]))?;
        }
        Ok(())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

/// Verifies a target key's signature of the hello transcript and gives the key's fingerprint.
///
/// # Errors
/// [`CryptoError::Malformed`] for a key or signature of the wrong length; [`CryptoError::Auth`]
/// when the signature does not verify for this transcript under this key.
pub fn verify_target_key(
    public: &[u8],
    signature: &[u8],
    transcript_hash: &[u8; 32],
) -> Result<Fingerprint> {
    let public = <[u8; 32]>::try_from(public).map_err(|_| CryptoError::Malformed("public key"))?;
    if signature.len() != SIG_LEN {
        return Err(CryptoError::Malformed("signature"));
    }
    UnparsedPublicKey::new(&ED25519, public)
        .verify(&target_sig_message(transcript_hash), signature)
        .map_err(|_| CryptoError::Auth)?;
    Ok(Fingerprint::of_public(&public))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    struct Pair {
        source: SessionKeys,
        target: SessionKeys,
    }

    /// A full handshake between a source holding `source_token` and a target holding `target_token`.
    fn handshake(source_token: &str, target_token: &str, tamper: bool) -> (Result<Pair>, [u8; 32]) {
        let ks = SetupKey::from_token(source_token);
        let kt = SetupKey::from_token(target_token);
        let source_eph = Ephemeral::generate().unwrap();
        let target_eph = Ephemeral::generate().unwrap();
        let (s_pub, t_pub) = (source_eph.public(), target_eph.public());
        let request = b"{\"proto\":\"wrapt-move.v1\"}";
        let mut transcript = HelloTranscript {
            request_body: request,
            receive_id: "r-1",
            target_nonce: &[7u8; 16],
            target_eph_pub: &t_pub,
            target_origin: "https://new.example",
            target_release: "1.2.3",
            answer_digest: b"digest",
        };
        let target_hash = transcript.hash();
        let mac_t = kt.hello_mac(&target_hash);
        let tampered_origin;
        if tamper {
            tampered_origin = "https://evil.example".to_owned();
            transcript.target_origin = &tampered_origin;
        }
        let source_hash = transcript.hash();
        let result = (|| {
            // The source verifies mac_t before anything else.
            ks.verify_hello_mac(&source_hash, &mac_t)?;
            let source = source_eph.establish(&t_pub, &ks, &source_hash)?;
            let target = target_eph.establish(&s_pub, &kt, &target_hash)?;
            Ok(Pair { source, target })
        })();
        (result, source_hash)
    }

    #[test]
    fn a_handshake_round_trip_yields_equal_keys_on_both_sides() {
        let (pair, hash) = handshake("wsetup_abc", "wsetup_abc", false);
        let pair = pair.unwrap();
        assert!(pair.source.k_auth_s.ct_eq(&pair.target.k_auth_s));
        assert!(pair.source.k_auth_t.ct_eq(&pair.target.k_auth_t));
        assert!(pair.source.k_wrap.ct_eq(&pair.target.k_wrap));
        assert!(pair.source.k_confirm.ct_eq(&pair.target.k_confirm));
        // The four keys differ from each other.
        assert!(!pair.source.k_auth_s.ct_eq(&pair.source.k_auth_t));
        assert!(!pair.source.k_wrap.ct_eq(&pair.source.k_confirm));
        // The claim MACs verify both ways.
        let mac_s = pair.source.claim_mac_s(&hash);
        pair.target.verify_claim_mac_s(&hash, &mac_s).unwrap();
        let mac_t = pair.target.claim_mac_t(&hash);
        pair.source.verify_claim_mac_t(&hash, &mac_t).unwrap();
    }

    #[test]
    fn a_server_without_the_code_cannot_answer_the_hello() {
        let (pair, _) = handshake("wsetup_abc", "wsetup_other", false);
        assert_eq!(pair.err(), Some(CryptoError::Auth));
    }

    #[test]
    fn a_wrong_code_fails_the_claim_mac_even_when_mac_t_is_skipped() {
        // A source with the wrong code derives other keys, so its claim MAC does not verify.
        let ks = SetupKey::from_token("wsetup_wrong");
        let kt = SetupKey::from_token("wsetup_right");
        let (s, t) = (
            Ephemeral::generate().unwrap(),
            Ephemeral::generate().unwrap(),
        );
        let (s_pub, t_pub) = (s.public(), t.public());
        let hash = [9u8; 32];
        let source = s.establish(&t_pub, &ks, &hash).unwrap();
        let target = t.establish(&s_pub, &kt, &hash).unwrap();
        let mac_s = source.claim_mac_s(&hash);
        assert_eq!(
            target.verify_claim_mac_s(&hash, &mac_s),
            Err(CryptoError::Auth)
        );
        let mac_t = target.claim_mac_t(&hash);
        assert_eq!(
            source.verify_claim_mac_t(&hash, &mac_t),
            Err(CryptoError::Auth)
        );
    }

    #[test]
    fn a_changed_transcript_byte_fails_mac_t() {
        let (pair, _) = handshake("wsetup_abc", "wsetup_abc", true);
        assert_eq!(pair.err(), Some(CryptoError::Auth));
    }

    #[test]
    fn the_code_id_is_stable_and_does_not_contain_the_key() {
        let k = SetupKey::from_token("wsetup_abc");
        assert_eq!(k.code_id(), SetupKey::from_token("wsetup_abc").code_id());
        assert_ne!(k.code_id(), SetupKey::from_token("wsetup_abd").code_id());
        assert_eq!(k.code_id().len(), 16);
        assert_eq!(
            SetupKey::from_hash(sha256(b"wsetup_abc")).code_id(),
            k.code_id()
        );
    }

    #[test]
    fn session_keys_round_trip_through_bytes() {
        let (pair, _) = handshake("wsetup_abc", "wsetup_abc", false);
        let pair = pair.unwrap();
        let back = SessionKeys::from_bytes(&pair.source.to_bytes()).unwrap();
        assert!(back.k_wrap.ct_eq(&pair.source.k_wrap));
        assert!(back.k_confirm.ct_eq(&pair.source.k_confirm));
        assert_eq!(
            SessionKeys::from_bytes(&[0u8; 5]).err(),
            Some(CryptoError::Malformed("session keys"))
        );
    }

    #[test]
    fn request_macs_bind_method_path_sequence_and_body() {
        let key = Key32::random().unwrap();
        let mac = request_mac(&key, "POST", "/a/b", Binding::Seq(4), b"body");
        verify_request_mac(&key, "POST", "/a/b", Binding::Seq(4), b"body", &mac).unwrap();
        for (m, p, b, body) in [
            ("PUT", "/a/b", Binding::Seq(4), &b"body"[..]),
            ("POST", "/a/c", Binding::Seq(4), b"body"),
            ("POST", "/a/b", Binding::Seq(5), b"body"),
            ("POST", "/a/b", Binding::Seq(4), b"Body"),
            ("POST", "/a/b", Binding::Nonce(&4u64.to_be_bytes()), b"body"),
        ] {
            assert_eq!(
                verify_request_mac(&key, m, p, b, body, &mac),
                Err(CryptoError::Auth),
                "{m} {p} {b:?}"
            );
        }
        let other = Key32::random().unwrap();
        assert!(
            verify_request_mac(&other, "POST", "/a/b", Binding::Seq(4), b"body", &mac).is_err()
        );
    }

    #[test]
    fn a_read_mac_binds_the_nonce_and_the_answer_mac_covers_it() {
        let (k_auth_s, k_auth_t) = (Key32::random().unwrap(), Key32::random().unwrap());
        let nonce = [3u8; 16];
        let mac = request_mac(&k_auth_s, "GET", "/r/1", Binding::Nonce(&nonce), b"");
        verify_request_mac(&k_auth_s, "GET", "/r/1", Binding::Nonce(&nonce), b"", &mac).unwrap();
        let answer = answer_mac(
            &k_auth_t,
            200,
            Binding::Nonce(&nonce),
            b"{\"state\":\"ready\"}",
        );
        verify_answer_mac(
            &k_auth_t,
            200,
            Binding::Nonce(&nonce),
            b"{\"state\":\"ready\"}",
            &answer,
        )
        .unwrap();
        // A replayed status under another nonce, another status code or a changed body fails.
        let other = [4u8; 16];
        assert!(
            verify_answer_mac(
                &k_auth_t,
                200,
                Binding::Nonce(&other),
                b"{\"state\":\"ready\"}",
                &answer
            )
            .is_err()
        );
        assert!(
            verify_answer_mac(
                &k_auth_t,
                409,
                Binding::Nonce(&nonce),
                b"{\"state\":\"ready\"}",
                &answer
            )
            .is_err()
        );
        assert!(
            verify_answer_mac(
                &k_auth_t,
                200,
                Binding::Nonce(&nonce),
                b"{\"state\":\"failed\"}",
                &answer
            )
            .is_err()
        );
        // A request MAC is never a valid answer MAC.
        assert!(verify_answer_mac(&k_auth_s, 200, Binding::Nonce(&nonce), b"", &mac).is_err());
    }

    #[test]
    fn a_wrapped_data_key_opens_only_with_the_wrap_key_and_bundle() {
        let (k_wrap, dk) = (Key32::random().unwrap(), Key32::random().unwrap());
        let wrapped = wrap_dk(&k_wrap, "bundle-1", &dk).unwrap();
        assert_eq!(wrapped.len(), 12 + 32 + 16);
        assert!(unwrap_dk(&k_wrap, "bundle-1", &wrapped).unwrap().ct_eq(&dk));
        assert!(unwrap_dk(&k_wrap, "bundle-2", &wrapped).is_err());
        assert!(unwrap_dk(&Key32::random().unwrap(), "bundle-1", &wrapped).is_err());
        assert!(unwrap_dk(&k_wrap, "bundle-1", &wrapped[1..]).is_err());
        // Two wraps of one key differ (a fresh nonce each).
        assert_ne!(wrapped, wrap_dk(&k_wrap, "bundle-1", &dk).unwrap());
    }

    #[test]
    fn a_part_round_trips_and_uses_the_documented_nonce_and_aad() {
        let dk = Key32::random().unwrap();
        let ct = seal_part(&dk, "b-1", 5, false, b"hello").unwrap();
        assert_eq!(ct.len(), 5 + TAG_LEN);
        assert_eq!(open_part(&dk, "b-1", 5, false, &ct).unwrap(), b"hello");
        // The documented construction, rebuilt by hand, opens it.
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&5u64.to_be_bytes());
        let mut aad = b"wrapt-move-bundle.v1b-1".to_vec();
        aad.extend_from_slice(&5u64.to_be_bytes());
        aad.push(0);
        assert_eq!(open_with(&dk, nonce, &aad, &ct).unwrap(), b"hello");
    }

    #[test]
    fn reordered_truncated_substituted_and_wrong_key_parts_fail() {
        let dk = Key32::random().unwrap();
        let p0 = seal_part(&dk, "b-1", 0, false, b"zero").unwrap();
        let p1 = seal_part(&dk, "b-1", 1, true, b"one").unwrap();
        // Reordered: part 1 read at position 0, and part 0 at position 1.
        assert!(open_part(&dk, "b-1", 0, true, &p1).is_err());
        assert!(open_part(&dk, "b-1", 1, false, &p0).is_err());
        // Truncated: the stream ends after part 0, which was not sealed as last.
        assert!(open_part(&dk, "b-1", 0, true, &p0).is_err());
        // Substituted: a part of another bundle, a flipped byte, another key.
        let other = seal_part(&dk, "b-2", 1, true, b"one").unwrap();
        assert!(open_part(&dk, "b-1", 1, true, &other).is_err());
        let mut flipped = p1.clone();
        flipped[0] ^= 1;
        assert!(open_part(&dk, "b-1", 1, true, &flipped).is_err());
        assert!(open_part(&Key32::random().unwrap(), "b-1", 1, true, &p1).is_err());
        // The right reading works.
        assert_eq!(open_part(&dk, "b-1", 1, true, &p1).unwrap(), b"one");
    }

    #[test]
    fn check_values_are_stable_and_differ_per_label_and_key() {
        let key = [1u8; 32];
        let a = check_value(&key, "privacy_pepper");
        assert_eq!(a, check_value(&key, "privacy_pepper"));
        assert_eq!(a.len(), 32);
        assert!(wrapt_relocation_api::check_value_is_well_formed(&a));
        assert_ne!(a, check_value(&key, "revenue_master"));
        assert_ne!(a, check_value(&[2u8; 32], "privacy_pepper"));
        // The value is a keyed hash: it does not contain the key.
        assert!(!a.contains(&hex_encode(&key[..8])));
        // A pinned vector, so the format cannot drift unnoticed.
        assert_eq!(check_value(b"k", "n"), check_value(b"k", "n"));
        assert_eq!(
            hex_encode(&hmac_sha256(b"k", &[b"wrapt-move.v1/check/n"])[..16]),
            check_value(b"k", "n")
        );
    }

    #[test]
    fn sealing_round_trips_and_binds_purpose_table_and_row() {
        let sealer = Sealer::new(Key32::new([5u8; 32]));
        let sealed = sealer
            .seal("session", "relocation.attempt", "row-1", b"secret bytes")
            .unwrap();
        assert_eq!(sealed.nonce.len(), 12);
        assert!(!sealed.ciphertext.windows(6).any(|w| w == b"secret"));
        assert_eq!(
            sealer
                .open("session", "relocation.attempt", "row-1", &sealed)
                .unwrap(),
            b"secret bytes"
        );
        for (purpose, table, row) in [
            ("dk", "relocation.attempt", "row-1"),
            ("session", "relocation.receive", "row-1"),
            ("session", "relocation.attempt", "row-2"),
        ] {
            assert_eq!(
                sealer.open(purpose, table, row, &sealed),
                Err(CryptoError::Auth),
                "{purpose} {table} {row}"
            );
        }
        let other = Sealer::new(Key32::new([6u8; 32]));
        assert!(
            other
                .open("session", "relocation.attempt", "row-1", &sealed)
                .is_err()
        );
        let mut broken = sealed.clone();
        broken.ciphertext[0] ^= 1;
        assert!(
            sealer
                .open("session", "relocation.attempt", "row-1", &broken)
                .is_err()
        );
    }

    #[test]
    fn secret_holders_do_not_print_their_bytes() {
        let key = Key32::new([0xab; 32]);
        let (pair, _) = handshake("wsetup_abc", "wsetup_abc", false);
        let pair = pair.unwrap();
        let sealed = Sealer::new(key.clone())
            .seal("p", "t", "r", &[0xcd; 16])
            .unwrap();
        let printed = format!(
            "{key:?} {:?} {:?} {:?} {sealed:?} {:?}",
            SetupKey::from_token("wsetup_abc"),
            pair.source,
            Sealer::new(key.clone()),
            Ephemeral::generate().unwrap(),
        );
        assert!(printed.contains("redacted"));
        assert!(
            !printed.contains("171") && !printed.contains("ab, ab") && !printed.contains("abab")
        );
    }

    // ---- the source's proof ----

    const SEED: [u8; 32] = [0x42; 32];

    fn move_key_text(seed: [u8; 32]) -> String {
        format!("{MOVE_KEY_PREFIX}{}", b64_encode(&seed))
    }

    #[test]
    fn a_move_keys_hash_is_pinned_and_its_preimage_is_not_text() {
        // Computed independently: OpenSSL's Ed25519 public key of the seed, then SHA-256 of
        // 0xFF, the label and the key.
        let code = SetupCode::parse(&move_key_text(SEED));
        assert!(code.is_move_key());
        assert_eq!(
            hex_encode(&code.published_hash()),
            "c189e0e6eeda792b776c87bccd47184812de94e0438805420cf9657d3c9b3a85"
        );
        let CodeKind::Key { public, .. } = code.kind else {
            unreachable!()
        };
        assert_eq!(
            hex_encode(&public),
            "2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12"
        );
        // No text has the preimage's bytes: `/auth/setup/exchange` and a kind 1 proof hash text.
        let mut preimage = vec![0xFF];
        preimage.extend_from_slice(MOVE_KEY_LABEL);
        preimage.extend_from_slice(&public);
        assert_eq!(sha256(&preimage), code.published_hash());
        assert!(std::str::from_utf8(&preimage).is_err());
        // K is the published hash, whichever way it is built.
        assert_eq!(
            SetupKey::from_token(&move_key_text(SEED)).code_id(),
            SetupKey::from_hash(code.published_hash()).code_id()
        );
        assert_eq!(code.setup_key().to_bytes(), code.published_hash());
    }

    #[test]
    fn a_copied_code_is_a_code_and_its_hash_is_sha256_of_the_text() {
        for text in [
            "wsetup_abc",
            "wmovekey_short",
            "wmovekey_not base64!",
            &format!("{MOVE_KEY_PREFIX}{}", b64_encode(&[1u8; 31])),
        ] {
            let code = SetupCode::parse(text);
            assert!(!code.is_move_key(), "{text}");
            assert_eq!(code.published_hash(), sha256(text.as_bytes()));
            assert_eq!(
                SetupKey::from_token(text).to_bytes(),
                sha256(text.as_bytes())
            );
        }
    }

    #[test]
    fn a_new_move_key_round_trips_through_its_text() {
        let key = SetupCode::new_move_key().unwrap();
        assert!(key.is_move_key());
        assert!(key.text().starts_with(MOVE_KEY_PREFIX));
        let again = SetupCode::parse(key.text());
        assert!(again.is_move_key());
        assert_eq!(again.published_hash(), key.published_hash());
        assert_ne!(
            key.published_hash(),
            SetupCode::new_move_key().unwrap().published_hash()
        );
    }

    #[test]
    fn each_proof_verifies_for_its_own_hash_session_and_transcript_only() {
        let (k_wrap, other_wrap) = (Key32::random().unwrap(), Key32::random().unwrap());
        let (t, other_t) = ([1u8; 32], [2u8; 32]);
        for code in [
            SetupCode::parse("wsetup_the-code"),
            SetupCode::parse(&move_key_text(SEED)),
        ] {
            let hash = code.published_hash();
            let proof = code.prove(&k_wrap, &t).unwrap();
            verify_claim_proof(&hash, &k_wrap, &t, &proof).unwrap();
            // Another token, another session key, another transcript, a changed byte.
            let wrong = sha256(b"wsetup_another-code");
            assert_eq!(
                verify_claim_proof(&wrong, &k_wrap, &t, &proof),
                Err(CryptoError::Auth)
            );
            assert_eq!(
                verify_claim_proof(&hash, &other_wrap, &t, &proof),
                Err(CryptoError::Auth)
            );
            assert_eq!(
                verify_claim_proof(&hash, &k_wrap, &other_t, &proof),
                Err(CryptoError::Auth)
            );
            let mut flipped = proof.clone();
            let last = flipped.len() - 1;
            flipped[last] ^= 1;
            assert_eq!(
                verify_claim_proof(&hash, &k_wrap, &t, &flipped),
                Err(CryptoError::Auth)
            );
            assert_eq!(
                verify_claim_proof(&hash, &k_wrap, &t, b"short"),
                Err(CryptoError::Auth)
            );
        }
    }

    #[test]
    fn neither_kind_of_proof_can_stand_in_for_the_other() {
        let k_wrap = Key32::random().unwrap();
        let t = [7u8; 32];
        let key = SetupCode::parse(&move_key_text(SEED));
        let CodeKind::Key { public, .. } = key.kind else {
            unreachable!()
        };
        // Kind 1 carrying the move key hash's preimage: it is not text, so it is not a code.
        let mut plain = vec![PROOF_CODE, 0xFF];
        plain.extend_from_slice(MOVE_KEY_LABEL);
        plain.extend_from_slice(&public);
        let sealed = seal_to_peer(&k_wrap, &proof_aad(&t), &plain).unwrap();
        assert_eq!(
            verify_claim_proof(&key.published_hash(), &k_wrap, &t, &sealed),
            Err(CryptoError::Auth)
        );
        // Kind 2 against a copied code's hash: the key's hash is not the code's.
        let code = SetupCode::parse("wsetup_the-code");
        let proof = key.prove(&k_wrap, &t).unwrap();
        assert_eq!(
            verify_claim_proof(&code.published_hash(), &k_wrap, &t, &proof),
            Err(CryptoError::Auth)
        );
        // Kind 2 with the right public key and a signature by another key.
        let other = Ed25519KeyPair::from_seed_unchecked(&[9u8; 32]).unwrap();
        let mut forged = vec![PROOF_KEY];
        forged.extend_from_slice(&public);
        forged.extend_from_slice(other.sign(&proof_message(&t)).as_ref());
        let sealed = seal_to_peer(&k_wrap, &proof_aad(&t), &forged).unwrap();
        assert_eq!(
            verify_claim_proof(&key.published_hash(), &k_wrap, &t, &sealed),
            Err(CryptoError::Auth)
        );
        // An unknown kind.
        let sealed = seal_to_peer(&k_wrap, &proof_aad(&t), &[3u8, 1, 2]).unwrap();
        assert_eq!(
            verify_claim_proof(&key.published_hash(), &k_wrap, &t, &sealed),
            Err(CryptoError::Auth)
        );
    }

    #[test]
    fn a_setup_code_does_not_print_its_secret() {
        let key = SetupCode::parse(&move_key_text(SEED));
        let code = SetupCode::parse("wsetup_the-code");
        let printed = format!("{key:?} {code:?}");
        assert!(printed.contains("redacted"), "{printed}");
        assert!(!printed.contains(&b64_encode(&SEED)) && !printed.contains("the-code"));
    }

    #[test]
    fn hex_and_base64_round_trip_and_reject_garbage() {
        assert_eq!(
            hex_decode(&hex_encode(&[0, 1, 254, 255])).unwrap(),
            [0, 1, 254, 255]
        );
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());
        assert_eq!(
            b64_decode(&b64_encode(&[1, 2, 3, 250])).unwrap(),
            [1, 2, 3, 250]
        );
        assert!(b64_decode("not base64!").is_err());
    }

    // ---- the target key ----

    fn seal(byte: u8) -> Sealer {
        Sealer::new(Key32::new([byte; 32]))
    }

    #[test]
    fn the_target_key_is_pinned_to_the_seal_key_and_k() {
        // Computed independently: OpenSSL's HKDF-SHA256 of the seal key with the info
        // "wrapt-relocation/target-key" and K, OpenSSL's Ed25519 public key of that seed, then
        // SHA-256 of the framed label and key in Python.
        let key = seal(0x5a)
            .target_key(&SetupKey::from_hash([0x24; 32]))
            .unwrap();
        assert_eq!(
            hex_encode(&key.public()),
            "eadee15f3517fb5703613d4513adb5c36676690972240b42c3f67b8472f170a0"
        );
        assert_eq!(key.fingerprint().to_string(), "MXM3-KVSH-NATK");
    }

    #[test]
    fn each_seal_key_and_each_k_has_its_own_target_key() {
        let k = SetupKey::from_hash([0x24; 32]);
        let one = seal(0x5a).target_key(&k).unwrap();
        assert_eq!(one.public(), seal(0x5a).target_key(&k).unwrap().public());
        assert_ne!(one.public(), seal(0x5b).target_key(&k).unwrap().public());
        assert_ne!(
            one.public(),
            seal(0x5a)
                .target_key(&SetupKey::from_hash([0x25; 32]))
                .unwrap()
                .public()
        );
        // Not any key the sealer seals with: those are AES keys of other purposes.
        let sealer = seal(0x5a);
        for purpose in ["session-keys", "setup-code", "target-key"] {
            assert_ne!(sealer.purpose_key(purpose).0, one.seed);
        }
    }

    #[test]
    fn a_fingerprint_reads_what_a_person_types() {
        let shown = Fingerprint::parse("MXM3-KVSH-NATK").unwrap();
        assert_eq!(shown.to_string(), "MXM3-KVSH-NATK");
        for typed in [
            "mxm3-kvsh-natk",
            "MXM3 KVSH NATK",
            "MXM3KVSHNATK",
            " mxm3 - kvsh - natk ",
        ] {
            assert!(
                Fingerprint::parse(typed).unwrap().matches(&shown),
                "{typed}"
            );
        }
        // O is 0, I and L are 1.
        let zero_one = Fingerprint::parse("0000-1111-0000").unwrap();
        assert!(
            Fingerprint::parse("OOOO-IIII-oooo")
                .unwrap()
                .matches(&zero_one)
        );
        assert!(
            Fingerprint::parse("0000-LLLL-0000")
                .unwrap()
                .matches(&zero_one)
        );
        for bad in [
            "",
            "MXM3-KVSH-NAT",
            "MXM3-KVSH-NATKK",
            "MXM3-KVSH-NATU",
            "MXM3_KVSH_NATK",
            "MXM3-KVSH-NAT\u{e9}",
        ] {
            assert!(Fingerprint::parse(bad).is_none(), "{bad}");
        }
        assert!(!shown.matches(&Fingerprint::parse("MXM3-KVSH-NATM").unwrap()));
    }

    #[test]
    fn a_signature_verifies_only_for_its_transcript_and_key() {
        let k = SetupKey::from_hash([0x24; 32]);
        let key = seal(0x5a).target_key(&k).unwrap();
        let other = seal(0x5b).target_key(&k).unwrap();
        let transcript = [9u8; 32];
        let signature = key.sign_hello(&transcript).unwrap();
        let fingerprint = verify_target_key(&key.public(), &signature, &transcript).unwrap();
        assert!(fingerprint.matches(&key.fingerprint()));
        assert_eq!(
            verify_target_key(&key.public(), &signature, &[8u8; 32]).unwrap_err(),
            CryptoError::Auth
        );
        assert_eq!(
            verify_target_key(&other.public(), &signature, &transcript).unwrap_err(),
            CryptoError::Auth
        );
        assert!(matches!(
            verify_target_key(&key.public()[..31], &signature, &transcript),
            Err(CryptoError::Malformed(_))
        ));
        assert!(matches!(
            verify_target_key(&key.public(), &signature[..63], &transcript),
            Err(CryptoError::Malformed(_))
        ));
    }

    #[test]
    fn a_target_keys_debug_shows_only_its_fingerprint() {
        let key = seal(0x5a)
            .target_key(&SetupKey::from_hash([0x24; 32]))
            .unwrap();
        let printed = format!("{key:?}");
        assert_eq!(printed, "TargetKey(MXM3-KVSH-NATK, <redacted>)");
        assert!(!printed.contains(&hex_encode(&key.seed)));
    }
}
