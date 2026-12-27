//! Protocol `pair.v1`: the code handshake in which Wrapt dials the machine (D2).

use std::time::{Duration, SystemTime};

use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    claim::PairingToken,
    code::{CODE_TTL, MAX_WRONG, PairingCode},
    key::{Error, MachineKey, PublicKey},
    metadata::{Metadata, MetadataError, canonical_json, parse_canonical},
    wire::{b64, lp, mac, mac_ok, random, unb64, unb64_array},
};

/// The protocol name, also the first element of every transcript.
pub const PROTOCOL: &str = "pair.v1";
/// Protocol `pair.v2` (OV4c D5): `pair.v1` plus the link direction and Wrapt's link key under the
/// code's MAC.
pub const PROTOCOL_V2: &str = "pair.v2";
/// Protocol `pair.v2-token` (OV4d2 D1): `pair.v2` with the one-time pairing token in place of the
/// code. The token never travels; both sides prove it with MACs under a key derived from it.
pub const PROTOCOL_V2_TOKEN: &str = "pair.v2-token";
/// How long one handshake (`hello` to `join`) stays open.
const HANDSHAKE_TTL: Duration = Duration::from_secs(60);

/// `POST /wrapt-pairing/v1/hello`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloRequest {
    /// `pair.v1`.
    pub protocol: String,
    /// 16 random bytes, base64url.
    pub wrapt_nonce: String,
}

/// The machine's answer to `hello`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloResponse {
    /// `pair.v1`.
    pub protocol: String,
    /// 16 random bytes, base64url.
    pub machine_nonce: String,
    /// 16 random bytes, base64url: the Argon2id salt of the current code.
    pub salt: String,
    /// The machine's OpenSSH public key line.
    pub machine_key: String,
}

/// `POST /wrapt-pairing/v1/join`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    /// Echo of the `hello` nonce.
    pub wrapt_nonce: String,
    /// Echo of the machine's nonce.
    pub machine_nonce: String,
    /// The pending pairing's id.
    pub pairing_id: String,
    /// The core's URL the machine will call.
    pub core_url: String,
    /// HMAC-SHA256 over `T("wrapt")`, base64url.
    pub wrapt_mac: String,
    /// The link Wrapt wants (`pair.v2` only; required there, refused in `pair.v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkInfo>,
}

/// Which side dials the link (OV4c D5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkDirection {
    /// Wrapt dials the machine's pairing port.
    WraptDials,
    /// The machine dials Wrapt.
    RunnerDials,
}

impl LinkDirection {
    /// The wire name, as it enters the transcript.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WraptDials => "wrapt_dials",
            Self::RunnerDials => "runner_dials",
        }
    }
}

/// What `pair.v2` adds: the link direction and Wrapt's link public key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkInfo {
    /// Who dials.
    pub direction: LinkDirection,
    /// Wrapt's OpenSSH public key line.
    pub wrapt_key: String,
}

/// The machine's answer to `join`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinResponse {
    /// The canonical metadata text; the MAC and the signature cover exactly this string.
    pub metadata: String,
    /// HMAC-SHA256 over `T("machine") ‖ metadata`, base64url.
    pub machine_mac: String,
    /// Ed25519 over the same bytes, base64url.
    pub signature: String,
}

/// What the machine keeps after a successful `join`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Joined {
    /// The core URL named by Wrapt.
    pub core_url: String,
    /// The pairing id named by Wrapt.
    pub pairing_id: String,
    /// The link of a `pair.v2` join; `None` for `pair.v1`.
    pub link: Option<LinkInfo>,
}

