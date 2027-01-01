//! The key of one start and the signatures made with it.
//!
//! The sockets lie in a folder that only the server's user can open. The signature is the second
//! lock: a program that reaches a socket all the same does not know the key, which exists only in
//! the memory of the two programs and is new at every start.

use std::fmt;

use hmac::{Hmac, Mac};
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

/// The signature of a request.
pub const SIGNATURE: &str = "x-wrapt-signature";
/// When the request was signed, in milliseconds since 1970.
pub const TIME: &str = "x-wrapt-time";
/// Who the call is for (see [`crate::caller`]).
pub const CALLER: &str = "x-wrapt-caller";
/// The signature of an answer: it proves that whoever answered knows the key too.
pub const ANSWER: &str = "x-wrapt-answer";
/// Marks a call that writes; a repeat with the same key gets the first result.
pub const IDEMPOTENCY: &str = "idempotency-key";

/// How far the time of a request may be away from the receiver's.
pub const WINDOW_MS: i64 = 30_000;

/// Which side speaks. A request of one side can never be replayed to the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The Wrapt server.
    Wrapt,
    /// The plugin.
    Plugin,
}

impl Side {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Wrapt => "wrapt",
            Self::Plugin => "plugin",
        }
    }

    /// The side at the other end.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Wrapt => Self::Plugin,
            Self::Plugin => Self::Wrapt,
        }
    }
}

/// A secret key, in JSON as 64 hex digits. It never appears in `Debug` output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct StartKey([u8; 32]);

impl fmt::Debug for StartKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StartKey(<redacted>)")
    }
}

impl From<StartKey> for String {
    fn from(key: StartKey) -> Self {
        hex(&key.0)
    }
}

impl TryFrom<String> for StartKey {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let mut key = [0; 32];
        if text.len() != 64 || !text.is_ascii() {
            return Err("a key is 64 hex digits");
        }
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16)
                .map_err(|_| "a key is 64 hex digits")?;
        }
        Ok(Self(key))
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Everything a request's signature covers.
#[derive(Debug, Clone, Copy)]
pub struct Signed<'a> {
    /// The side that sends it.
    pub side: Side,
    /// The HTTP method.
    pub method: &'a str,
    /// The path with its query.
    pub target: &'a str,
    /// The value of [`TIME`].
    pub time: &'a str,
    /// The value of [`CALLER`], empty when there is none.
    pub caller: &'a str,
    /// The value of [`IDEMPOTENCY`], empty when there is none.
    pub idempotency: &'a str,
    /// The body.
    pub body: &'a [u8],
}

impl StartKey {
    /// A new random key.
    #[must_use]
    pub fn generate() -> Self {
        let mut key = [0; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        Self(key)
    }

    /// The signature over `parts`. Each part is preceded by its length, so two different lists
    /// never give the same bytes.
    pub(crate) fn mac(&self, parts: &[&[u8]]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0)
            .unwrap_or_else(|_| unreachable!("HMAC takes a key of any length"));
        for part in parts {
            mac.update(&(part.len() as u64).to_be_bytes());
            mac.update(part);
        }
        hex(&mac.finalize().into_bytes())
    }

    /// Whether `signature` is the one over `parts`, in constant time.
    pub(crate) fn verify(&self, parts: &[&[u8]], signature: &str) -> bool {
        self.mac(parts)
            .as_bytes()
            .ct_eq(signature.as_bytes())
            .into()
    }

    /// Signs a request.
    #[must_use]
    pub fn sign(&self, request: &Signed<'_>) -> String {
        self.mac(&Self::request_parts(request, &Sha256::digest(request.body)))
    }

    /// Whether `signature` belongs to the request and its time is within [`WINDOW_MS`] of `now_ms`.
    #[must_use]
    pub fn accepts(&self, request: &Signed<'_>, signature: &str, now_ms: i64) -> bool {
        let fresh = request
            .time
            .parse::<i64>()
            .is_ok_and(|t| now_ms.abs_diff(t) <= WINDOW_MS.unsigned_abs());
        let digest = Sha256::digest(request.body);
        self.verify(&Self::request_parts(request, &digest), signature) && fresh
    }

    fn request_parts<'a>(request: &Signed<'a>, body: &'a [u8]) -> [&'a [u8]; 7] {
        [
            request.side.as_str().as_bytes(),
            request.method.as_bytes(),
            request.target.as_bytes(),
            request.time.as_bytes(),
            request.caller.as_bytes(),
            request.idempotency.as_bytes(),
            body,
        ]
    }

    /// The signature of the answer to the request that carried `request_signature`.
    #[must_use]
    pub fn sign_answer(&self, request_signature: &str, status: u16) -> String {
        self.mac(&[
            b"answer",
            request_signature.as_bytes(),
            status.to_string().as_bytes(),
        ])
    }

    /// Whether `signature` is the one of that answer.
    #[must_use]
    pub fn accepts_answer(&self, request_signature: &str, status: u16, signature: &str) -> bool {
        self.verify(
            &[
                b"answer",
                request_signature.as_bytes(),
                status.to_string().as_bytes(),
            ],
            signature,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request<'a>(side: Side, target: &'a str, time: &'a str, body: &'a [u8]) -> Signed<'a> {
        Signed {
            side,
            method: "POST",
            target,
            time,
            caller: "c",
            idempotency: "k",
            body,
        }
    }

    #[test]
    fn a_signature_covers_every_part_of_a_request() {
        let key = StartKey::generate();
        let good = request(Side::Wrapt, "/a?b=1", "1000", b"{}");
        let signature = key.sign(&good);
        assert!(key.accepts(&good, &signature, 1000));
        for changed in [
            request(Side::Plugin, "/a?b=1", "1000", b"{}"),
            request(Side::Wrapt, "/a?b=2", "1000", b"{}"),
            request(Side::Wrapt, "/a?b=1", "1001", b"{}"),
            request(Side::Wrapt, "/a?b=1", "1000", b"{ }"),
            Signed {
                caller: "d",
                ..good
            },
            Signed {
                idempotency: "",
                ..good
            },
            Signed {
                method: "GET",
                ..good
            },
        ] {
            assert!(!key.accepts(&changed, &signature, 1000), "{changed:?}");
        }
        assert!(!StartKey::generate().accepts(&good, &signature, 1000));
    }

    #[test]
    fn an_old_request_is_refused() {
        let key = StartKey::generate();
        let good = request(Side::Wrapt, "/a", "1000", b"");
        let signature = key.sign(&good);
        assert!(key.accepts(&good, &signature, 1000 + WINDOW_MS));
        assert!(!key.accepts(&good, &signature, 1001 + WINDOW_MS));
        assert!(!key.accepts(&good, &signature, 999 - WINDOW_MS));
    }

    #[test]
    fn an_answer_belongs_to_one_request_and_status() {
        let key = StartKey::generate();
        let signature = key.sign_answer("abc", 200);
        assert!(key.accepts_answer("abc", 200, &signature));
        assert!(!key.accepts_answer("abc", 500, &signature));
        assert!(!key.accepts_answer("abd", 200, &signature));
    }

    #[test]
    fn the_key_survives_json_and_never_shows() {
        let key = StartKey::generate();
        let text = serde_json::to_string(&key).unwrap();
        assert_eq!(serde_json::from_str::<StartKey>(&text).unwrap(), key);
        assert!(!format!("{key:?}").contains(&text[1..65]));
        assert!(serde_json::from_str::<StartKey>("\"zz\"").is_err());
    }
}
