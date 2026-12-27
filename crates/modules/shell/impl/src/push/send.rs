//! Sending one Web Push message (OS3f T4): RFC 8291 `aes128gcm` payload encryption, the RFC 8292
//! VAPID `Authorization` header, RFC 8030 headers, and the destination policy.
//!
//! The crypto is implemented directly on RustCrypto's `p256` (key agreement and ES256), `hmac`
//! with `sha2` (HKDF, RFC 5869) and AWS-LC's AES-128-GCM, all already in the workspace: no
//! third-party Web Push crate, no `openssl` (`deny.toml` bans it), and no new dependency.
//!
//! Destination policy (SSRF, plan "Destination policy"): the endpoint is chosen by the browser's
//! push service, but it is data a person submitted, so the server never follows it blindly. It
//! must be `https`, without user information, with a DNS name (no IP literal), on the default
//! port; at send the name is resolved by us, **every** address must be public unicast, the
//! connection is pinned to a checked address, and redirects are not followed. The test policy
//! ([`PushPolicy::testing_loopback`]) opens loopback only and sends plain `http` to the fake
//! push service; it is off in production configuration.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs as _};
use std::sync::{Arc, Once};
use std::time::Duration;

use async_trait::async_trait;
use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint as _;
use p256::{PublicKey, SecretKey};
use rand::RngCore as _;
use rand::rngs::OsRng;
use sha2::Sha256;
use url::{Host, Url};

use super::keys::VapidKey;
use super::store::Subscription;

/// The longest endpoint accepted, in bytes.
pub const MAX_ENDPOINT: usize = 2048;
/// The record size announced in the `aes128gcm` header (RFC 8188); one record carries a message.
const RECORD_SIZE: u32 = 4096;
/// The most plaintext a message carries: RFC 8291 section 4 has every push service accept a body
/// of 4096 bytes, which is the 86-byte header, the plaintext, the delimiter and the 16-byte tag,
/// so 3993 bytes. The record size announced is also strictly larger than the ciphertext record
/// (RFC 8188 section 2.1).
pub const MAX_PLAINTEXT: usize = 3993;
/// How long the push service keeps an undelivered message, in seconds.
const TTL_SECONDS: u32 = 86_400;
/// How long a VAPID token is valid, in seconds (RFC 8292 allows at most 24 hours).
const VAPID_VALIDITY: i64 = 12 * 60 * 60;
/// A `429` without `Retry-After` waits this long.
const DEFAULT_SNOOZE: Duration = Duration::from_secs(60);
/// The longest a `429` makes the job wait.
const MAX_SNOOZE: Duration = Duration::from_secs(60 * 60);

// ----------------------------------------------------------------------------------- policy

/// The knobs of sending. [`PushPolicy::strict`] is production.
#[derive(Debug, Clone)]
pub struct PushPolicy {
    allow_loopback: bool,
    timeout: Duration,
}

impl PushPolicy {
    /// The production policy.
    #[must_use]
    pub const fn strict() -> Self {
        Self {
            allow_loopback: false,
            timeout: Duration::from_secs(10),
        }
    }

    /// Tests only: loopback addresses, IP-literal hosts and any port are allowed, and an `https`
    /// endpoint is sent as plain `http`, so a fake push service on an ephemeral port can answer.
    #[must_use]
    pub const fn testing_loopback() -> Self {
        Self {
            allow_loopback: true,
            timeout: Duration::from_secs(5),
        }
    }
}

impl Default for PushPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

/// Why an endpoint is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct BadEndpoint(pub &'static str);