/// Why the machine refused a `hello` or `join`.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum JoinError {
    /// The MAC does not match: wrong code.
    #[error("code invalid")]
    CodeInvalid,
    /// A token join named another Wrapt key than the one provisioned with the token.
    #[error("wrapt key mismatch")]
    WraptKeyMismatch,
    /// The code is older than ten minutes; it was replaced.
    #[error("code expired")]
    CodeExpired,
    /// No open handshake matches the nonces (never opened, used, or older than 60 s).
    #[error("no handshake")]
    NoHandshake,
    /// The protocol is not one this session speaks.
    #[error("protocol mismatch")]
    ProtocolMismatch,
    /// A field is not valid base64url of the right size.
    #[error("malformed request")]
    Malformed,
    /// The machine has no randomness.
    #[error("OS randomness unavailable")]
    Randomness,
}

impl From<Error> for JoinError {
    fn from(_: Error) -> Self {
        Self::Randomness
    }
}

/// The key of a token handshake (OV4d2 D1): `HMAC-SHA256(token bytes, lp(label) ‖ lp(salt))`.
fn derive_token(secret: &[u8; 32], salt: &[u8; 16]) -> [u8; 32] {
    let mut data = Vec::new();
    lp(&mut data, b"pair.v2-token/key");
    lp(&mut data, salt);
    let tag = mac(secret, &data);
    let mut out = [0_u8; 32];
    if tag.len() == 32 {
        out.copy_from_slice(&tag);
    }
    out
}

/// The key derivation of D2: Argon2id, 19456 KiB, 2 passes, 1 lane, 32 bytes.
fn derive(code: &PairingCode, salt: &[u8; 16]) -> Option<[u8; 32]> {
    let params = Params::new(19456, 2, 1, Some(32)).ok()?;
    let mut out = [0_u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(code.normalized().as_bytes(), salt, &mut out)
        .ok()?;
    Some(out)
}

/// `T(role)`: the length-prefixed transcript.
fn transcript(
    (protocol, link): (&str, Option<&LinkInfo>),
    role: &str,
    wrapt_nonce: &[u8],
    machine_nonce: &[u8],
    machine_key: &str,
    pairing_id: &str,
    core_url: &str,
) -> Vec<u8> {
    let mut t = Vec::new();
    lp(&mut t, protocol.as_bytes());
    lp(&mut t, role.as_bytes());
    lp(&mut t, wrapt_nonce);
    lp(&mut t, machine_nonce);
    lp(&mut t, machine_key.as_bytes());
    lp(&mut t, pairing_id.as_bytes());
    lp(&mut t, core_url.as_bytes());
    if let Some(link) = link {
        lp(&mut t, link.direction.as_str().as_bytes());
        lp(&mut t, link.wrapt_key.as_bytes());
    }
    t
}

fn known_protocol(protocol: &str) -> Option<&'static str> {
    match protocol {
        PROTOCOL => Some(PROTOCOL),
        PROTOCOL_V2 => Some(PROTOCOL_V2),
        PROTOCOL_V2_TOKEN => Some(PROTOCOL_V2_TOKEN),
        _ => None,
    }
}

fn machine_message(transcript: &[u8], metadata: &str) -> Vec<u8> {
    let mut m = transcript.to_vec();
    lp(&mut m, metadata.as_bytes());
    m
}

struct Open {
    protocol: &'static str,
    /// The salt this handshake's key derives from (token mode: fresh per `hello`).
    salt: [u8; 16],
    wrapt_nonce: [u8; 16],
    machine_nonce: [u8; 16],
    at: SystemTime,
}

struct CodeState {
    code: PairingCode,
    salt: [u8; 16],
    wrong: u32,
}

struct TokenState {
    secret: Zeroizing<[u8; 32]>,
    wrapt_key: PublicKey,
}

enum Secret {
    Code(CodeState),
    Token(TokenState),
}

/// The machine's pairing state: the current code (or the token and Wrapt's key), its
/// wrong-attempt count and at most one open handshake. The clock is a parameter so tests control
/// it.
pub struct MachineSession {
    secret: Secret,
    created_at: SystemTime,
    open: Option<Open>,
}

