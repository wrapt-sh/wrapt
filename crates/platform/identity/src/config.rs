//! [`IdentityConfig`]: the `[identity]` section of the configuration (plan D6).

use garde::Validate;
use serde::{Deserialize, Serialize};
use url::Url;
use wrapt_config::Secret;
use wrapt_core::principal::Role;

/// The `[identity]` section. Nest it in a root config struct with `#[garde(dive)]` and load it
/// with `wrapt_config::Loader`.
///
/// ```toml
/// [identity]
/// public_origin = "http://localhost:5173"     # the origin the browser uses for the SPA, /api and /auth
/// workspace_domains = ["wrapt.example"]       # accepted `hd` values
/// default_role = "member"                       # the role of a JIT user
/// bootstrap_admins = ["maya@wrapt.example"]   # emails that become admin at sign-in
/// provider_secret_key = ""                      # WRAPT__IDENTITY__PROVIDER_SECRET_KEY: 32 random bytes,
///                                               # base64 (openssl rand -base64 32); seals the client secrets
///                                               # of database-sourced sign-in providers (OS6b); absent:
///                                               # saving one answers 503 secret_store_unconfigured
/// setup_token_ttl_hours = 24                    # how long the first-admin setup link works (OS6c)
/// [identity.google]                             # disabled unless both are set
/// client_id = ""                                # WRAPT__IDENTITY__GOOGLE__CLIENT_ID
/// client_secret = ""                            # WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET
/// issuer_url = "https://accounts.google.com"
/// [identity.invites]
/// ttl_hours = 24                                # how long an invite link works
/// [identity.password]                           # password sign-in (OS6a); off by default
/// enabled = false
/// min_length = 12                               # the policy minimum; 12 is the floor
/// memory_kib = 19456                            # argon2id: at least the OWASP baseline
/// iterations = 2
/// parallelism = 1
/// max_concurrent_hashes = 4                     # hashes running at once
/// [identity.passkey]                            # passkeys (OS6h); the release flag, off by default
/// enabled = false                               # set only when no older release can read the database;
///                                               # an admin then enables the method in Admin
/// [identity.local_access]                       # setup and sign-in on this computer (OV1b)
/// enabled = true
/// # published_bind = "127.0.0.1"               # Compose: the address the ports are published on
/// [identity.tickets]
/// # signing_key comes from WRAPT__IDENTITY__TICKETS__SIGNING_KEY (PKCS#8 PEM Ed25519)
/// previous_keys = []                            # PEM public keys retained during rotation
/// ```
///
/// `Debug` and serialization never show the client secret (it is a [`Secret`]).
#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct IdentityConfig {
    /// The origin the browser uses (ADR-0009 OQ2): scheme, host and optional port, nothing else.
    #[garde(custom(check_origin))]
    pub public_origin: Url,
    /// The accepted Workspace domains (`hd`), lowercase.
    #[serde(default)]
    #[garde(inner(custom(check_domain)))]
    pub workspace_domains: Vec<String>,
    /// The role of a user created at first sign-in: `member` or `guest`.
    #[serde(default = "default_role")]
    #[garde(custom(check_default_role))]
    pub default_role: Role,
    /// Emails that are created as admin, or promoted to admin at sign-in.
    #[serde(default)]
    #[garde(inner(custom(check_email)))]
    pub bootstrap_admins: Vec<String>,
    /// Google sign-in.
    #[serde(default)]
    #[garde(dive)]
    pub google: GoogleConfig,
    /// The removed `[identity.dev_sign_in]` section (2026-12-01): still accepted so an old file
    /// loads, and ignored. [`Identity::new`](crate::Identity::new) logs one deprecation warning
    /// when it is present.
    #[serde(default, rename = "dev_sign_in", skip_serializing)]
    #[garde(skip)]
    pub deprecated_dev_sign_in: Option<serde_json::Value>,
    /// Short-lived, single-use gateway tickets (ADR-0009).
    #[serde(default)]
    #[garde(dive)]
    pub tickets: TicketsConfig,
    /// Admin invites (ADR-0109).
    #[serde(default)]
    #[garde(dive)]
    pub invites: InvitesConfig,
    /// Password sign-in (ADR-0120 section 3). Off unless `enabled`.
    #[serde(default)]
    #[garde(dive)]
    pub password: PasswordConfig,
    /// Passkeys (ADR-0120 section 3, OS6h). Off unless `enabled`.
    #[serde(default)]
    #[garde(dive)]
    pub passkey: PasskeyConfig,
    /// The proven-local rule (OV1b): setup and sign-in without a link or password on this computer.
    #[serde(default)]
    #[garde(dive)]
    pub local_access: LocalAccessConfig,
    /// The key that seals the client secrets of database-sourced sign-in providers (OS6b): 32
    /// random bytes as base64 (standard or URL-safe alphabet, padding optional). Absent: saving a
    /// provider secret is refused (`secret_store_unconfigured`); a configuration-sourced provider
    /// (Google from `[identity.google]`) needs no key.
    #[serde(default)]
    #[garde(custom(check_provider_secret_key))]
    pub provider_secret_key: Option<Secret>,
    /// Hours a setup link (the first-admin token, OS6c) works (1 to 720; default 24).
    #[serde(default = "default_setup_token_ttl_hours")]
    #[garde(range(min = 1, max = 720))]
    pub setup_token_ttl_hours: u32,
    /// The hash of the setup code that a move's source made (OV4g): 64 lowercase hex digits.
    /// Set by `wrapt server up` on a server a move creates (`WRAPT__IDENTITY__SETUP_TOKEN_SHA256`);
    /// at start, while setup is pending, one live setup token with this hash is inserted, once
    /// ever. A malformed value refuses the configuration. Unset by default.
    ///
    /// The value is published (stack parameters, user data, the install command, Helm values) and
    /// proves nothing by itself. A current source arms a server with the hash of a move key's
    /// public key, which no text hashes to, so it never opens the setup page here; the move
    /// proves the key by a signature (relocation, plan `2026-12-14-move-key-verifier`). An earlier
    /// source armed servers with the SHA-256 of a `wsetup_` code, which still works both ways.
    #[serde(default)]
    #[garde(inner(custom(check_sha256_hex)))]
    pub setup_token_sha256: Option<String>,
}