/// Checks an endpoint without any network access: `https`, at most [`MAX_ENDPOINT`] bytes, no
/// user information, a DNS name rather than an IP literal, and the default port. Registration and
/// the sender both call it.
///
/// # Errors
/// [`BadEndpoint`] with the reason.
pub fn validate_endpoint(raw: &str, policy: &PushPolicy) -> Result<Url, BadEndpoint> {
    if raw.is_empty() || raw.len() > MAX_ENDPOINT {
        return Err(BadEndpoint("an endpoint of at most 2048 bytes"));
    }
    let url = Url::parse(raw).map_err(|_| BadEndpoint("not an absolute URL"))?;
    if url.scheme() != "https" {
        return Err(BadEndpoint("only https endpoints"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(BadEndpoint("no user information in the endpoint"));
    }
    match url.host() {
        None => return Err(BadEndpoint("the endpoint has no host")),
        Some(Host::Ipv4(_) | Host::Ipv6(_)) if !policy.allow_loopback => {
            return Err(BadEndpoint("no IP address as the host"));
        }
        _ => {}
    }
    if !policy.allow_loopback && url.port().is_some() {
        return Err(BadEndpoint("only the default port"));
    }
    Ok(url)
}

fn v4_allowed(ip: Ipv4Addr, policy: &PushPolicy) -> bool {
    if ip.is_loopback() {
        return policy.allow_loopback;
    }
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_private()
        || ip.is_link_local() // includes 169.254.169.254, the cloud metadata address
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (64..=127).contains(&b)) // carrier-grade NAT
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (18..=19).contains(&b))
        || a >= 240)
}