impl MachineSession {
    /// A session with a fresh code made at `now`.
    ///
    /// # Errors
    /// [`Error::Randomness`] when the OS has no randomness.
    pub fn new(now: SystemTime) -> Result<Self, Error> {
        Ok(Self {
            secret: Secret::Code(CodeState {
                code: PairingCode::generate()?,
                salt: random()?,
                wrong: 0,
            }),
            created_at: now,
            open: None,
        })
    }

    /// A session that waits for Wrapt with the one-time `token` (OV4d2): it speaks
    /// `pair.v2-token` only, accepts a join only when it names `wrapt_key` (the key provisioned
    /// with the token), has no code, never rotates and counts no wrong tries.
    #[must_use]
    pub fn with_token(token: &PairingToken, wrapt_key: PublicKey, now: SystemTime) -> Self {
        Self {
            secret: Secret::Token(TokenState {
                secret: Zeroizing::new(token.secret_bytes()),
                wrapt_key,
            }),
            created_at: now,
            open: None,
        }
    }

    /// True for a session made by [`Self::with_token`].
    #[must_use]
    pub fn is_token(&self) -> bool {
        matches!(self.secret, Secret::Token(_))
    }

    fn rotate(&mut self, now: SystemTime) -> Result<(), Error> {
        if let Secret::Code(c) = &mut self.secret {
            c.code = PairingCode::generate()?;
            c.salt = random()?;
            c.wrong = 0;
        }
        self.created_at = now;
        self.open = None;
        Ok(())
    }

    fn expired(&self, now: SystemTime) -> bool {
        matches!(self.secret, Secret::Code(_))
            && now
                .duration_since(self.created_at)
                .is_ok_and(|age| age > CODE_TTL)
    }

    /// The code to show, replaced first when it has expired.
    ///
    /// # Errors
    /// [`Error::Randomness`] when a replacement cannot be made; [`Error::NoCode`] for a token
    /// session (it never shows a code).
    pub fn current_code(&mut self, now: SystemTime) -> Result<PairingCode, Error> {
        if self.is_token() {
            return Err(Error::NoCode);
        }
        if self.expired(now) {
            self.rotate(now)?;
        }
        match &self.secret {
            Secret::Code(c) => Ok(c.code.clone()),
            Secret::Token(_) => Err(Error::NoCode),
        }
    }

    /// When the shown code stops working.
    #[must_use]
    pub fn expires_at(&self) -> SystemTime {
        self.created_at + CODE_TTL
    }

    /// Opens a handshake (replacing any open one).
    ///
    /// # Errors
    /// [`JoinError::ProtocolMismatch`], [`JoinError::Malformed`], or [`JoinError::CodeExpired`]
    /// (the code was replaced; the caller shows the new one).
    pub fn hello(
        &mut self,
        req: &HelloRequest,
        key: &MachineKey,
        now: SystemTime,
    ) -> Result<HelloResponse, JoinError> {
        let protocol = known_protocol(&req.protocol).ok_or(JoinError::ProtocolMismatch)?;
        // Each mode speaks its own protocols only: no downgrade, no confusion.
        if self.is_token() != (protocol == PROTOCOL_V2_TOKEN) {
            return Err(JoinError::ProtocolMismatch);
        }
        let wrapt_nonce = unb64_array::<16>(&req.wrapt_nonce).ok_or(JoinError::Malformed)?;
        if self.expired(now) {
            self.rotate(now)?;
            return Err(JoinError::CodeExpired);
        }
        let machine_nonce = random::<16>()?;
        let salt = match &self.secret {
            Secret::Code(c) => c.salt,
            Secret::Token(_) => random::<16>()?,
        };
        self.open = Some(Open {
            protocol,
            salt,
            wrapt_nonce,
            machine_nonce,
            at: now,
        });
        Ok(HelloResponse {
            protocol: protocol.into(),
            machine_nonce: b64(&machine_nonce),
            salt: b64(&salt),
            machine_key: key.public_line(),
        })
    }

