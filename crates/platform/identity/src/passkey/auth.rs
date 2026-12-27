//! Passkey sign-in and step-up (OS6h plan P3, P5, P6, P10, P11, P13).
//!
//! Both ceremonies are discoverable: the start copies no credential into the stored state, and the
//! person is learned from the credential's user handle. `finish` consumes the challenge first, then
//! in one transaction locks the person's row and the passkey row, rebuilds the credential from the
//! stored row (so its counter is the current one, whatever happened since `start`), verifies the
//! response against it, stores the new counter and starts the session. Every failure is the one
//! uniform [`PasskeyError::Failed`]; its reason goes into the audit row only, with the address hash.
//! Nothing here logs or records a challenge, a response, a public key or a credential id.

use std::fmt;
use std::net::IpAddr;

use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PublicKeyCredential, RequestChallengeResponse,
    WebauthnError,
};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::PasskeyError;
use super::challenge::Purpose;
use super::service::Passkeys;
use crate::events::IdentityEvent;
use crate::invites::hex;
use crate::model::SignInMethod;
use crate::password::throttle::ThrottleKey;
use crate::password::{SessionRequest, lock_user};
use crate::secrets::sha256;
use crate::sessions::StartSession;
use crate::{Identity, IdentityError, NewSession, SCHEMA};

/// What starting a sign-in or a step-up returns: the options for `navigator.credentials.get` and the
/// id of the stored challenge the browser sends back with its response.
pub struct AuthenticationStart {
    /// The stored challenge (send it back to the matching `finish`).
    pub challenge_id: Uuid,
    /// The request options (the SPA decodes the base64url fields). No `mediation` hint: the browser
    /// shows its modal passkey picker.
    pub options: RequestChallengeResponse,
}

impl fmt::Debug for AuthenticationStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The options hold a challenge: never formatted.
        f.debug_struct("AuthenticationStart")
            .field("challenge_id", &self.challenge_id)
            .finish_non_exhaustive()
    }
}

/// Which ceremony a `finish` completes.
#[derive(Clone, Copy)]
enum Mode {
    /// The anonymous sign-in.
    SignIn,
    /// The confirmation of the signed-in person `user`, whose live session is `session`.
    StepUp { user: UserId, session: Uuid },
}

impl Mode {
    const fn purpose(self) -> Purpose {
        match self {
            Self::SignIn => Purpose::Authenticate,
            Self::StepUp { .. } => Purpose::StepUp,
        }
    }

    const fn owner(self) -> Option<UserId> {
        match self {
            Self::SignIn => None,
            Self::StepUp { user, .. } => Some(user),
        }
    }
}

/// The throttle keys of one attempt: the per-address key and, for a step-up, the person's.
struct Keys {
    account: Option<ThrottleKey>,
    ip: Option<ThrottleKey>,
    ip_addr: Option<IpAddr>,
}

fn seconds_until(now: Timestamp, until: Timestamp) -> i64 {
    let nanos = until.as_nanosecond() - now.as_nanosecond();
    i64::try_from((nanos + 999_999_999) / 1_000_000_000)
        .unwrap_or(i64::MAX)
        .max(1)
}

