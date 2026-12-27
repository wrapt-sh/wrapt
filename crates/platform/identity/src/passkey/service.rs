//! The passkey service (OS6h, ADR-0120 section 3). Registration lives here: a browser session that
//! signed in within 15 minutes asks for creation options, the browser makes the credential, and the
//! person's passkey is stored with its audit event in one transaction.
//!
//! The ceremony state is stored server side and consumed first (see [`super::challenge`]). Nothing
//! here logs or records a challenge, a response, a public key or a credential id.

use std::fmt;
use std::net::IpAddr;

use sqlx::{query, query_scalar};
use uuid::Uuid;
use webauthn_rs::prelude::{
    CreationChallengeResponse, PasskeyRegistration, RegisterPublicKeyCredential, WebauthnError,
};
use wrapt_authz::require_step_up;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::PasskeyError;
use super::challenge::Purpose;
use super::rp::{DEFAULT_RP_NAME, RelyingParty};
use crate::events::IdentityEvent;
use crate::password::lock_user;
use crate::providers::{AuthProvider, ProviderKind};
use crate::{Identity, IdentityError, SCHEMA};

/// The most passkeys one person may register.
pub const MAX_PASSKEYS: i64 = 10;
/// The longest passkey name, in characters.
pub const NAME_MAX: usize = 60;

/// A passkey as the person sees it: a name and two dates, never an id or a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyView {
    /// The passkey's id (its address in rename and remove; never the credential id).
    pub id: Uuid,
    /// The name the person gave it.
    pub name: String,
    /// When it was registered.
    pub created_at: Timestamp,
    /// When it last signed the person in or confirmed them.
    pub last_used_at: Option<Timestamp>,
}

/// What [`Passkeys::start_registration`] returns: the options for the browser and the id of the
/// stored challenge the browser sends back with its response.
pub struct RegistrationStart {
    /// The stored challenge (send it back to [`Passkeys::finish_registration`]).
    pub challenge_id: Uuid,
    /// The creation options, for `navigator.credentials.create` (the SPA decodes the base64url
    /// fields).
    pub options: CreationChallengeResponse,
}

impl fmt::Debug for RegistrationStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The options hold a challenge: never formatted.
        f.debug_struct("RegistrationStart")
            .field("challenge_id", &self.challenge_id)
            .finish_non_exhaustive()
    }
}

/// The passkey service functions.
#[derive(Debug, Clone, Copy)]
pub struct Passkeys<'a> {
    pub(super) identity: &'a Identity,
}

impl Identity {
    /// The passkey service.
    #[must_use]
    pub fn passkeys(&self) -> Passkeys<'_> {
        Passkeys { identity: self }
    }

    /// Whether the passkey method is on: the operator's release flag `[identity.passkey] enabled`
    /// and an admin's registry row with `enabled = true`. No row, or a row without an explicit
    /// choice, is off (plan P8).
    ///
    /// # Errors
    /// A database failure.
    pub async fn passkey_enabled(&self) -> Result<bool, IdentityError> {
        if !self.config().passkey.enabled {
            return Ok(false);
        }
        Ok(self
            .effective_providers()
            .await?
            .iter()
            .any(|p| p.kind == ProviderKind::Passkey && p.enabled))
    }

    /// Whether `provider` is a way in right now. Every provider is one while it is enabled; the
    /// passkey method also needs the operator flag and a usable relying party, like
    /// [`Self::passkey_enabled`] and `GET /auth/options` (OS6g-4): a stale enabled row is no way in.
    pub(crate) fn is_way_in(&self, provider: &AuthProvider) -> bool {
        provider.enabled
            && (provider.kind != ProviderKind::Passkey
                || (self.config().passkey.enabled && self.passkey_relying_party().is_some()))
    }

    /// The relying party of this instance, or `None` when `identity.public_origin` is an origin a
    /// browser cannot use for WebAuthn.
    #[must_use]
    pub fn passkey_relying_party(&self) -> Option<RelyingParty> {
        RelyingParty::from_origin(&self.config().public_origin)
    }
}

/// A name trimmed and checked: 1 to 60 characters, no control characters.
pub(super) fn valid_name(name: &str) -> Result<String, PasskeyError> {
    let name = name.trim();
    let len = name.chars().count();
    if len == 0 || len > NAME_MAX || name.chars().any(char::is_control) {
        return Err(PasskeyError::InvalidName);
    }
    Ok(name.to_owned())
}

/// Asks for a discoverable credential and user verification, by editing the options before they are
/// sent (the library's own registration start does not ask for a resident key, plan P3).
fn require_resident_key(
    options: &CreationChallengeResponse,
) -> Result<CreationChallengeResponse, PasskeyError> {
    let mut value = serde_json::to_value(options).map_err(|_| PasskeyError::Failed)?;
    let selection = &mut value["publicKey"]["authenticatorSelection"];
    selection["residentKey"] = "required".into();
    selection["requireResidentKey"] = true.into();
    selection["userVerification"] = "required".into();
    serde_json::from_value(value).map_err(|_| PasskeyError::Failed)
}