    /// Checks the wrapt MAC and, on success, consumes the code and answers with the signed
    /// metadata. A wrong MAC counts toward [`MAX_WRONG`]; the fifth replaces the code and salt.
    ///
    /// # Errors
    /// See [`JoinError`].
    pub fn join(
        &mut self,
        req: &JoinRequest,
        metadata: &Metadata,
        key: &MachineKey,
        now: SystemTime,
    ) -> Result<(JoinResponse, Joined), JoinError> {
        if self.expired(now) {
            self.rotate(now)?;
            return Err(JoinError::CodeExpired);
        }
        let wrapt_nonce = unb64_array::<16>(&req.wrapt_nonce).ok_or(JoinError::Malformed)?;
        let machine_nonce = unb64_array::<16>(&req.machine_nonce).ok_or(JoinError::Malformed)?;
        let tag = unb64(&req.wrapt_mac).ok_or(JoinError::Malformed)?;
        let open = self.open.take().ok_or(JoinError::NoHandshake)?;
        let fresh = now
            .duration_since(open.at)
            .is_ok_and(|age| age <= HANDSHAKE_TTL);
        if !fresh || open.wrapt_nonce != wrapt_nonce || open.machine_nonce != machine_nonce {
            return Err(JoinError::NoHandshake);
        }
        // `pair.v2` carries a link and `pair.v1` must not (a downgrade or a confused client).
        match (open.protocol, &req.link) {
            (PROTOCOL, None) => {}
            (PROTOCOL_V2, Some(link)) if PublicKey::parse(&link.wrapt_key).is_ok() => {}
            (PROTOCOL_V2_TOKEN, Some(link))
                if link.direction == LinkDirection::WraptDials
                    && PublicKey::parse(&link.wrapt_key).is_ok() => {}
            _ => return Err(JoinError::Malformed),
        }
        let link = req.link.as_ref();
        let k = match &self.secret {
            Secret::Code(c) => derive(&c.code, &open.salt).ok_or(JoinError::Randomness)?,
            Secret::Token(t) => {
                // The token alone must not decide which controller the machine pins.
                let same = link
                    .and_then(|l| PublicKey::parse(&l.wrapt_key).ok())
                    .is_some_and(|k| k.as_bytes() == t.wrapt_key.as_bytes());
                if !same {
                    return Err(JoinError::WraptKeyMismatch);
                }
                derive_token(&t.secret, &open.salt)
            }
        };
        let line = key.public_line();
        let t_wrapt = transcript(
            (open.protocol, link),
            "wrapt",
            &wrapt_nonce,
            &machine_nonce,
            &line,
            &req.pairing_id,
            &req.core_url,
        );
        if !mac_ok(&k, &t_wrapt, &tag) {
            // A token cannot be guessed or replaced, so wrong tries are not counted: counting
            // would only let anyone burn it.
            if let Secret::Code(c) = &mut self.secret {
                c.wrong += 1;
                if c.wrong >= MAX_WRONG {
                    self.rotate(now)?;
                }
            }
            return Err(JoinError::CodeInvalid);
        }
        // A `pair.v1` answer must stay byte-identical to OV4b's, whose parser rejects the `link`
        // field, so the link versions go out in `pair.v2` only.
        let canonical = if open.protocol == PROTOCOL {
            canonical_json(&Metadata {
                link: None,
                ..metadata.clone()
            })
        } else {
            canonical_json(metadata)
        };
        let t_machine = transcript(
            (open.protocol, link),
            "machine",
            &wrapt_nonce,
            &machine_nonce,
            &line,
            &req.pairing_id,
            &req.core_url,
        );
        let message = machine_message(&t_machine, &canonical);
        let response = JoinResponse {
            machine_mac: b64(&mac(&k, &message)),
            signature: key.sign_b64(&message),
            metadata: canonical,
        };
        let joined = Joined {
            core_url: req.core_url.clone(),
            pairing_id: req.pairing_id.clone(),
            link: req.link.clone(),
        };
        // The code works once; a token session consumes nothing (the agent decides).
        if !self.is_token() {
            self.rotate(now)?;
        }
        Ok((response, joined))
    }
}