impl IdentityConfig {
    /// A configuration for `public_origin` with every other setting at its default (Google
    /// disabled, no workspace domains, no bootstrap admins).
    #[must_use]
    pub fn new(public_origin: Url) -> Self {
        Self {
            public_origin,
            workspace_domains: Vec::new(),
            default_role: default_role(),
            bootstrap_admins: Vec::new(),
            google: GoogleConfig::default(),
            deprecated_dev_sign_in: None,
            tickets: TicketsConfig::default(),
            invites: InvitesConfig::default(),
            password: PasswordConfig::default(),
            passkey: PasskeyConfig::default(),
            local_access: LocalAccessConfig::default(),
            provider_secret_key: None,
            setup_token_ttl_hours: default_setup_token_ttl_hours(),
            setup_token_sha256: None,
        }
    }
}

/// The `[identity.passkey]` section (OS6h, ADR-0120 section 3): the release flag of passkeys.
///
/// While it is false nothing writes a passkey, a `passkey` provider row or a `passkey` session, so a
/// rollback to the previous release is safe. Set it only when no older release can read the
/// database (ADR-0003); an admin then enables the method in Admin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PasskeyConfig {
    /// Whether the passkey method is released. Default off.
    #[serde(default)]
    #[garde(skip)]
    pub enabled: bool,
}

/// The `[identity.password]` section (OS6a, ADR-0120 section 3). The hashing parameters can only
/// be raised above the OWASP baseline (19 MiB, 2 iterations, 1 lane); a hash made with weaker ones is
/// upgraded at the next sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PasswordConfig {
    /// Whether password sign-in is on. Default off; the company instance keeps it off.
    #[serde(default)]
    #[garde(skip)]
    pub enabled: bool,
    /// The shortest accepted password, in characters (12 to 256; 12 is the floor of ADR-0120 D5).
    #[serde(default = "default_min_length")]
    #[garde(range(min = 12, max = 256))]
    pub min_length: u32,
    /// argon2id memory in KiB (at least 19456, at most 1 GiB).
    #[serde(default = "default_memory_kib")]
    #[garde(range(min = 19_456, max = 1_048_576))]
    pub memory_kib: u32,
    /// argon2id iterations (2 to 20).
    #[serde(default = "default_iterations")]
    #[garde(range(min = 2, max = 20))]
    pub iterations: u32,
    /// argon2id lanes (1 to 16).
    #[serde(default = "default_parallelism")]
    #[garde(range(min = 1, max = 16))]
    pub parallelism: u32,
    /// How many hashes may run at once (1 to 64); the others wait.
    #[serde(default = "default_max_concurrent_hashes")]
    #[garde(range(min = 1, max = 64))]
    pub max_concurrent_hashes: u32,
}