impl Passkeys<'_> {
    /// The method must be on and the origin usable; otherwise the routes do not exist.
    pub(super) async fn ready(&self) -> Result<RelyingParty, IdentityError> {
        if !self.identity.passkey_enabled().await? {
            return Err(PasskeyError::Disabled.into());
        }
        self.identity
            .passkey_relying_party()
            .ok_or_else(|| PasskeyError::Unsupported.into())
    }

    /// Starts adding a passkey to the caller: stores the ceremony state and returns the options.
    /// The options ask for a resident key and user verification, and exclude the person's existing
    /// credentials so the same authenticator is not enrolled twice. `client` is the caller's
    /// address, for the cap of live challenges.
    ///
    /// # Errors
    /// [`PasskeyError::Disabled`] and [`PasskeyError::Unsupported`]; [`IdentityError::Authz`]
    /// (`step_up_required`) for a PAT, a service account or a sign-in older than 15 minutes;
    /// [`PasskeyError::LimitReached`]; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn start_registration(
        &self,
        cx: &Ctx,
        client: Option<IpAddr>,
    ) -> Result<RegistrationStart, IdentityError> {
        let rp = self.ready().await?;
        require_step_up(cx.principal(), cx.now())?;
        let identity = self.identity;
        let user_id = cx.principal().user_id;
        let user = identity
            .user(user_id)
            .await?
            .ok_or(IdentityError::Unauthenticated)?;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let existing: Vec<Vec<u8>> =
            query_scalar("SELECT credential_id FROM identity.passkey WHERE user_id = $1")
                .bind(user_id.as_uuid())
                .fetch_all(&mut *tx)
                .await?;
        if i64::try_from(existing.len()).unwrap_or(i64::MAX) >= MAX_PASSKEYS {
            tx.rollback().await?;
            return Err(PasskeyError::LimitReached.into());
        }
        let exclude = (!existing.is_empty()).then_some(existing);
        let (options, state) = rp
            .webauthn(DEFAULT_RP_NAME)?
            .start_passkey_registration(user_id.as_uuid(), &user.email, &user.display_name, exclude)
            .map_err(|_| PasskeyError::Failed)?;
        let options = require_resident_key(&options)?;
        let state = serde_json::to_value(&state).map_err(|_| PasskeyError::Failed)?;
        let challenge_id = identity
            .passkey_challenges()
            .insert(&mut tx, Purpose::Register, Some(user_id), client, &state)
            .await?;
        tx.commit().await?;
        Ok(RegistrationStart {
            challenge_id,
            options,
        })
    }

    /// Finishes adding a passkey: verifies the browser's `response` against the challenge
    /// `challenge_id` (consumed first, even when verification fails), and stores the passkey with the
    /// audit event `identity.passkey.added` in one transaction. `name` defaults to a label.
    ///
    /// Every failure that says something about another person or the credential's history is
    /// [`PasskeyError::Failed`] (an expired, replayed or foreign challenge, a bad signature, a
    /// credential id held by anyone, including this person); a response made for another origin is
    /// [`PasskeyError::OriginMismatch`].
    ///
    /// # Errors
    /// As [`start_registration`](Self::start_registration), plus [`PasskeyError::InvalidName`],
    /// [`PasskeyError::Failed`] and [`PasskeyError::OriginMismatch`].
    #[tracing::instrument(skip_all)]
    pub async fn finish_registration(
        &self,
        cx: &Ctx,
        challenge_id: Uuid,
        name: Option<&str>,
        response: &RegisterPublicKeyCredential,
    ) -> Result<PasskeyView, IdentityError> {
        let rp = self.ready().await?;
        require_step_up(cx.principal(), cx.now())?;
        let name = name.map(valid_name).transpose()?;
        let identity = self.identity;
        let user_id = cx.principal().user_id;

        // The challenge is spent by being presented: commit the delete before anything can fail.
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let state = identity
            .passkey_challenges()
            .consume(&mut tx, challenge_id, Purpose::Register, Some(user_id))
            .await?;
        tx.commit().await?;
        let state: PasskeyRegistration = state
            .and_then(|s| serde_json::from_value(s).ok())
            .ok_or(PasskeyError::Failed)?;

        let passkey = match rp
            .webauthn(DEFAULT_RP_NAME)?
            .finish_passkey_registration(response, &state)
        {
            Ok(passkey) => passkey,
            Err(WebauthnError::InvalidRPOrigin) => return Err(PasskeyError::OriginMismatch.into()),
            Err(_) => return Err(PasskeyError::Failed.into()),
        };
        let credential = serde_json::to_value(&passkey).map_err(|_| PasskeyError::Failed)?;

        let now = cx.now();
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        // The person's row first, like every credential writer: the count and the insert cannot
        // race another registration of the same person.
        if lock_user(&mut tx, user_id.as_uuid()).await?.is_none() {
            tx.rollback().await?;
            return Err(IdentityError::Unauthenticated);
        }
        let held: i64 = query_scalar("SELECT count(*) FROM identity.passkey WHERE user_id = $1")
            .bind(user_id.as_uuid())
            .fetch_one(&mut *tx)
            .await?;
        if held >= MAX_PASSKEYS {
            tx.rollback().await?;
            return Err(PasskeyError::LimitReached.into());
        }
        let name = name.unwrap_or_else(|| format!("Passkey {}", held + 1));
        let id = Uuid::now_v7();
        let inserted = query(
            "INSERT INTO identity.passkey (id, user_id, name, credential_id, credential, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(user_id.as_uuid())
        .bind(&name)
        .bind(passkey.cred_id().as_slice())
        .bind(&credential)
        .bind(now)
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            let e = IdentityError::from(e);
            // A credential id someone holds, this person or another, is the uniform failure.
            return Err(if e.is_unique_violation() {
                PasskeyError::Failed.into()
            } else {
                e
            });
        }
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::PasskeyAdded {
                    user_id,
                    passkey_id: id,
                    name_len: name.chars().count(),
                },
            )
            .await?;
        tx.commit().await?;
        Ok(PasskeyView {
            id,
            name,
            created_at: now,
            last_used_at: None,
        })
    }
}
