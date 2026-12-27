//! A virtual WebAuthn authenticator for tests (OS6h plan P14).
//!
//! It plays browser and authenticator together: it consumes the options the server sends
//! (`CreationChallengeResponse`, `RequestChallengeResponse`, unchanged) and produces the credential
//! the browser would send back (`RegisterPublicKeyCredential`, `PublicKeyCredential`, built through
//! their wire JSON so the test also exercises the format a browser posts).
//!
//! * ES256 keys from `ring`; attestation `none`; the COSE key and the authenticator data are
//!   hand-encoded.
//! * Flags: user present, user verified, attested credential data; backup eligible and backup state
//!   only when the test asks for them.
//! * A resident key is kept for the `rp_id` with the user handle of the creation options; a
//!   discoverable request (empty `allowCredentials`) picks the newest resident key of the RP and
//!   returns the user handle.
//! * The signature counter is settable: [`VirtualAuthenticator::set_next_counter`] fixes the value
//!   of the next assertion; [`VirtualAuthenticator::set_counter_step`] with 0 behaves like a
//!   synchronised passkey whose counter stays 0.
//! * Every ceremony can be signed for another origin ([`VirtualAuthenticator::set_origin`], or the
//!   `*_for_origin` calls) to test an origin mismatch.
//!
//! Production options are never weakened for it: the authenticator accepts whatever the server
//! asked for (resident key, user verification required) and refuses an excluded credential like a
//! real one.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::json;
use webauthn_rs::prelude::{
    CreationChallengeResponse, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};

const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_BE: u8 = 0x08;
const FLAG_BS: u8 = 0x10;
const FLAG_AT: u8 = 0x40;

/// Why the authenticator refused to act (what a browser would show as a failed prompt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthenticatorRefusal {
    /// The creation options exclude a credential this authenticator already holds.
    Excluded,
    /// No credential matches the request (none allowed is held, or no resident key for the RP).
    NoCredential,
}

struct Held {
    id: Vec<u8>,
    key: EcdsaKeyPair,
    rp_id: String,
    user_handle: Vec<u8>,
    resident: bool,
    backup_eligible: bool,
    backup_state: bool,
    /// The counter of the last assertion (0 right after creation).
    counter: u32,
    /// Fixed value of the next assertion, once.
    next_counter: Option<u32>,
}

/// A browser plus authenticator that holds ES256 credentials.
pub struct VirtualAuthenticator {
    origin: String,
    held: Vec<Held>,
    rng: SystemRandom,
    counter_step: u32,
    user_verified: bool,
    backup: (bool, bool),
}

impl VirtualAuthenticator {
    /// An authenticator whose browser is at `origin` (for example `https://wrapt.example`).
    pub fn new(origin: &str) -> Self {
        Self {
            origin: origin.to_owned(),
            held: Vec::new(),
            rng: SystemRandom::new(),
            counter_step: 1,
            user_verified: true,
            backup: (false, false),
        }
    }

    /// Signs later ceremonies for `origin` (a response for another origin than the server's).
    pub fn set_origin(&mut self, origin: &str) {
        self.origin = origin.to_owned();
    }

    /// How much the counter grows per assertion (default 1; 0 keeps it at 0).
    pub fn set_counter_step(&mut self, step: u32) {
        self.counter_step = step;
    }

    /// Clears the user-verified flag of later responses (a PIN-less touch).
    pub fn set_user_verified(&mut self, verified: bool) {
        self.user_verified = verified;
    }

    /// Backup eligible and backup state of credentials created from now on.
    pub fn set_backup(&mut self, eligible: bool, state: bool) {
        self.backup = (eligible, state);
    }

    /// The next assertion of `credential_id` carries exactly `counter`; later ones continue from it.
    pub fn set_next_counter(&mut self, credential_id: &[u8], counter: u32) {
        let held = self.find_mut(credential_id).expect("a held credential");
        held.next_counter = Some(counter);
    }

    /// The ids of the credentials held, oldest first.
    pub fn credential_ids(&self) -> Vec<Vec<u8>> {
        self.held.iter().map(|h| h.id.clone()).collect()
    }

