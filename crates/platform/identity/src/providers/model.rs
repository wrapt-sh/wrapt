//! Plain data of the provider registry, and the validation of what an admin submits.

use std::fmt;

use url::{Host, Url};
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::time::Timestamp;

use crate::IdentityError;

/// The most scopes a provider asks for.
const SCOPES_MAX: usize = 20;

/// What a provider is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    /// Email and password (OS6a).
    Password,
    /// An OpenID Connect issuer, Google included (preset `google`).
    Oidc,
    /// Passkeys (WebAuthn, OS6h): no issuer, client or secret; the row exists only while an admin
    /// has the method enabled.
    Passkey,
    /// The emailed sign-in link (OS6i): one managed row, slug `magic_link`, present only while an
    /// administrator has the method enabled.
    MagicLink,
}

impl ProviderKind {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Oidc => "oidc",
            Self::Passkey => "passkey",
            Self::MagicLink => "magic_link",
        }
    }

    pub(crate) fn from_stored(name: &str) -> Result<Self, IdentityError> {
        match name {
            "password" => Ok(Self::Password),
            "oidc" => Ok(Self::Oidc),
            "passkey" => Ok(Self::Passkey),
            "magic_link" => Ok(Self::MagicLink),
            _ => Err(IdentityError::Internal(
                "unknown provider kind in the database",
            )),
        }
    }
}

/// A built-in provider shape with its own defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Preset {
    /// Google: trusted for email by default, `hd` applies, slug `google`.
    Google,
}

impl Preset {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
        }
    }

    pub(crate) fn from_stored(name: &str) -> Result<Self, IdentityError> {
        match name {
            "google" => Ok(Self::Google),
            _ => Err(IdentityError::Internal(
                "unknown provider preset in the database",
            )),
        }
    }
}

/// Where a provider's issuer, client id and secret come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CredentialSource {
    /// The configuration (`[identity.google]`), on every request; never copied to the database.
    Config,
    /// The row and its sealed secret.
    Database,
}

impl CredentialSource {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Database => "database",
        }
    }

    pub(crate) fn from_stored(name: &str) -> Result<Self, IdentityError> {
        match name {
            "config" => Ok(Self::Config),
            "database" => Ok(Self::Database),
            _ => Err(IdentityError::Internal(
                "unknown credential source in the database",
            )),
        }
    }
}

/// A sign-in provider as the registry reports it. Holds no secret: [`has_secret`](Self::has_secret)
/// says whether one is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthProvider {
    /// The row's id; `None` for a provider known only from the configuration, which has no row until
    /// an admin first lists or reads the registry.
    pub id: Option<Uuid>,
    /// The URL-safe name (`google`, `password`, or an admin's choice).
    pub slug: String,
    /// What it is.
    pub kind: ProviderKind,
    /// The built-in shape, if any.
    pub preset: Option<Preset>,
    /// The name on the sign-in page.
    pub display_name: String,
    /// The OIDC issuer URL (for a configuration-sourced row, the configured one).
    pub issuer_url: Option<String>,
    /// The OAuth client id (for a configuration-sourced row, the configured one).
    pub client_id: Option<String>,
    /// The scopes requested.
    pub scopes: Vec<String>,
    /// Whether people can sign in with it now: the stored choice, else the configuration, and only
    /// when it can work (a configuration-sourced row needs its configuration).
    pub enabled: bool,
    /// The stored choice: `None` follows the configuration.
    pub enabled_explicit: Option<bool>,
    /// Whether a person may be matched to an existing account by email through this provider.
    pub trusted_for_email: bool,
    /// Where it sorts on the sign-in page (ascending).
    pub display_order: i64,
    /// Where its credentials come from.
    pub credential_source: CredentialSource,
    /// Whether a client secret is set (never the secret).
    pub has_secret: bool,
    /// Bumped by every change; the `If-Match` value. 0 for a provider with no row yet.
    pub revision: i64,
    /// When the row was created.
    pub created_at: Option<Timestamp>,
    /// When the row last changed.
    pub updated_at: Option<Timestamp>,
}

/// A provider to create. A new provider is off until an admin enables it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAuthProvider {
    /// The slug: 1 to 40 of `a-z0-9-`, not starting or ending with `-`. `google` and `password`
    /// are reserved for their presets.
    pub slug: String,
    /// What it is.
    pub kind: ProviderKind,
    /// The built-in shape, if any.
    pub preset: Option<Preset>,
    /// The name on the sign-in page.
    pub display_name: String,
    /// The issuer URL: `https`, or `http` for a loopback host; no credentials, query or fragment.
    pub issuer_url: Option<String>,
    /// The OAuth client id.
    pub client_id: Option<String>,
    /// The scopes; default `openid email profile`. Must include `openid`.
    pub scopes: Option<Vec<String>>,
    /// Defaults on for the Google preset and off otherwise.
    pub trusted_for_email: Option<bool>,
    /// Defaults to 100.
    pub display_order: Option<i64>,
}

impl NewAuthProvider {
    /// A generic OIDC provider with every optional field at its default.
    #[must_use]
    pub fn oidc(slug: &str, display_name: &str, issuer_url: &str, client_id: &str) -> Self {
        Self {
            slug: slug.to_owned(),
            kind: ProviderKind::Oidc,
            preset: None,
            display_name: display_name.to_owned(),
            issuer_url: Some(issuer_url.to_owned()),
            client_id: Some(client_id.to_owned()),
            scopes: None,
            trusted_for_email: None,
            display_order: None,
        }
    }

