//! Plain data of the identity module: users, grants and the closed sets they use.

use std::fmt;
use std::str::FromStr;

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, Role};
use wrapt_core::time::Timestamp;

use crate::IdentityError;

/// A user's status (ADR-0009).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserStatus {
    /// May sign in.
    Active,
    /// Temporarily blocked; sessions and tokens are revoked.
    Suspended,
    /// Gone from the Workspace; sessions and tokens are revoked.
    Deactivated,
}

impl UserStatus {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::Deactivated => "deactivated",
        }
    }
}

impl fmt::Display for UserStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UserStatus {
    type Err = IdentityError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "active" => Ok(Self::Active),
            "suspended" => Ok(Self::Suspended),
            "deactivated" => Ok(Self::Deactivated),
            _ => Err(IdentityError::Internal(
                "unknown user status in the database",
            )),
        }
    }
}

/// How a session was created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignInMethod {
    /// Google OIDC.
    Google,
    /// The removed development sign-in. Deprecated: nothing issues it any more; it stays so
    /// sessions and audit rows of an older database still parse.
    Dev,
    /// Email and password (OS6a).
    Password,
    /// A generic OpenID Connect provider of the registry (OS6b); the provider is in
    /// `session.provider_id`. Google sessions stay [`Google`](Self::Google).
    Oidc,
    /// A passkey (WebAuthn, OS6h): a sign-in method of its own and a strong step-up proof.
    Passkey,
    /// An emailed one-time link (OS6i).
    MagicLink,
    /// This computer, proven by the request (OV1b D6): the local owner's session. Created only for
    /// a proven-local request.
    Local,
}

impl SignInMethod {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Dev => "dev",
            Self::Password => "password",
            Self::Oidc => "oidc",
            Self::Passkey => "passkey",
            Self::MagicLink => "magic_link",
            Self::Local => "local",
        }
    }

    /// The method a stored name stands for.
    pub(crate) fn from_stored(name: &str) -> Option<Self> {
        match name {
            "google" => Some(Self::Google),
            "dev" => Some(Self::Dev),
            "password" => Some(Self::Password),
            "oidc" => Some(Self::Oidc),
            "passkey" => Some(Self::Passkey),
            "magic_link" => Some(Self::MagicLink),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}

impl serde::Serialize for SignInMethod {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl fmt::Display for SignInMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a data-class grant names a user or a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrantKind {
    /// A user.
    User,
    /// A group.
    Group,
}

impl GrantKind {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Group => "group",
        }
    }
}

impl FromStr for GrantKind {
    type Err = IdentityError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "user" => Ok(Self::User),
            "group" => Ok(Self::Group),
            _ => Err(IdentityError::Internal(
                "unknown grant kind in the database",
            )),
        }
    }
}

/// The grantee of a data class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrantTarget {
    /// One user.
    User(UserId),
    /// A group.
    Group(Uuid),
}

impl GrantTarget {
    pub(crate) fn kind(self) -> GrantKind {
        match self {
            Self::User(_) => GrantKind::User,
            Self::Group(_) => GrantKind::Group,
        }
    }

    pub(crate) fn id(self) -> Uuid {
        match self {
            Self::User(id) => id.as_uuid(),
            Self::Group(id) => id,
        }
    }
}

/// A user row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    /// The id.
    pub id: UserId,
    /// The lowercase email address.
    pub email: String,
    /// The Google subject, once linked.
    pub google_sub: Option<String>,
    /// The handle, such as `@maya`.
    pub handle: String,
    /// The display name.
    pub display_name: String,
    /// The avatar URL.
    pub avatar_url: Option<String>,
    /// The IANA time zone.
    pub timezone: String,
    /// The role.
    pub role: Role,
    /// The status.
    pub status: UserStatus,
    /// Whether this is the platform's own user.
    pub is_system: bool,
    /// When the row was created.
    pub created_at: Timestamp,
    /// When the user last signed in.
    pub last_login_at: Option<Timestamp>,
}

/// A data-class grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The id.
    pub id: Uuid,
    /// Whether the grantee is a user or a group.
    pub principal_kind: GrantKind,
    /// The grantee.
    pub principal_id: Uuid,
    /// The class.
    pub data_class: DataClass,
    /// Why it was granted.
    pub reason: String,
    /// The admin who granted it.
    pub granted_by: UserId,
    /// When.
    pub granted_at: Timestamp,
    /// When it lapses.
    pub expires_at: Option<Timestamp>,
    /// When it was revoked.
    pub revoked_at: Option<Timestamp>,
}

/// A user to create or update with an explicit id (the development seeds and tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeedUser<'a> {
    /// The id.
    pub id: UserId,
    /// The email (lowercase).
    pub email: &'a str,
    /// The handle, such as `@maya`.
    pub handle: &'a str,
    /// The display name.
    pub display_name: &'a str,
    /// The role.
    pub role: Role,
}

/// Where a verified identity comes from (OS6b): Google, whose subject lives in
/// `identity.user.google_sub` and whose `hd` claim the workspace domains check, or a generic OIDC
/// provider of the registry, whose subject is linked in `identity.user_identity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityOrigin {
    /// Google (the Google preset of the registry).
    Google {
        /// Whether the Google provider row is trusted to vouch for an email address (the row's
        /// `trusted_for_email`, true by default).
        trusted: bool,
    },
    /// A generic OIDC provider of the registry.
    Oidc {
        /// The provider row.
        provider_id: uuid::Uuid,
        /// Whether the provider is trusted to vouch for an email address (account matching by email
        /// and bootstrap admins need it).
        trusted: bool,
    },
}

/// What an OIDC provider's ID token says about the person signing in, after the token was
/// verified. `hd` is Google's hosted-domain claim and is only read for [`IdentityOrigin::Google`].
pub type VerifiedGoogleIdentity = VerifiedIdentity;

/// What an ID token says about the person signing in, after the token was verified.
#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedIdentity {
    /// The stable subject at the provider.
    pub sub: String,
    /// The email address.
    pub email: String,
    /// Whether Google verified the address.
    pub email_verified: bool,
    /// The hosted Workspace domain.
    pub hd: Option<String>,
    /// The display name.
    pub name: Option<String>,
    /// The picture URL.
    pub picture: Option<String>,
}

impl fmt::Debug for VerifiedIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Personal data stays out of logs.
        f.debug_struct("VerifiedIdentity")
            .field("email_verified", &self.email_verified)
            .finish_non_exhaustive()
    }
}