    /// The id of the newest credential.
    pub fn last_credential_id(&self) -> Vec<u8> {
        self.held.last().expect("a credential").id.clone()
    }

    /// Forgets every credential (a lost device).
    pub fn forget_all(&mut self) {
        self.held.clear();
    }

    fn find_mut(&mut self, id: &[u8]) -> Option<&mut Held> {
        self.held.iter_mut().find(|h| h.id == id)
    }

    /// Answers a creation ceremony for the browser's own origin.
    pub fn create(
        &mut self,
        options: &CreationChallengeResponse,
    ) -> Result<RegisterPublicKeyCredential, AuthenticatorRefusal> {
        let origin = self.origin.clone();
        self.create_for_origin(options, &origin)
    }

    /// Answers a creation ceremony as a page at `origin`.
    pub fn create_for_origin(
        &mut self,
        options: &CreationChallengeResponse,
        origin: &str,
    ) -> Result<RegisterPublicKeyCredential, AuthenticatorRefusal> {
        let pk = &options.public_key;
        if let Some(excluded) = &pk.exclude_credentials
            && excluded
                .iter()
                .any(|e| self.held.iter().any(|h| h.id == e.id))
        {
            return Err(AuthenticatorRefusal::Excluded);
        }
        let resident = pk
            .authenticator_selection
            .as_ref()
            .is_some_and(|s| s.require_resident_key);
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &self.rng).unwrap();
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &self.rng)
                .unwrap();
        let mut id = vec![0_u8; 32];
        self.rng.fill(&mut id).unwrap();

        let rp_id = pk.rp.id.clone();
        let (be, bs) = self.backup;
        let mut flags = FLAG_UP | FLAG_AT;
        if self.user_verified {
            flags |= FLAG_UV;
        }
        if be {
            flags |= FLAG_BE;
        }
        if bs {
            flags |= FLAG_BS;
        }
        let public = key.public_key().as_ref();
        assert_eq!(public.len(), 65, "an uncompressed P-256 point");
        let mut auth_data = Vec::new();
        auth_data.extend_from_slice(digest(&SHA256, rp_id.as_bytes()).as_ref());
        auth_data.push(flags);
        auth_data.extend_from_slice(&0_u32.to_be_bytes());
        auth_data.extend_from_slice(&[0_u8; 16]); // AAGUID: none
        auth_data.extend_from_slice(&u16::try_from(id.len()).unwrap().to_be_bytes());
        auth_data.extend_from_slice(&id);
        auth_data.extend_from_slice(&cose_es256(&public[1..33], &public[33..65]));

        let attestation = attestation_none(&auth_data);
        let client_data = client_data("webauthn.create", &pk.challenge, origin);
        let wire = json!({
            "id": URL_SAFE_NO_PAD.encode(&id),
            "rawId": URL_SAFE_NO_PAD.encode(&id),
            "response": {
                "attestationObject": URL_SAFE_NO_PAD.encode(&attestation),
                "clientDataJSON": URL_SAFE_NO_PAD.encode(&client_data),
            },
            "type": "public-key",
            "extensions": {},
        });
        self.held.push(Held {
            id,
            key,
            rp_id,
            user_handle: pk.user.id.clone(),
            resident,
            backup_eligible: be,
            backup_state: bs,
            counter: 0,
            next_counter: None,
        });
        Ok(serde_json::from_value(wire).expect("the creation response parses"))
    }

    /// Answers an authentication request for the browser's own origin.
    pub fn get(
        &mut self,
        options: &RequestChallengeResponse,
    ) -> Result<PublicKeyCredential, AuthenticatorRefusal> {
        let origin = self.origin.clone();
        self.get_for_origin(options, &origin)
    }

    /// Answers an authentication request as a page at `origin`.
    pub fn get_for_origin(
        &mut self,
        options: &RequestChallengeResponse,
        origin: &str,
    ) -> Result<PublicKeyCredential, AuthenticatorRefusal> {
        let pk = &options.public_key;
        let step = self.counter_step;
        let verified = self.user_verified;
        let chosen = if pk.allow_credentials.is_empty() {
            // Discoverable: the newest resident key of this relying party.
            self.held
                .iter_mut()
                .rev()
                .find(|h| h.resident && h.rp_id == pk.rp_id)
        } else {
            self.held
                .iter_mut()
                .find(|h| h.rp_id == pk.rp_id && pk.allow_credentials.iter().any(|a| a.id == h.id))
        }
        .ok_or(AuthenticatorRefusal::NoCredential)?;

        let counter = chosen
            .next_counter
            .take()
            .unwrap_or_else(|| chosen.counter.saturating_add(step));
        chosen.counter = counter;
        let mut flags = FLAG_UP;
        if verified {
            flags |= FLAG_UV;
        }
        if chosen.backup_eligible {
            flags |= FLAG_BE;
        }
        if chosen.backup_state {
            flags |= FLAG_BS;
        }
        let mut auth_data = Vec::new();
        auth_data.extend_from_slice(digest(&SHA256, pk.rp_id.as_bytes()).as_ref());
        auth_data.push(flags);
        auth_data.extend_from_slice(&counter.to_be_bytes());

        let client_data = client_data("webauthn.get", &pk.challenge, origin);
        let mut signed = auth_data.clone();
        signed.extend_from_slice(digest(&SHA256, &client_data).as_ref());
        let signature = chosen.key.sign(&self.rng, &signed).unwrap();
        let wire = json!({
            "id": URL_SAFE_NO_PAD.encode(&chosen.id),
            "rawId": URL_SAFE_NO_PAD.encode(&chosen.id),
            "response": {
                "authenticatorData": URL_SAFE_NO_PAD.encode(&auth_data),
                "clientDataJSON": URL_SAFE_NO_PAD.encode(&client_data),
                "signature": URL_SAFE_NO_PAD.encode(signature.as_ref()),
                "userHandle": chosen.resident.then(|| URL_SAFE_NO_PAD.encode(&chosen.user_handle)),
            },
            "type": "public-key",
            "extensions": {},
        });
        Ok(serde_json::from_value(wire).expect("the assertion parses"))
    }
}