/// Prefixes inside `2000::/3` that are not globally reachable unicast (IANA IPv6 special-purpose
/// registry).
fn v6_special(s: [u16; 8]) -> bool {
    // 2001::/23 (IETF protocol assignments: Teredo, benchmarking 2001:2::/48, ORCHID, ...) except
    // the global exceptions: 2001:1::1/128, 2001:1::2/128, 2001:3::/32, 2001:4:112::/48,
    // 2001:20::/28 and 2001:30::/28.
    if s[0] == 0x2001 && s[1] < 0x0200 {
        let global = (s[1] == 1 && s[2..7] == [0; 5] && (s[7] == 1 || s[7] == 2))
            || s[1] == 3
            || (s[1] == 4 && s[2] == 0x0112)
            || (s[1] & 0xfff0) == 0x0020
            || (s[1] & 0xfff0) == 0x0030;
        return !global;
    }
    (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || s[0] == 0x2002 // 6to4
        || (s[0] == 0x3fff && (s[1] & 0xf000) == 0) // documentation 3fff::/20
        || (s[0] == 0x2620 && s[1] == 0x004f && s[2] == 0x8000) // direct delegation AS112
}

/// Only global unicast (`2000::/3`) minus the special-purpose ranges inside it. Everything else
/// (the unspecified and loopback addresses, IPv4-compatible, mapped and NAT64 forms, unique and
/// link local, multicast, segment-routing SIDs such as `5f00::/16`, ...) is refused.
fn v6_allowed(ip: Ipv6Addr, policy: &PushPolicy) -> bool {
    if ip.is_loopback() {
        return policy.allow_loopback;
    }
    let s = ip.segments();
    (s[0] & 0xe000) == 0x2000 && !v6_special(s)
}

/// Whether a connection to `ip` is allowed: only public unicast addresses (loopback only under
/// the test policy).
#[must_use]
pub fn address_allowed(ip: IpAddr, policy: &PushPolicy) -> bool {
    match ip {
        IpAddr::V4(v4) => v4_allowed(v4, policy),
        IpAddr::V6(v6) => v6_allowed(v6, policy),
    }
}

/// Resolves a host name; injected so the checks run without DNS.
#[async_trait]
pub trait Resolver: Send + Sync {
    /// Every address of `host`.
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>>;
}

/// The system resolver, run off the async threads.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

#[async_trait]
impl Resolver for SystemResolver {
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
        let host = host.to_owned();
        tokio::task::spawn_blocking(move || {
            (host.as_str(), port)
                .to_socket_addrs()
                .map(|addrs| addrs.map(|a| a.ip()).collect())
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

// ------------------------------------------------------------------------------------ crypto

/// The payload could not be encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    /// The browser's public key is not a P-256 point.
    #[error("the subscription's public key is not valid")]
    BadKey,
    /// The payload does not fit one record.
    #[error("the payload is too long")]
    TooLong,
    /// The cipher failed.
    #[error("encryption failed")]
    Cipher,
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    // HMAC accepts a key of any length.
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key) else {
        return [0; 32];
    };
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// HKDF (RFC 5869) with SHA-256 for an output of at most 32 bytes: one expand block.
fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let prk = hmac(salt, &[ikm]);
    let block = hmac(&prk, &[info, &[1]]);
    block[..len].to_vec()
}

/// Encrypts `plaintext` for the subscription (`ua_public`, `auth`) with a fresh sender key and
/// salt (RFC 8291, `aes128gcm`).
///
/// # Errors
/// [`CryptoError`] for a bad key or a payload that does not fit one record.
pub fn encrypt(plaintext: &[u8], ua_public: &[u8], auth: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let secret = SecretKey::random(&mut OsRng);
    let mut salt = [0_u8; 16];
    OsRng.fill_bytes(&mut salt);
    encrypt_with(plaintext, ua_public, auth, &secret, salt)
}

/// [`encrypt`] with the sender key and salt given (the RFC's test vector fixes them).
///
/// # Errors
/// [`CryptoError`] for a bad key or a payload that does not fit one record.
pub fn encrypt_with(
    plaintext: &[u8],
    ua_public: &[u8],
    auth: &[u8],
    sender: &SecretKey,
    salt: [u8; 16],
) -> Result<Vec<u8>, CryptoError> {
    if plaintext.len() > MAX_PLAINTEXT {
        return Err(CryptoError::TooLong);
    }
    let ua = PublicKey::from_sec1_bytes(ua_public).map_err(|_| CryptoError::BadKey)?;
    let sender_public = sender.public_key().to_encoded_point(false);
    let shared = (ua.to_projective() * *sender.to_nonzero_scalar()).to_affine();
    let shared = p256::elliptic_curve::point::AffineCoordinates::x(&shared);

    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(sender_public.as_bytes());
    let ikm = hkdf(auth, &shared, &key_info, 32);
    let cek = hkdf(&salt, &ikm, b"Content-Encoding: aes128gcm\0", 16);
    let nonce = hkdf(&salt, &ikm, b"Content-Encoding: nonce\0", 12);

    let mut record = plaintext.to_vec();
    record.push(2); // the last record's delimiter, no padding
    let key =
        LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).map_err(|_| CryptoError::Cipher)?);
    let nonce = Nonce::try_assume_unique_for_key(&nonce).map_err(|_| CryptoError::Cipher)?;
    key.seal_in_place_append_tag(nonce, Aad::empty(), &mut record)
        .map_err(|_| CryptoError::Cipher)?;

    let mut body = Vec::with_capacity(86 + record.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(u8::try_from(sender_public.len()).map_err(|_| CryptoError::Cipher)?);
    body.extend_from_slice(sender_public.as_bytes());
    body.extend_from_slice(&record);
    Ok(body)
}

/// The `Authorization` header value of RFC 8292: `vapid t=<ES256 JWT>, k=<public key>`.
/// `audience` is the push service's origin, `subject` a `mailto:` or `https:` URL, `exp` seconds
/// since the epoch.
///
/// # Errors
/// [`CryptoError::BadKey`] for a stored private key that is not a P-256 scalar.
pub fn vapid_authorization(
    key: &VapidKey,
    audience: &str,
    subject: &str,
    exp: i64,
) -> Result<String, CryptoError> {
    let secret = SecretKey::from_slice(&key.private_key).map_err(|_| CryptoError::BadKey)?;
    let signing = SigningKey::from(&secret);
    let header = B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = serde_json::json!({"aud": audience, "exp": exp, "sub": subject});
    let claims = B64.encode(claims.to_string());
    let signed = format!("{header}.{claims}");
    let signature: Signature = signing.sign(signed.as_bytes());
    Ok(format!(
        "vapid t={signed}.{}, k={}",
        B64.encode(signature.to_bytes()),
        B64.encode(&key.public_key)
    ))
}

// ----------------------------------------------------------------------------------- sending

/// What one send did, for the caller to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    /// The push service accepted the message (`201`).
    Delivered,
    /// The subscription is gone (`404`, `410`): delete it.
    Gone,
    /// The push service asks to slow down (`429`): run the job again after this long.
    Snooze(Duration),
    /// A network error, a timeout or a `5xx`: try again with backoff.
    Transient(String),
    /// The push service refused this subscription (another `4xx`, or a redirect): no retry.
    Rejected(u16),
    /// The destination is not allowed, or the subscription's key is unusable: no retry.
    Refused(&'static str),
}

fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Another component may have installed one already; either is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Sends encrypted messages to push services under a [`PushPolicy`].
#[derive(Clone)]
pub struct PushSender {
    policy: PushPolicy,
    resolver: Arc<dyn Resolver>,
}

impl std::fmt::Debug for PushSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushSender")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl PushSender {
    /// A sender resolving names through the system resolver.
    #[must_use]
    pub fn new(policy: PushPolicy) -> Self {
        Self::with_resolver(policy, Arc::new(SystemResolver))
    }

    /// A sender resolving names through `resolver`.
    #[must_use]
    pub fn with_resolver(policy: PushPolicy, resolver: Arc<dyn Resolver>) -> Self {
        install_crypto_provider();
        Self { policy, resolver }
    }

    /// The policy this sender applies.
    #[must_use]
    pub fn policy(&self) -> &PushPolicy {
        &self.policy
    }

    /// Encrypts `payload` for `sub` and posts it to its endpoint. `subject` is the VAPID contact
    /// URL, `now` the current time in seconds since the epoch.
    pub async fn send(
        &self,
        key: &VapidKey,
        sub: &Subscription,
        payload: &[u8],
        subject: &str,
        now: i64,
    ) -> SendOutcome {
        let Ok(url) = validate_endpoint(&sub.endpoint, &self.policy) else {
            return SendOutcome::Refused("endpoint");
        };
        let Ok(body) = encrypt(payload, &sub.p256dh, &sub.auth) else {
            return SendOutcome::Refused("subscription_key");
        };
        let audience = url.origin().ascii_serialization();
        let Ok(authorization) = vapid_authorization(key, &audience, subject, now + VAPID_VALIDITY)
        else {
            return SendOutcome::Refused("vapid_key");
        };
        let addr = match self.checked_address(&url).await {
            Ok(addr) => addr,
            Err(outcome) => return outcome,
        };
        let mut target = url.clone();
        if self.policy.allow_loopback && target.set_scheme("http").is_err() {
            return SendOutcome::Refused("endpoint");
        }
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .timeout(self.policy.timeout);
        if let Some(Host::Domain(name)) = url.host() {
            builder = builder.resolve(name, addr);
        }
        let Ok(client) = builder.build() else {
            return SendOutcome::Transient("client".to_owned());
        };
        let response = client
            .post(target)
            .header("authorization", authorization)
            .header("content-encoding", "aes128gcm")
            .header("content-type", "application/octet-stream")
            .header("ttl", TTL_SECONDS.to_string())
            .header("urgency", "normal")
            .body(body)
            .send()
            .await;
        match response {
            Ok(response) => classify(&response),
            Err(error) if error.is_timeout() => SendOutcome::Transient("timeout".to_owned()),
            Err(_) => SendOutcome::Transient("network".to_owned()),
        }
    }

    /// The address a send connects to: every address of the host must be allowed, the first is
    /// used (and pinned in the client).
    async fn checked_address(&self, url: &Url) -> Result<SocketAddr, SendOutcome> {
        let port = url.port_or_known_default().unwrap_or(443);
        let ips = match url.host() {
            Some(Host::Ipv4(ip)) => vec![IpAddr::V4(ip)],
            Some(Host::Ipv6(ip)) => vec![IpAddr::V6(ip)],
            Some(Host::Domain(name)) => self
                .resolver
                .resolve(name, port)
                .await
                .map_err(|_| SendOutcome::Transient("dns".to_owned()))?,
            None => return Err(SendOutcome::Refused("endpoint")),
        };
        if ips.is_empty() {
            return Err(SendOutcome::Transient("dns".to_owned()));
        }
        if !ips.iter().all(|ip| address_allowed(*ip, &self.policy)) {
            return Err(SendOutcome::Refused("address"));
        }
        Ok(SocketAddr::new(ips[0], port))
    }
}