/// Why Wrapt rejected the machine's side of the handshake.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HandshakeError {
    /// The machine speaks another protocol.
    #[error("protocol mismatch")]
    Protocol,
    /// A field is not valid base64url or a key line.
    #[error("malformed machine message")]
    Encoding,
    /// `finish` was called before `join_request`.
    #[error("handshake out of order")]
    Order,
    /// The machine MAC does not verify: it did not know the code, or something changed.
    #[error("machine MAC invalid")]
    MacInvalid,
    /// The signature does not verify under the key the machine showed.
    #[error("machine signature invalid")]
    SignatureInvalid,
    /// The metadata is not canonical or not valid.
    #[error("machine metadata invalid: {0}")]
    Metadata(#[from] MetadataError),
    /// The key derivation failed.
    #[error("key derivation failed")]
    Derivation,
    /// No randomness.
    #[error("OS randomness unavailable")]
    Randomness,
}

/// A machine whose MAC and signature verified.
#[derive(Debug, Clone)]
pub struct VerifiedMachine {
    /// The machine's key.
    pub public_key: PublicKey,
    /// Its OpenSSH public key line.
    pub public_key_line: String,
    /// `SHA256:<base64>`.
    pub fingerprint: String,
    /// The parsed metadata.
    pub metadata: Metadata,
    /// The exact canonical text that was verified.
    pub metadata_json: String,
}

struct Derived {
    k: [u8; 32],
    transcript_machine: Vec<u8>,
    key: PublicKey,
}

/// Wrapt's side of the handshake.
pub struct ClientHandshake {
    secret: ClientSecret,
    protocol: &'static str,
    link: Option<LinkInfo>,
    core_url: String,
    pairing_id: String,
    wrapt_nonce: [u8; 16],
    derived: Option<Derived>,
}

enum ClientSecret {
    Code(PairingCode),
    Token(Zeroizing<[u8; 32]>),
}

impl std::fmt::Debug for ClientHandshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientHandshake(<redacted>)")
    }
}

impl ClientHandshake {
    /// Starts a handshake for `code`, naming `core_url` and `pairing_id` to the machine.
    ///
    /// # Errors
    /// [`HandshakeError::Randomness`].
    pub fn new(
        code: PairingCode,
        core_url: &str,
        pairing_id: &str,
    ) -> Result<Self, HandshakeError> {
        Self::build(PROTOCOL, None, code, core_url, pairing_id)
    }

    /// Starts a `pair.v2` handshake that also hands the machine Wrapt's link key and direction.
    /// `core_url` may be empty for [`LinkDirection::WraptDials`].
    ///
    /// # Errors
    /// [`HandshakeError::Randomness`].
    pub fn new_v2(
        code: PairingCode,
        core_url: &str,
        pairing_id: &str,
        link: LinkInfo,
    ) -> Result<Self, HandshakeError> {
        Self::build(PROTOCOL_V2, Some(link), code, core_url, pairing_id)
    }

    /// Starts a `pair.v2-token` handshake (OV4d2): the token proves itself through MACs and is
    /// never sent. `core_url` is empty; the link direction is [`LinkDirection::WraptDials`].
    ///
    /// # Errors
    /// [`HandshakeError::Randomness`].
    pub fn new_token(
        token: &PairingToken,
        pairing_id: &str,
        link: LinkInfo,
    ) -> Result<Self, HandshakeError> {
        Self::build_with(
            PROTOCOL_V2_TOKEN,
            Some(link),
            ClientSecret::Token(Zeroizing::new(token.secret_bytes())),
            "",
            pairing_id,
        )
    }