impl Default for PasswordConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            min_length: default_min_length(),
            memory_kib: default_memory_kib(),
            iterations: default_iterations(),
            parallelism: default_parallelism(),
            max_concurrent_hashes: default_max_concurrent_hashes(),
        }
    }
}

const fn default_min_length() -> u32 {
    12
}

const fn default_memory_kib() -> u32 {
    19_456
}

const fn default_iterations() -> u32 {
    2
}

const fn default_parallelism() -> u32 {
    1
}

const fn default_max_concurrent_hashes() -> u32 {
    4
}

/// The `[identity.invites]` section (ADR-0109): how long an invite link works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct InvitesConfig {
    /// Hours from creation until an invite expires (1 to 720; default 24).
    #[serde(default = "default_invite_ttl_hours")]
    #[garde(range(min = 1, max = 720))]
    pub ttl_hours: u32,
}

impl Default for InvitesConfig {
    fn default() -> Self {
        Self {
            ttl_hours: default_invite_ttl_hours(),
        }
    }
}

const fn default_invite_ttl_hours() -> u32 {
    24
}

const fn default_setup_token_ttl_hours() -> u32 {
    24
}

/// The `[identity.tickets]` section (ADR-0009 "Tickets for gateways").
#[derive(Default, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct TicketsConfig {
    /// Ed25519 private key in PKCS#8 PEM. Set `WRAPT__IDENTITY__TICKETS__SIGNING_KEY`;
    /// absent means an ephemeral key in development, or disabled issuance elsewhere.
    #[serde(default, deserialize_with = "wrapt_config::empty_is_unset")]
    #[garde(skip)]
    pub signing_key: Option<Secret>,
    /// Ed25519 public keys in PEM, published after the current key during rotation.
    #[serde(default)]
    #[garde(skip)]
    pub previous_keys: Vec<String>,
}

impl std::fmt::Debug for TicketsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TicketsConfig")
            .field("signing_key", &self.signing_key)
            .field("previous_keys", &self.previous_keys.len())
            .finish()
    }
}

const fn default_role() -> Role {
    Role::Member
}

fn default_issuer() -> Url {
    Url::parse("https://accounts.google.com")
        .unwrap_or_else(|_| unreachable!("a valid literal URL"))
}

fn empty_secret() -> Secret {
    Secret::new("")
}

/// The `[identity.google]` section.
#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct GoogleConfig {
    /// The OAuth client id; empty disables Google sign-in.
    #[serde(default)]
    #[garde(skip)]
    pub client_id: String,
    /// The OAuth client secret; empty disables Google sign-in.
    #[serde(default = "empty_secret")]
    #[garde(skip)]
    pub client_secret: Secret,
    /// The issuer whose discovery document names the endpoints.
    #[serde(default = "default_issuer")]
    #[garde(skip)]
    pub issuer_url: Url,
}

impl Default for GoogleConfig {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            client_secret: empty_secret(),
            issuer_url: default_issuer(),
        }
    }
}

impl GoogleConfig {
    /// Whether Google sign-in is configured: both the client id and the secret are non-empty.
    #[must_use]
    pub fn enabled(&self) -> bool {
        !self.client_id.trim().is_empty() && !self.client_secret.expose().trim().is_empty()
    }
}

#[allow(clippy::ptr_arg)] // garde passes `&String`
fn check_sha256_hex(hash: &String, _ctx: &()) -> garde::Result {
    let ok = hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be 64 lowercase hex digits (the hash of the setup code)",
        ))
    }
}

fn check_origin(origin: &Url, _ctx: &()) -> garde::Result {
    let plain = origin.has_host()
        && matches!(origin.scheme(), "http" | "https")
        && origin.username().is_empty()
        && origin.password().is_none()
        && origin.query().is_none()
        && origin.fragment().is_none()
        && origin.path() == "/";
    if plain {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be an http or https origin: scheme, host and optional port only",
        ))
    }
}