fn classify(response: &reqwest::Response) -> SendOutcome {
    let status = response.status();
    match status.as_u16() {
        200..=299 => SendOutcome::Delivered,
        404 | 410 => SendOutcome::Gone,
        429 => SendOutcome::Snooze(retry_after(response)),
        500..=599 => SendOutcome::Transient(format!("status {}", status.as_u16())),
        other => SendOutcome::Rejected(other),
    }
}

fn retry_after(response: &reqwest::Response) -> Duration {
    response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(DEFAULT_SNOOZE, Duration::from_secs)
        .clamp(Duration::from_secs(1), MAX_SNOOZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(s: &str) -> Vec<u8> {
        B64.decode(s).unwrap()
    }

    /// RFC 8291, appendix A.
    #[test]
    fn the_rfc_8291_test_vector() {
        let sender =
            SecretKey::from_slice(&b64("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let salt: [u8; 16] = b64("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = encrypt_with(
            b"When I grow up, I want to be a watermelon",
            &b64("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4"),
            &b64("BTBZMqHH6r4Tts7J_aSIgg"),
            &sender,
            salt,
        )
        .unwrap();
        assert_eq!(
            B64.encode(body),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }

    #[test]
    fn a_payload_over_one_record_is_refused() {
        let ua = SecretKey::random(&mut OsRng).public_key().to_sec1_bytes();
        assert_eq!(
            encrypt(&vec![0; MAX_PLAINTEXT + 1], &ua, &[0; 16]),
            Err(CryptoError::TooLong)
        );
        assert!(encrypt(&vec![0; MAX_PLAINTEXT], &ua, &[0; 16]).is_ok());
        // RFC 8291 section 4: a portable sender keeps the body within 4096 bytes in all, so the
        // plaintext is at most 3993 bytes.
        assert_eq!(MAX_PLAINTEXT, 3993);
        assert!(encrypt(&vec![0; 3993], &ua, &[0; 16]).is_ok());
        assert_eq!(
            encrypt(&vec![0; 3994], &ua, &[0; 16]),
            Err(CryptoError::TooLong)
        );
        let body = encrypt(&vec![0; 3993], &ua, &[0; 16]).unwrap();
        assert!(body.len() <= 4096, "{}", body.len());
        assert_eq!(encrypt(b"x", &[1; 65], &[0; 16]), Err(CryptoError::BadKey));
    }

    #[test]
    fn endpoints_are_checked_without_the_network() {
        let strict = PushPolicy::strict();
        for ok in [
            "https://push.example/send/abc",
            "https://updates.push.example/wpush/v2/x?y=1",
        ] {
            assert!(validate_endpoint(ok, &strict).is_ok(), "{ok}");
        }
        for (bad, why) in [
            ("http://push.example/x", "scheme"),
            ("https://user:pw@push.example/x", "userinfo"),
            ("https://127.0.0.1/x", "ipv4 literal"),
            ("https://[::1]/x", "ipv6 literal"),
            ("https://169.254.169.254/latest", "metadata literal"),
            ("https://push.example:8443/x", "port"),
            ("ftp://push.example/x", "scheme"),
            ("push.example/x", "relative"),
            ("", "empty"),
        ] {
            assert!(validate_endpoint(bad, &strict).is_err(), "{why}: {bad}");
        }
        let long = format!("https://push.example/{}", "a".repeat(MAX_ENDPOINT));
        assert!(validate_endpoint(&long, &strict).is_err());
        assert!(
            validate_endpoint("https://127.0.0.1:8080/x", &PushPolicy::testing_loopback()).is_ok()
        );
    }

    #[test]
    fn only_public_unicast_addresses_pass() {
        let strict = PushPolicy::strict();
        for ok in [
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "2a00:1450:4001::1",
            "2001:3::1",     // AMT, global exception
            "2001:4:112::1", // AS112-v6, global exception
            "2001:20::1",    // ORCHIDv2, global exception
        ] {
            assert!(address_allowed(ok.parse().unwrap(), &strict), "{ok}");
        }
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "fd00:ec2::254",
            "2001:2::1",   // benchmarking
            "5f00::1",     // SRv6 SIDs
            "2001:db8::1", // documentation
            "3fff::1",     // documentation
            "2001::1",     // Teredo
            "4000::1",     // outside 2000::/3
        ] {
            assert!(!address_allowed(bad.parse().unwrap(), &strict), "{bad}");
        }
        let open = PushPolicy::testing_loopback();
        assert!(address_allowed("127.0.0.1".parse().unwrap(), &open));
        assert!(!address_allowed("10.0.0.1".parse().unwrap(), &open));
    }
}
