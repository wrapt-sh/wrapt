//! Grant tokens (CC3 plan D2): an HMAC-SHA256 over `(prefix, issued_at, expires_at)`, base64url,
//! carried in the URL path. Everything needed to serve a request is in the token itself; only
//! revocation consults the database.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// What a token vouches for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claims {
    /// The bundle key prefix the holder may read, ending in `/`.
    pub prefix: String,
    /// When the grant was issued, in milliseconds since the Unix epoch.
    pub issued_at_ms: i64,
    /// When it stops working, in milliseconds since the Unix epoch.
    pub expires_at_ms: i64,
}

/// Why a token was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantError {
    /// Not a token of this format.
    Malformed,
    /// The signature does not match (tampered, or signed with another key).
    BadSignature,
    /// Past its expiry.
    Expired,
    /// Valid, but for a different prefix than the one asked for.
    WrongPrefix,
}

type HmacSha256 = Hmac<Sha256>;

/// Binds a signature to this use, so a MAC made for another purpose with the same key is no
/// grant.
const DOMAIN: &[u8] = b"harness-media-grant-v1\0";

fn mac_of(key: &[u8], payload: &[u8]) -> HmacSha256 {
    // HMAC takes keys of any length.
    let mut mac = HmacSha256::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    mac.update(DOMAIN);
    mac.update(payload);
    mac
}

/// Signs `claims` with `key`: `base64url(payload).base64url(mac)`, the payload being the two
/// timestamps (big-endian milliseconds) followed by the prefix.
#[must_use]
pub fn sign(key: &[u8], claims: &Claims) -> String {
    let mut payload = Vec::with_capacity(16 + claims.prefix.len());
    payload.extend_from_slice(&claims.issued_at_ms.to_be_bytes());
    payload.extend_from_slice(&claims.expires_at_ms.to_be_bytes());
    payload.extend_from_slice(claims.prefix.as_bytes());
    let tag = mac_of(key, &payload).finalize().into_bytes();
    format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&payload),
        URL_SAFE_NO_PAD.encode(tag)
    )
}

/// Verifies `token` against `key` at `now_ms`, and against `expected_prefix` when given.
///
/// # Errors
/// The first reason the token is refused.
pub fn verify(
    key: &[u8],
    token: &str,
    now_ms: i64,
    expected_prefix: Option<&str>,
) -> Result<Claims, GrantError> {
    let (payload, tag) = token.split_once('.').ok_or(GrantError::Malformed)?;
    let payload = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| GrantError::Malformed)?;
    let tag = URL_SAFE_NO_PAD
        .decode(tag)
        .map_err(|_| GrantError::Malformed)?;
    if payload.len() <= 16 {
        return Err(GrantError::Malformed);
    }
    // Constant-time comparison.
    mac_of(key, &payload)
        .verify_slice(&tag)
        .map_err(|_| GrantError::BadSignature)?;
    let (issued, rest) = payload.split_at(8);
    let (expires, prefix) = rest.split_at(8);
    let claims = Claims {
        prefix: String::from_utf8(prefix.to_vec()).map_err(|_| GrantError::Malformed)?,
        issued_at_ms: i64::from_be_bytes(issued.try_into().map_err(|_| GrantError::Malformed)?),
        expires_at_ms: i64::from_be_bytes(expires.try_into().map_err(|_| GrantError::Malformed)?),
    };
    if now_ms >= claims.expires_at_ms {
        return Err(GrantError::Expired);
    }
    if expected_prefix.is_some_and(|expected| expected != claims.prefix) {
        return Err(GrantError::WrongPrefix);
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &[u8] = b"fictional-grant-key-of-32-bytes!";

    fn claims() -> Claims {
        Claims {
            prefix: "meetings/meeting/0192f0aa-0000-7000-8000-000000000001/media/v1/r1-g1/a1/"
                .to_owned(),
            issued_at_ms: 1_000_000,
            expires_at_ms: 1_000_000 + 4 * 3600 * 1000,
        }
    }

    #[test]
    fn a_token_signed_before_the_rename_still_verifies() {
        // Unexpired playback URLs minted with the pre-rename domain must keep working.
        use base64::Engine as _;
        let claims = claims();
        let token = sign(KEY, &claims);
        let (payload, _) = token.split_once('.').unwrap();
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .unwrap();
        let mut mac = HmacSha256::new_from_slice(KEY).unwrap();
        mac.update(b"harness-media-grant-v1\0");
        mac.update(&raw);
        let old =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        let old_token = format!("{payload}.{old}");
        assert_eq!(verify(KEY, &old_token, 2_000_000, None).unwrap(), claims);
    }

    #[test]
    fn grant_token_roundtrip() {
        let token = sign(KEY, &claims());
        assert!(
            token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.'),
            "the token is path-safe: {token}"
        );
        let back = verify(KEY, &token, 2_000_000, Some(&claims().prefix)).unwrap();
        assert_eq!(back, claims());
        assert_eq!(verify(KEY, &token, 2_000_000, None).unwrap(), claims());
    }

    #[test]
    fn grant_token_rejects_tampered_expired_or_other_prefix() {
        let token = sign(KEY, &claims());
        // Tampered: flip one character of the payload and of the signature.
        let (payload, mac) = token.split_once('.').unwrap();
        let flip = |s: &str| {
            let mut b = s.as_bytes().to_vec();
            b[3] = if b[3] == b'A' { b'B' } else { b'A' };
            String::from_utf8(b).unwrap()
        };
        assert!(matches!(
            verify(KEY, &format!("{}.{mac}", flip(payload)), 2_000_000, None),
            Err(GrantError::BadSignature | GrantError::Malformed)
        ));
        assert_eq!(
            verify(KEY, &format!("{payload}.{}", flip(mac)), 2_000_000, None),
            Err(GrantError::BadSignature)
        );
        // Another key.
        assert_eq!(
            verify(b"another-fictional-key-of-32-byte", &token, 2_000_000, None),
            Err(GrantError::BadSignature)
        );
        // Expired (at the expiry instant already).
        assert_eq!(
            verify(KEY, &token, claims().expires_at_ms, None),
            Err(GrantError::Expired)
        );
        // Another prefix.
        assert_eq!(
            verify(KEY, &token, 2_000_000, Some("meetings/meeting/other/")),
            Err(GrantError::WrongPrefix)
        );
        // Garbage.
        for bad in ["", "x", "a.b.c", "....", "not a token"] {
            assert!(verify(KEY, bad, 0, None).is_err(), "{bad}");
        }
    }
}