impl Passkeys<'_> {
    /// Starts a passkey sign-in: stores the ceremony state (no person yet) and returns the options.
    /// `client` is the caller's address, for the cap of live challenges.
    ///
    /// # Errors
    /// [`PasskeyError::Disabled`] and [`PasskeyError::Unsupported`]; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn start_authentication(
        &self,
        client: Option<IpAddr>,
    ) -> Result<AuthenticationStart, IdentityError> {
        self.start(Purpose::Authenticate, None, client).await
    }

    /// Starts confirming the signed-in person with a passkey. Any browser session may do it.
    ///
    /// # Errors
    /// [`PasskeyError::Disabled`], [`PasskeyError::Unsupported`]; [`PasskeyError::NoPasskey`] when
    /// the person has none; [`IdentityError::Forbidden`] for anything but a browser session; a
    /// database failure.
    #[tracing::instrument(skip_all)]
    pub async fn start_step_up(
        &self,
        cx: &Ctx,
        client: Option<IpAddr>,
    ) -> Result<AuthenticationStart, IdentityError> {
        self.ready().await?;
        if cx.principal().kind != PrincipalKind::Session {
            return Err(IdentityError::Forbidden(
                "a passkey confirms a browser session",
            ));
        }
        self.start(Purpose::StepUp, Some(cx.principal().user_id), client)
            .await
    }

    async fn start(
        &self,
        purpose: Purpose,
        user: Option<UserId>,
        client: Option<IpAddr>,
    ) -> Result<AuthenticationStart, IdentityError> {
        let rp = self.ready().await?;
        let identity = self.identity;
        let cx = identity.system_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        if let Some(user) = user {
            let held: i64 =
                query_scalar("SELECT count(*) FROM identity.passkey WHERE user_id = $1")
                    .bind(user.as_uuid())
                    .fetch_one(&mut *tx)
                    .await?;
            if held == 0 {
                tx.rollback().await?;
                return Err(PasskeyError::NoPasskey.into());
            }
        }
        let (mut options, state) = rp
            .webauthn(super::rp::DEFAULT_RP_NAME)?
            .start_discoverable_authentication()
            .map_err(|_| PasskeyError::Failed)?;
        // The library asks for the conditional (autofill) UI; this ceremony is the button's modal
        // picker.
        options.mediation = None;
        let state = serde_json::to_value(&state).map_err(|_| PasskeyError::Failed)?;
        let challenge_id = identity
            .passkey_challenges()
            .insert(&mut tx, purpose, user, client, &state)
            .await?;
        tx.commit().await?;
        Ok(AuthenticationStart {
            challenge_id,
            options,
        })
    }

    /// Finishes a passkey sign-in: verifies `response` against the challenge `challenge_id` and the
    /// stored credential, and starts a session (`sign_in_method = 'passkey'`, `auth_time = now`),
    /// rotating the session `request` presents. Returns the session and the person.
    ///
    /// Every failure is [`PasskeyError::Failed`] (an unknown credential, a suspended person, a wrong,
    /// replayed or expired challenge, a bad signature, a wrong origin, a counter at or below the
    /// stored one, a removed credential); failures count on the per-address throttle key and a locked
    /// address is refused with [`PasskeyError::Throttled`] before any work.
    ///
    /// # Errors
    /// As above, plus [`PasskeyError::Disabled`] and a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn finish_authentication(
        &self,
        challenge_id: Uuid,
        response: &PublicKeyCredential,
        request: &SessionRequest<'_>,
    ) -> Result<(NewSession, UserId), IdentityError> {
        self.finish(Mode::SignIn, challenge_id, response, request)
            .await
    }

    /// Finishes confirming the signed-in person (`cx`, whose live session is `session_id`): as
    /// [`finish_authentication`](Self::finish_authentication), but the credential must be the
    /// person's own, failures count against the person as well as the address, and the new session
    /// replaces the presented one. The caller has checked the session's CSRF token.
    ///
    /// # Errors
    /// As [`finish_authentication`](Self::finish_authentication).
    #[tracing::instrument(skip_all)]
    pub async fn finish_step_up(
        &self,
        cx: &Ctx,
        session_id: Uuid,
        challenge_id: Uuid,
        response: &PublicKeyCredential,
        request: &SessionRequest<'_>,
    ) -> Result<NewSession, IdentityError> {
        if cx.principal().kind != PrincipalKind::Session {
            return Err(IdentityError::Forbidden(
                "a passkey confirms a browser session",
            ));
        }
        let mode = Mode::StepUp {
            user: cx.principal().user_id,
            session: session_id,
        };
        self.finish(mode, challenge_id, response, request)
            .await
            .map(|(session, _)| session)
    }

    async fn finish(
        &self,
        mode: Mode,
        challenge_id: Uuid,
        response: &PublicKeyCredential,
        request: &SessionRequest<'_>,
    ) -> Result<(NewSession, UserId), IdentityError> {
        let rp = self.ready().await?;
        let identity = self.identity;
        let account = match mode {
            Mode::SignIn => None,
            Mode::StepUp { user, .. } => {
                let email = identity
                    .user(user)
                    .await?
                    .map(|u| u.email)
                    .ok_or(IdentityError::Unauthenticated)?;
                Some(ThrottleKey::account(&email.trim().to_lowercase()))
            }
        };
        let keys = Keys {
            account,
            ip: request.ip.map(|ip| ThrottleKey::ip(&ip.to_string())),
            ip_addr: request.ip,
        };

        // A locked address (or person) is refused before anything is read or verified.
        let cx = identity.system_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let mut locked: Option<Timestamp> = None;
        for key in keys.account.iter().chain(keys.ip.iter()) {
            if let Some(until) = identity.throttle().locked_until(&mut tx, key).await? {
                locked = Some(locked.map_or(until, |l| l.max(until)));
            }
        }
        tx.rollback().await?;
        if let Some(until) = locked {
            return Err(PasskeyError::Throttled {
                retry_after_secs: seconds_until(cx.now(), until),
            }
            .into());
        }

        // The challenge is spent by being presented: commit the delete before anything can fail.
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let state = identity
            .passkey_challenges()
            .consume(&mut tx, challenge_id, mode.purpose(), mode.owner())
            .await?;
        tx.commit().await?;
        let Some(state) = state else {
            return Err(self.fail(&keys, "challenge").await);
        };
        let Ok(state) = serde_json::from_value::<DiscoverableAuthentication>(state) else {
            return Err(self.fail(&keys, "challenge").await);
        };

        let webauthn = rp.webauthn(super::rp::DEFAULT_RP_NAME)?;
        let Ok((user_uuid, credential_id)) =
            webauthn.identify_discoverable_authentication(response)
        else {
            return Err(self.fail(&keys, "bad_response").await);
        };
        let user_id = UserId::from_uuid(user_uuid);
        if let Mode::StepUp { user, .. } = mode
            && user != user_id
        {
            return Err(self.fail(&keys, "wrong_person").await);
        }

        // Read before the transaction begins: resolving a principal needs its own connection.
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let held: Option<Uuid> = query_scalar(
            "SELECT id FROM identity.passkey WHERE credential_id = $1 AND user_id = $2",
        )
        .bind(credential_id)
        .bind(user_uuid)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        if held.is_none() {
            return Err(self.fail(&keys, "unknown_credential").await);
        }
        let tier = match identity.session_tier(user_id).await {
            Ok(tier) => tier,
            Err(IdentityError::Unauthenticated) => return Err(self.fail(&keys, "inactive").await),
            Err(e) => return Err(e),
        };

        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        // The lock order: the person's row, then the passkey row.
        let person = lock_user(&mut tx, user_uuid).await?;
        if !matches!(person, Some((ref status, false)) if status == "active") {
            tx.rollback().await?;
            return Err(self.fail(&keys, "inactive").await);
        }
        let row: Option<(Uuid, serde_json::Value)> = query_as(
            "SELECT id, credential FROM identity.passkey \
             WHERE credential_id = $1 AND user_id = $2 FOR UPDATE",
        )
        .bind(credential_id)
        .bind(user_uuid)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((passkey_id, stored)) = row else {
            tx.rollback().await?;
            return Err(self.fail(&keys, "unknown_credential").await);
        };
        if let Mode::StepUp { session, .. } = mode {
            let live: Option<i32> = query_scalar(
                "SELECT 1 FROM identity.session \
                 WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL FOR UPDATE",
            )
            .bind(session)
            .bind(user_uuid)
            .fetch_optional(&mut *tx)
            .await?;
            if live.is_none() {
                tx.rollback().await?;
                return Err(self.fail(&keys, "challenge").await);
            }
        }
        let Ok(mut passkey) = serde_json::from_value::<Passkey>(stored) else {
            tx.rollback().await?;
            return Err(self.fail(&keys, "bad_response").await);
        };
        let verified = webauthn.finish_discoverable_authentication_v2(response, state, &passkey);
        let result = match verified {
            Ok(result) => result,
            Err(error) => {
                tx.rollback().await?;
                let reason = match error {
                    WebauthnError::InvalidRPOrigin => "origin_mismatch",
                    WebauthnError::CredentialPossibleCompromise => "credential_possibly_cloned",
                    _ => "bad_response",
                };
                return Err(self.fail(&keys, reason).await);
            }
        };
        passkey.update_credential(&result);
        let Ok(updated) = serde_json::to_value(&passkey) else {
            tx.rollback().await?;
            return Err(self.fail(&keys, "bad_response").await);
        };

        let now = cx.now();
        query("UPDATE identity.passkey SET credential = $2, last_used_at = $3 WHERE id = $1")
            .bind(passkey_id)
            .bind(&updated)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        let started = identity
            .start_session_in(
                &mut tx,
                StartSession {
                    user_id,
                    method: SignInMethod::Passkey,
                    auth_time: Some(now),
                    presented: request.presented,
                    ip: request.ip,
                    user_agent: request.user_agent,
                    provider_id: None,
                },
                tier,
            )
            .await;
        let (session, rotated) = match started {
            Ok(done) => done,
            Err(IdentityError::Unauthenticated) => {
                tx.rollback().await?;
                return Err(self.fail(&keys, "inactive").await);
            }
            Err(e) => return Err(e),
        };
        let event = match mode {
            Mode::SignIn => IdentityEvent::PasskeySignInSucceeded {
                user_id,
                passkey_id,
            },
            Mode::StepUp { .. } => IdentityEvent::PasskeyStepUp {
                user_id,
                passkey_id,
            },
        };
        identity.sink().record(&mut tx, event).await?;
        if let Some(account) = &keys.account {
            identity.throttle().clear(&mut tx, account).await?;
        }
        tx.commit().await?;
        if let Some(user) = rotated {
            identity.evict_user(user);
        }
        Ok((session, user_id))
    }

    /// Counts one failure against the address (and the person, for a step-up), records it with its
    /// reason, and returns the uniform refusal. A failure to record is returned instead, so a
    /// database outage never reads as a wrong passkey.
    async fn fail(&self, keys: &Keys, reason: &str) -> IdentityError {
        match self.record_failure(keys, reason).await {
            Ok(()) => PasskeyError::Failed.into(),
            Err(e) => e,
        }
    }

    async fn record_failure(&self, keys: &Keys, reason: &str) -> Result<(), IdentityError> {
        let identity = self.identity;
        let throttle = identity.throttle();
        let cx = identity.system_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let mut engaged = Vec::new();
        if let Some(key) = &keys.account {
            let state = throttle.record_failure(&mut tx, key).await?;
            if state.locked_until.is_some() {
                engaged.push(("account", state.failures));
            }
        }
        if let Some(key) = &keys.ip {
            let state = throttle.record_failure(&mut tx, key).await?;
            if state.locked_until.is_some() {
                engaged.push(("ip", state.failures));
            }
        }
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::PasskeySignInFailed {
                    reason: reason.to_owned(),
                    ip_hash: keys
                        .ip_addr
                        .map(|ip| hex(&sha256(format!("ip:{ip}").as_bytes()))),
                },
            )
            .await?;
        for (scope, failures) in engaged {
            identity
                .sink()
                .record(
                    &mut tx,
                    IdentityEvent::ThrottleEngaged {
                        failures: u32::try_from(failures).unwrap_or(0),
                        scope: scope.to_owned(),
                    },
                )
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

impl Identity {
    /// Whether `user` has at least one passkey (the step-up entry point sends such a person to the
    /// SPA's confirm page).
    ///
    /// # Errors
    /// A database failure.
    pub async fn has_passkey(&self, user: UserId) -> Result<bool, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let held: Option<i32> =
            query_scalar("SELECT 1 FROM identity.passkey WHERE user_id = $1 LIMIT 1")
                .bind(user.as_uuid())
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(held.is_some())
    }
}