fn client_data(kind: &str, challenge: &[u8], origin: &str) -> Vec<u8> {
    json!({
        "type": kind,
        "challenge": URL_SAFE_NO_PAD.encode(challenge),
        "origin": origin,
        "crossOrigin": false,
    })
    .to_string()
    .into_bytes()
}

/// CBOR header of a major type and length.
fn cbor_head(major: u8, len: usize) -> Vec<u8> {
    let m = major << 5;
    if len < 24 {
        vec![m | u8::try_from(len).unwrap()]
    } else if len < 256 {
        vec![m | 24, u8::try_from(len).unwrap()]
    } else {
        let mut v = vec![m | 25];
        v.extend_from_slice(&u16::try_from(len).unwrap().to_be_bytes());
        v
    }
}

fn cbor_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut v = cbor_head(2, bytes.len());
    v.extend_from_slice(bytes);
    v
}

fn cbor_text(text: &str) -> Vec<u8> {
    let mut v = cbor_head(3, text.len());
    v.extend_from_slice(text.as_bytes());
    v
}

/// The COSE_Key of an ES256 public key: `{1: 2, 3: -7, -1: 1, -2: x, -3: y}` in CTAP2 canonical order.
fn cose_es256(x: &[u8], y: &[u8]) -> Vec<u8> {
    let mut v = vec![0xA5];
    v.extend_from_slice(&[0x01, 0x02]); // kty: EC2
    v.extend_from_slice(&[0x03, 0x26]); // alg: ES256 (-7)
    v.extend_from_slice(&[0x20, 0x01]); // crv: P-256
    v.push(0x21);
    v.extend(cbor_bytes(x));
    v.push(0x22);
    v.extend(cbor_bytes(y));
    v
}

/// The attestation object `{"fmt": "none", "attStmt": {}, "authData": ...}`.
fn attestation_none(auth_data: &[u8]) -> Vec<u8> {
    let mut v = vec![0xA3];
    v.extend(cbor_text("fmt"));
    v.extend(cbor_text("none"));
    v.extend(cbor_text("attStmt"));
    v.push(0xA0);
    v.extend(cbor_text("authData"));
    v.extend(cbor_bytes(auth_data));
    v
}