#[allow(clippy::ptr_arg)] // garde passes `&String`
fn check_domain(domain: &String, _ctx: &()) -> garde::Result {
    let ok = !domain.is_empty()
        && domain.len() <= 253
        && domain.contains('.')
        && domain
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
        && !domain.starts_with(['.', '-'])
        && !domain.ends_with(['.', '-']);
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "every workspace domain must be a lowercase domain name",
        ))
    }
}

#[allow(clippy::ptr_arg)] // garde passes `&String`
fn check_email(email: &String, _ctx: &()) -> garde::Result {
    let ok = email.len() <= 254
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && domain.contains('.') && !domain.contains('@')
        })
        && !email.chars().any(char::is_whitespace);
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "every bootstrap admin must be an email address",
        ))
    }
}

/// 32 bytes from standard or URL-safe base64, padded or not.
pub(crate) fn decode_provider_key(text: &str) -> Option<[u8; 32]> {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    let text = text.trim();
    let bytes = STANDARD
        .decode(text)
        .or_else(|_| STANDARD_NO_PAD.decode(text))
        .or_else(|_| URL_SAFE.decode(text))
        .or_else(|_| URL_SAFE_NO_PAD.decode(text))
        .ok()?;
    bytes.try_into().ok()
}

fn check_provider_secret_key(value: &Option<Secret>, _ctx: &()) -> garde::Result {
    match value {
        Some(key) if decode_provider_key(key.expose()).is_none() => Err(garde::Error::new(
            "must be 32 random bytes, base64-encoded (openssl rand -base64 32)",
        )),
        _ => Ok(()),
    }
}

fn check_default_role(role: &Role, _ctx: &()) -> garde::Result {
    if *role == Role::Admin {
        Err(garde::Error::new(
            "the default role must be member or guest",
        ))
    } else {
        Ok(())
    }
}

/// The `[identity.local_access]` section (OV1b, plan D1): the proven-local rule that lets a browser
/// on the computer Wrapt runs on set the instance up without a link and, later, sign in without a
/// password. See [`crate::local_access`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LocalAccessConfig {
    /// Whether the rule is on. Default on; it still needs a loopback public origin.
    #[serde(default = "default_true")]
    #[garde(skip)]
    pub enabled: bool,
    /// Inside a container: the host address the ports are published on
    /// (`WRAPT__IDENTITY__LOCAL_ACCESS__PUBLISHED_BIND`). A loopback address means only this
    /// computer reaches the server; the peer address is then not checked.
    #[serde(default, deserialize_with = "empty_string_is_none")]
    #[garde(skip)]
    pub published_bind: Option<String>,
}

impl Default for LocalAccessConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            published_bind: None,
        }
    }
}

const fn default_true() -> bool {
    true
}

/// An empty string (Compose passes `${KEY:-}` for a missing key) reads as unset.
fn empty_string_is_none<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.filter(|v| !v.trim().is_empty()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod empty_key_tests {
    use super::*;

    #[test]
    fn an_empty_signing_key_is_the_same_as_an_absent_one() {
        let cfg: TicketsConfig = serde_json::from_str(r#"{"signing_key":""}"#).unwrap();
        assert!(cfg.signing_key.is_none());
    }

    #[test]
    fn local_access_parses_and_defaults_to_on() {
        let cfg: IdentityConfig = toml::from_str(
            "public_origin = \"http://localhost:8080\"\n[local_access]\npublished_bind = \"127.0.0.1\"\n",
        )
        .unwrap();
        assert!(cfg.local_access.enabled);
        assert_eq!(
            cfg.local_access.published_bind.as_deref(),
            Some("127.0.0.1")
        );
        let cfg: IdentityConfig =
            toml::from_str("public_origin = \"http://localhost:8080\"\n").unwrap();
        assert_eq!(cfg.local_access, LocalAccessConfig::default());
        assert!(cfg.local_access.enabled && cfg.local_access.published_bind.is_none());
        let off: IdentityConfig = toml::from_str(
            "public_origin = \"http://localhost:8080\"\n[local_access]\nenabled = false\npublished_bind = \"\"\n",
        )
        .unwrap();
        assert!(!off.local_access.enabled && off.local_access.published_bind.is_none());
    }
}