    fn build(
        protocol: &'static str,
        link: Option<LinkInfo>,
        code: PairingCode,
        core_url: &str,
        pairing_id: &str,
    ) -> Result<Self, HandshakeError> {
        Self::build_with(
            protocol,
            link,
            ClientSecret::Code(code),
            core_url,
            pairing_id,
        )
    }

    fn build_with(
        protocol: &'static str,
        link: Option<LinkInfo>,
        secret: ClientSecret,
        core_url: &str,
        pairing_id: &str,
    ) -> Result<Self, HandshakeError> {
        Ok(Self {
            protocol,
            link,
            secret,
            core_url: core_url.to_string(),
            pairing_id: pairing_id.to_string(),
            wrapt_nonce: random().map_err(|_| HandshakeError::Randomness)?,
            derived: None,
        })
    }

    /// The `hello` body.
    #[must_use]
    pub fn hello_request(&self) -> HelloRequest {
        HelloRequest {
            protocol: self.protocol.into(),
            wrapt_nonce: b64(&self.wrapt_nonce),
        }
    }

    /// Derives the key from the machine's salt and builds the `join` body.
    ///
    /// # Errors
    /// The machine's answer is malformed or speaks another protocol.
    pub fn join_request(&mut self, hello: &HelloResponse) -> Result<JoinRequest, HandshakeError> {
        if hello.protocol != self.protocol {
            return Err(HandshakeError::Protocol);
        }
        let machine_nonce =
            unb64_array::<16>(&hello.machine_nonce).ok_or(HandshakeError::Encoding)?;
        let salt = unb64_array::<16>(&hello.salt).ok_or(HandshakeError::Encoding)?;
        let key = PublicKey::parse(&hello.machine_key).map_err(|_| HandshakeError::Encoding)?;
        let k = match &self.secret {
            ClientSecret::Code(code) => derive(code, &salt).ok_or(HandshakeError::Derivation)?,
            ClientSecret::Token(secret) => derive_token(secret, &salt),
        };
        let t_wrapt = transcript(
            (self.protocol, self.link.as_ref()),
            "wrapt",
            &self.wrapt_nonce,
            &machine_nonce,
            &hello.machine_key,
            &self.pairing_id,
            &self.core_url,
        );
        let wrapt_mac = b64(&mac(&k, &t_wrapt));
        self.derived = Some(Derived {
            k,
            transcript_machine: transcript(
                (self.protocol, self.link.as_ref()),
                "machine",
                &self.wrapt_nonce,
                &machine_nonce,
                &hello.machine_key,
                &self.pairing_id,
                &self.core_url,
            ),
            key,
        });
        Ok(JoinRequest {
            wrapt_nonce: b64(&self.wrapt_nonce),
            machine_nonce: hello.machine_nonce.clone(),
            pairing_id: self.pairing_id.clone(),
            core_url: self.core_url.clone(),
            wrapt_mac,
            link: self.link.clone(),
        })
    }

    /// Checks the machine MAC and signature over the exact metadata text and parses it.
    ///
    /// # Errors
    /// See [`HandshakeError`].
    pub fn finish(&self, resp: &JoinResponse) -> Result<VerifiedMachine, HandshakeError> {
        let d = self.derived.as_ref().ok_or(HandshakeError::Order)?;
        let message = machine_message(&d.transcript_machine, &resp.metadata);
        let tag = unb64(&resp.machine_mac).ok_or(HandshakeError::Encoding)?;
        if !mac_ok(&d.k, &message, &tag) {
            return Err(HandshakeError::MacInvalid);
        }
        let signature = unb64(&resp.signature).ok_or(HandshakeError::Encoding)?;
        if !d.key.verify(&message, &signature) {
            return Err(HandshakeError::SignatureInvalid);
        }
        let metadata = parse_canonical(&resp.metadata)?;
        Ok(VerifiedMachine {
            public_key_line: d.key.line().to_string(),
            fingerprint: d.key.fingerprint(),
            public_key: d.key.clone(),
            metadata,
            metadata_json: resp.metadata.clone(),
        })
    }
}