    /// Enables the passkey method (OS6h): slug `passkey`, no issuer, client, scopes or preset.
    #[must_use]
    pub fn passkey() -> Self {
        Self {
            slug: "passkey".to_owned(),
            kind: ProviderKind::Passkey,
            preset: None,
            display_name: "Passkeys".to_owned(),
            issuer_url: None,
            client_id: None,
            scopes: None,
            trusted_for_email: None,
            display_order: None,
        }
    }
}

/// The fields of a provider that may change; `None` leaves a field alone. The issuer cannot change
/// (naming the current one is allowed); a configuration-sourced row accepts only `display_name`,
/// `trusted_for_email` and `display_order`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateAuthProvider {
    /// The name on the sign-in page.
    pub display_name: Option<String>,
    /// Only the current issuer is accepted (`issuer_immutable` otherwise).
    pub issuer_url: Option<String>,
    /// The OAuth client id.
    pub client_id: Option<String>,
    /// The scopes (must include `openid`).
    pub scopes: Option<Vec<String>>,
    /// Whether email may match an existing account.
    pub trusted_for_email: Option<bool>,
    /// Where it sorts on the sign-in page.
    pub display_order: Option<i64>,
}

/// What the web layer needs to talk to a provider. The secret is only here, never in
/// [`AuthProvider`]; `Debug` redacts it.
#[derive(Debug)]
pub struct ProviderCredentials {
    /// The issuer URL.
    pub issuer_url: String,
    /// The OAuth client id.
    pub client_id: String,
    /// The client secret; `None` for a public client with none set.
    pub client_secret: Option<Secret>,
    /// The scopes to request.
    pub scopes: Vec<String>,
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The slug of the managed magic-link row. The underscore keeps it outside the slug namespace of
/// admin-created providers ([`valid_slug`] rejects it).
pub(crate) const MAGIC_LINK_SLUG: &str = "magic_link";
/// The transaction-level advisory lock key that serializes turning the email link on or off
/// (exclusive) with a request or a confirmation (shared). Taken first in each transaction.
pub(crate) const MAGIC_LINK_LOCK: i64 = 0x6d61_6769_636c_6b01;

/// The fixed id of the magic-link entry, virtual or stored, so `:enable` and `:disable` take the same
/// id before and after the row exists.
pub(crate) const MAGIC_LINK_ID: Uuid = Uuid::from_u128(0x0192_6d61_6769_7000_8000_6d61_6769_636c);

pub(crate) fn default_scopes() -> Vec<String> {
    ["openid", "email", "profile"].map(str::to_owned).to_vec()
}

pub(crate) fn valid_slug(slug: &str) -> Result<(), IdentityError> {
    let ok = (1..=40).contains(&slug.len())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
        && !slug.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(IdentityError::Invalid(
            "the slug must be 1 to 40 characters of a-z, 0-9 and -, not starting or ending with -",
        ))
    }
}

/// The issuer as stored: trimmed, `https` (or `http` on a loopback host), no credentials, query or
/// fragment. The text is kept as the admin typed it because an issuer is compared as a string.
pub(crate) fn valid_issuer(raw: &str) -> Result<String, IdentityError> {
    const BAD: IdentityError = IdentityError::Invalid(
        "the issuer must be an https URL (http only for a loopback host) without credentials, query or fragment",
    );
    let text = raw.trim();
    if text.is_empty() || text.len() > 2048 {
        return Err(BAD);
    }
    let url = Url::parse(text).map_err(|_| BAD)?;
    let loopback = match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err(BAD),
    };
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    let plain = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if scheme_ok && plain {
        Ok(text.to_owned())
    } else {
        Err(BAD)
    }
}

pub(crate) fn valid_client_id(raw: &str) -> Result<String, IdentityError> {
    let text = raw.trim();
    if (1..=512).contains(&text.len()) && !text.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        Ok(text.to_owned())
    } else {
        Err(IdentityError::Invalid(
            "the client id must be 1 to 512 characters without whitespace",
        ))
    }
}

pub(crate) fn valid_display_name(raw: &str) -> Result<String, IdentityError> {
    let text = raw.trim();
    if (1..=100).contains(&text.chars().count()) && !text.chars().any(char::is_control) {
        Ok(text.to_owned())
    } else {
        Err(IdentityError::Invalid(
            "the display name must be 1 to 100 characters",
        ))
    }
}

pub(crate) fn valid_scopes(scopes: &[String]) -> Result<Vec<String>, IdentityError> {
    let ok = !scopes.is_empty()
        && scopes.len() <= SCOPES_MAX
        && scopes.iter().all(|s| {
            (1..=100).contains(&s.len())
                && s.bytes()
                    .all(|b| (0x21..=0x7e).contains(&b) && b != b'"' && b != b'\\')
        })
        && scopes.iter().any(|s| s == "openid");
    if ok {
        Ok(scopes.to_vec())
    } else {
        Err(IdentityError::Invalid(
            "the scopes must include openid; each is up to 100 printable characters, at most 20",
        ))
    }
}

pub(crate) fn valid_display_order(order: i64) -> Result<i64, IdentityError> {
    if (-10_000..=10_000).contains(&order) {
        Ok(order)
    } else {
        Err(IdentityError::Invalid(
            "the display order must be between -10000 and 10000",
        ))
    }
}
