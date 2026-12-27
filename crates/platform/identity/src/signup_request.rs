//! The emailed confirmation and the request lifecycle (OS6d, ADR-0120 sections 4 and 5).
//!
//! A person asks to join ([`Identity::request_signup`]); when the mode offers it, the address is
//! allowed and not yet a user, a single-use token `wps_` (32 random bytes, only its SHA-256 stored,
//! 24 hours) is mailed. The token is the proof of the address: nothing else confirms a request.
//! Confirming it either creates the user with the password the person chose (`domain`), or moves
//! the request to the admin's queue (`approval`). An admin approves (the user is created, the
//! address and its hash are cleared from the row) or denies (quietly).
//!
//! The request answers the same for every address. Tokens, passwords and addresses are never
//! logged and never put in an event (events carry the SHA-256 of the address).

use std::net::IpAddr;

use sqlx::{FromRow, query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, HasErrorCode as _};
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::model::{SignInMethod, User};
use crate::password::SessionRequest;
use crate::password::policy::{self, PolicyViolation};
use crate::password::throttle::ThrottleKey;
use crate::secrets::{b64, b64_32, plus, random, sha256};
use crate::sessions::{StartSession, Tier};
use crate::signup::{
    Admission, Admit, REQUEST_RETENTION_SECS, SignupMode, admission, authorize_read,
    authorize_write, load_policy,
};
use crate::users::NewUser;
use crate::{Identity, IdentityError, NewSession, SCHEMA};

/// The prefix of a confirmation token.
pub const SIGNUP_PREFIX: &str = "wps_";
/// How long a confirmation link works.
const LINK_TTL_SECS: i64 = 24 * 3_600;
/// The longest address a request will look at.
const EMAIL_MAX: usize = 320;
/// The default and the largest page of the admin list.
const PAGE_DEFAULT: u32 = 50;
const PAGE_MAX: u32 = 200;

/// A request that is not taken up.
#[derive(Debug)]
pub enum SignupRequestError {
    /// The mode does not offer self sign-up (`invite` or `closed`): `403 signup_closed`.
    Closed,
    /// The mode offers it but the emailed path cannot work (no mail, or password sign-in off):
    /// `404`.
    Unavailable,
    /// Anything else.
    Error(IdentityError),
}

impl<E: Into<IdentityError>> From<E> for SignupRequestError {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

/// A confirmation that did not go through.
#[derive(Debug)]
pub enum ConfirmFailure {
    /// The token is malformed, unknown, used or expired, or its address left the allowed domains:
    /// one answer for every cause.
    Invalid,
    /// The password does not meet the policy (`domain` mode); the token is still good.
    Policy(PolicyViolation),
    /// Too many wrong tokens from this address of the client: try again later.
    Throttled {
        /// Seconds until the lock ends (at least 1).
        retry_after_secs: i64,
    },
    /// The approval queue holds 100 requests; nothing was consumed.
    Full,
    /// The mode no longer offers the emailed path (or mail or password sign-in is off): `404`.
    Unavailable,
    /// Anything else.
    Error(IdentityError),
}

impl<E: Into<IdentityError>> From<E> for ConfirmFailure {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

/// What a confirmation did.
#[derive(Debug)]
pub enum ConfirmedSignup {
    /// `domain` mode: the user exists and a password session started.
    SignedIn {
        /// The cookie to set and the session's details.
        session: NewSession,
        /// The new user.
        user_id: UserId,
    },
    /// `approval` mode: the request waits for an admin; no user exists.
    Pending,
}

/// An approved request.
#[derive(Debug, Clone)]
pub struct ApprovedSignup {
    /// The request.
    pub request_id: Uuid,
    /// The user that was created.
    pub user: User,
}

/// Where a request is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignupRequestStatus {
    /// A mail was sent and the link is not used yet.
    Unconfirmed,
    /// Confirmed; waits for an admin.
    Pending,
    /// An admin approved it; the user exists.
    Approved,
    /// An admin denied it.
    Denied,
}

impl SignupRequestStatus {
    /// The wire and storage name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unconfirmed => "unconfirmed",
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
        }
    }

    fn parse(s: &str) -> Result<Self, IdentityError> {
        match s {
            "unconfirmed" => Ok(Self::Unconfirmed),
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "denied" => Ok(Self::Denied),
            _ => Err(IdentityError::Internal(
                "unknown request status in the database",
            )),
        }
    }
}

impl std::str::FromStr for SignupRequestStatus {
    type Err = IdentityError;

    fn from_str(s: &str) -> Result<Self, IdentityError> {
        Self::parse(s)
    }
}

/// A request as the admin list shows it. Never a token or an address hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignupRequest {
    /// The request's id.
    pub id: Uuid,
    /// The address; `None` once approved (the user holds it).
    pub email: Option<String>,
    /// `mail` or `oidc`.
    pub source: String,
    /// Where it is.
    pub status: SignupRequestStatus,
    /// The role the admin chose, once approved.
    pub role: Option<Role>,
    /// When it was asked.
    pub requested_at: Timestamp,
    /// When the address was confirmed.
    pub confirmed_at: Option<Timestamp>,
    /// When an admin decided.
    pub decided_at: Option<Timestamp>,
    /// The admin who decided.
    pub decided_by: Option<UserId>,
    /// The user an approval created.
    pub user_id: Option<UserId>,
}

/// Which requests to list.
#[derive(Debug, Clone, Default)]
pub struct SignupRequestQuery {
    /// Only this status.
    pub status: Option<SignupRequestStatus>,
    /// Only requests older than this one (the previous page's `next`).
    pub after: Option<Uuid>,
    /// How many (default 50, at most 200).
    pub limit: Option<u32>,
}

/// One page of requests, newest first.
#[derive(Debug, Clone)]
pub struct SignupRequestPage {
    /// The requests.
    pub items: Vec<SignupRequest>,
    /// Pass as `after` for the next page; `None` on the last page.
    pub next: Option<Uuid>,
}

#[derive(FromRow)]
struct RequestRow {
    id: Uuid,
    email: Option<String>,
    source: String,
    status: String,
    role: Option<String>,
    requested_at: Timestamp,
    confirmed_at: Option<Timestamp>,
    decided_at: Option<Timestamp>,
    decided_by: Option<Uuid>,
    user_id: Option<Uuid>,
}

impl TryFrom<RequestRow> for SignupRequest {
    type Error = IdentityError;

    fn try_from(r: RequestRow) -> Result<Self, IdentityError> {
        Ok(Self {
            id: r.id,
            email: r.email,
            source: r.source,
            status: SignupRequestStatus::parse(&r.status)?,
            role: r
                .role
                .map(|s| {
                    s.parse::<Role>()
                        .map_err(|_| IdentityError::Internal("unknown role in the database"))
                })
                .transpose()?,
            requested_at: r.requested_at,
            confirmed_at: r.confirmed_at,
            decided_at: r.decided_at,
            decided_by: r.decided_by.map(UserId::from_uuid),
            user_id: r.user_id.map(UserId::from_uuid),
        })
    }
}

fn new_token() -> Result<String, IdentityError> {
    Ok(format!("{SIGNUP_PREFIX}{}", b64(&random::<32>()?)))
}

/// The SHA-256 of a well-formed token, or `None` for anything else.
fn token_hash(token: &str) -> Option<[u8; 32]> {
    let rest = token.strip_prefix(SIGNUP_PREFIX)?;
    b64_32(rest)?;
    Some(sha256(token.as_bytes()))
}

fn email_hash(email: &str) -> Vec<u8> {
    sha256(email.as_bytes()).to_vec()
}

/// A plausible address: one `@`, something on both sides, no spaces, not absurdly long.
fn plausible(email: &str) -> bool {
    email.len() <= EMAIL_MAX
        && !email.chars().any(char::is_whitespace)
        && email
            .split_once('@')
            .is_some_and(|(l, d)| !l.is_empty() && d.contains('.') && !d.contains('@'))
}

fn seconds_until(now: Timestamp, until: Timestamp) -> i64 {
    let secs = until.as_jiff().duration_since(now.as_jiff()).as_secs();
    secs.max(1)
}

impl Identity {
    /// The link a token is delivered as: the token travels in the URL fragment, which no server,
    /// log or `Referer` ever sees.
    fn signup_link(&self, token: &str) -> String {
        let origin = self.config().public_origin.as_str().trim_end_matches('/');
        format!("{origin}/auth/signup/confirm#token={token}")
    }

    /// Whether the emailed path can work now: a notifier is installed and password sign-in is on.
    pub(crate) async fn emailed_path_available(&self) -> Result<bool, IdentityError> {
        Ok(self.signup_notifier().is_some() && self.password_enabled().await?)
    }

    /// Answers a request to join. `Ok` for every address when the mode offers the emailed path:
    /// whether the address is on an allowed domain, already a user, already requested, denied,
    /// throttled or the mail fails, the caller learns nothing. A mail is sent (after the answer is
    /// ready, in a detached task) only when the per-address backoff admits, the address is on an
    /// allowed domain in `domain` mode (any address in `approval`) and is not yet a user.
    ///
    /// A repeat request while one is `unconfirmed` replaces the token: the old link stops working.
    /// A `pending` or recently denied person gets nothing new.
    ///
    /// # Errors
    /// [`SignupRequestError::Closed`] in `invite` and `closed` mode;
    /// [`SignupRequestError::Unavailable`] without mail or password sign-in; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn request_signup(
        &self,
        email: &str,
        ip: Option<IpAddr>,
    ) -> Result<(), SignupRequestError> {
        let policy = self.current_signup_policy().await?;
        if !policy.mode.is_self_service() {
            return Err(SignupRequestError::Closed);
        }
        if !self.emailed_path_available().await? {
            return Err(SignupRequestError::Unavailable);
        }
        let email = email.trim().to_lowercase();
        if !plausible(&email) {
            return Ok(());
        }
        let notifier = self.signup_notifier();
        let cx = self.system_cx();
        let now = cx.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        // Lock order: the per-IP counter, then the per-address counter, then the request.
        let throttle = self.throttle();
        let ip_ok = match ip {
            Some(ip) => {
                throttle
                    .admit(&mut tx, &ThrottleKey::signup_ip(&ip.to_string()))
                    .await?
            }
            None => true,
        };
        let admitted = ip_ok
            && throttle
                .admit(&mut tx, &ThrottleKey::signup(&email))
                .await?;
        let eligible = admitted
            && match policy.mode {
                SignupMode::Domain => policy.admits_domain_of(&email),
                _ => true,
            };
        let is_user: bool = eligible
            && query_scalar(r#"SELECT EXISTS (SELECT 1 FROM identity."user" WHERE email = $1)"#)
                .bind(&email)
                .fetch_one(&mut *tx)
                .await?;
        if !eligible || is_user {
            tx.commit().await?;
            return Ok(());
        }
        let hash = email_hash(&email);
        let live: Option<(Uuid, String)> = query_as(
            "SELECT id, status FROM identity.signup_request
             WHERE email_hash = $1
               AND (status IN ('unconfirmed', 'pending') OR (status = 'denied' AND expires_at > $2))
             ORDER BY requested_at DESC LIMIT 1 FOR UPDATE",
        )
        .bind(&hash)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let token = new_token()?;
        let expires_at = plus(now, LINK_TTL_SECS);
        let request_id = match live {
            // Waiting for an admin, or quietly refused: nothing new, no mail.
            Some((_, status)) if status != "unconfirmed" => {
                tx.commit().await?;
                return Ok(());
            }
            Some((id, _)) => {
                query(
                    "UPDATE identity.signup_request SET token_hash = $2, expires_at = $3 WHERE id = $1",
                )
                .bind(id)
                .bind(sha256(token.as_bytes()).to_vec())
                .bind(expires_at)
                .execute(&mut *tx)
                .await?;
                id
            }
            None => {
                let id = Uuid::now_v7();
                let inserted = query(
                    "INSERT INTO identity.signup_request
                         (id, email_hash, email, source, token_hash, status, requested_at, expires_at)
                     VALUES ($1, $2, $3, 'mail', $4, 'unconfirmed', $5, $6)",
                )
                .bind(id)
                .bind(&hash)
                .bind(&email)
                .bind(sha256(token.as_bytes()).to_vec())
                .bind(now)
                .bind(expires_at)
                .execute(&mut *tx)
                .await
                .map_err(IdentityError::from);
                match inserted {
                    Ok(_) => {}
                    // Another request for the address won the race: it mails.
                    Err(e) if e.is_unique_violation() => {
                        tx.rollback().await?;
                        return Ok(());
                    }
                    Err(e) => return Err(e.into()),
                }
                self.sink()
                    .record(
                        &mut tx,
                        IdentityEvent::SignupRequested {
                            request_id: id,
                            source: "mail",
                            email_sha256: crate::invites::email_sha256_hex(&email),
                        },
                    )
                    .await?;
                id
            }
        };
        tx.commit().await?;
        if let Some(notifier) = notifier {
            let notice = crate::signup::SignupNotice {
                request_id,
                delivery_key: sha256(token.as_bytes())[..16]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
                to: email,
                link: self.signup_link(&token),
                expires_at,
            };
            tokio::spawn(async move {
                notifier.notify(&notice).await;
            });
        }
        Ok(())
    }

    /// Counts a wrong token against the client's address key.
    async fn count_wrong_token(&self, ip: Option<IpAddr>) -> Result<(), IdentityError> {
        let Some(ip) = ip else { return Ok(()) };
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        self.throttle()
            .record_failure(&mut tx, &ThrottleKey::signup_ip(&ip.to_string()))
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Confirms the emailed link.
    ///
    /// In `domain` mode the password must meet the policy (a refusal keeps the token), and one
    /// transaction creates the user (the policy's domain role, gated like an invited person),
    /// stores the password credential, removes the request and starts a password session. In
    /// `approval` mode `password` is ignored; the request becomes `pending` through the shared
    /// admission (at most 100 wait) and no user exists. Either way the token is single use.
    ///
    /// # Errors
    /// [`ConfirmFailure`].
    #[tracing::instrument(skip_all)]
    pub async fn confirm_signup(
        &self,
        token: &str,
        password: &str,
        display_name: Option<&str>,
        request: &SessionRequest<'_>,
    ) -> Result<ConfirmedSignup, ConfirmFailure> {
        let policy = self.current_signup_policy().await?;
        if !policy.mode.is_self_service() || !self.emailed_path_available().await? {
            return Err(ConfirmFailure::Unavailable);
        }
        let cx = self.system_cx();
        let now = cx.now();
        // A client that guessed wrong too often waits, whatever it sends next.
        if let Some(ip) = request.ip {
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
            let locked = self
                .throttle()
                .locked_until(&mut tx, &ThrottleKey::signup_ip(&ip.to_string()))
                .await?;
            tx.rollback().await?;
            if let Some(until) = locked {
                return Err(ConfirmFailure::Throttled {
                    retry_after_secs: seconds_until(now, until),
                });
            }
        }
        let Some(hash) = token_hash(token) else {
            self.count_wrong_token(request.ip).await?;
            return Err(ConfirmFailure::Invalid);
        };
        // Read first, so a policy refusal costs no hash and keeps the token.
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let found: Option<String> = query_scalar(
            "SELECT email FROM identity.signup_request
             WHERE token_hash = $1 AND status = 'unconfirmed' AND expires_at > $2",
        )
        .bind(hash.to_vec())
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(email) = found else {
            self.count_wrong_token(request.ip).await?;
            return Err(ConfirmFailure::Invalid);
        };
        let domain = policy.mode == SignupMode::Domain;
        let fresh = if domain {
            if !policy.admits_domain_of(&email) {
                return Err(ConfirmFailure::Invalid);
            }
            policy::check_min(password, &email, self.config().password.min_length as usize)
                .map_err(ConfirmFailure::Policy)?;
            Some(self.password_hasher().hash(password).await?)
        } else {
            None
        };
        let gated = domain && policy.domain_role != Role::Guest && self.any_step_required().await;

        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        // The instance row first (OV1b D8): in local mode nobody signs up. Then the identity lock
        // (as the OIDC admission takes it), then the request row.
        if crate::setup::lock_local_mode(&mut tx).await?.is_some() {
            tx.rollback().await?;
            return Err(ConfirmFailure::Invalid);
        }
        crate::locks::lock(&mut tx).await?;
        let current = load_policy(&mut tx, false).await?;
        if current.mode != policy.mode || current.domains != policy.domains {
            tx.rollback().await?;
            return Err(ConfirmFailure::Invalid);
        }
        let row: Option<(Uuid, String)> = query_as(
            "SELECT id, email FROM identity.signup_request
             WHERE token_hash = $1 AND status = 'unconfirmed' AND expires_at > $2 FOR UPDATE",
        )
        .bind(hash.to_vec())
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((request_id, email)) = row else {
            tx.rollback().await?;
            return Err(ConfirmFailure::Invalid);
        };
        let Some(password_hash) = fresh else {
            // approval: the shared admission files it under the cap.
            let admitted = admission(&mut tx, now, Admit::Mail { request_id }).await;
            return match admitted {
                Ok(Admission::Filed(_)) => {
                    self.sink()
                        .record(&mut tx, IdentityEvent::SignupConfirmed { request_id })
                        .await?;
                    tx.commit().await?;
                    Ok(ConfirmedSignup::Pending)
                }
                Ok(Admission::Existing(_)) => {
                    tx.commit().await?;
                    Ok(ConfirmedSignup::Pending)
                }
                Ok(Admission::Denied) | Err(IdentityError::NotFound) => {
                    tx.rollback().await?;
                    Err(ConfirmFailure::Invalid)
                }
                Ok(Admission::Full) => {
                    tx.rollback().await?;
                    Err(ConfirmFailure::Full)
                }
                Err(e) => Err(e.into()),
            };
        };
        // domain: the person becomes a user.
        let created = self
            .create_user_in_tx(
                &mut tx,
                &NewUser {
                    email: &email,
                    google_sub: None,
                    name: display_name.map(str::trim).filter(|n| !n.is_empty()),
                    picture: None,
                    role: policy.domain_role,
                    invited_by: None,
                    gated,
                },
                now,
            )
            .await?;
        let Some(user) = created else {
            // The address became a user meanwhile: the link has nothing left to do.
            query("DELETE FROM identity.signup_request WHERE id = $1")
                .bind(request_id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Err(ConfirmFailure::Invalid);
        };
        query(
            "INSERT INTO identity.credential (user_id, kind, hash, version, created_at)
             VALUES ($1, 'password', $2, 1, $3)",
        )
        .bind(user.id.as_uuid())
        .bind(&password_hash)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        query("DELETE FROM identity.signup_request WHERE id = $1")
            .bind(request_id)
            .execute(&mut *tx)
            .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::UserProvisioned {
                    user_id: user.id,
                    role: user.role,
                },
            )
            .await?;
        self.sink()
            .record(&mut tx, IdentityEvent::SignupConfirmed { request_id })
            .await?;
        let (session, rotated) = self
            .start_session_in(
                &mut tx,
                StartSession {
                    user_id: user.id,
                    method: SignInMethod::Password,
                    auth_time: Some(now),
                    presented: request.presented,
                    ip: request.ip,
                    user_agent: request.user_agent,
                    provider_id: None,
                },
                Tier::plain(),
            )
            .await?;
        tx.commit().await?;
        if let Some(user) = rotated {
            self.evict_user(user);
        }
        Ok(ConfirmedSignup::SignedIn {
            session,
            user_id: user.id,
        })
    }

    /// Approves a `pending` request as `role` (`member`, `guest` or `admin`): creates the user
    /// (gated like an invited person), clears the row's address, address hash and token, and
    /// records the decision. Admin plus a fresh browser sign-in. For a `mail` request, when mail
    /// and password sign-in are on, a mailed password-reset link lets the person set a password
    /// (a `oidc` request signs in with the provider: nothing is mailed).
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] (not an admin, or no such request), `step_up_required`,
    /// [`IdentityError::Conflict`] when the request is not pending or the address is a user, or a
    /// database failure.
    #[tracing::instrument(skip_all)]
    pub async fn approve_signup(
        &self,
        cx: &Ctx,
        request_id: Uuid,
        role: Role,
    ) -> Result<ApprovedSignup, IdentityError> {
        authorize_write(cx)?;
        let now = cx.now();
        let admin = cx.principal().user_id;
        let gated = role != Role::Guest && self.any_step_required().await;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        // The instance row first (OV1b D8): approving admits a person.
        crate::local_owner::refuse_in_local_mode(&mut tx).await?;
        crate::locks::lock(&mut tx).await?;
        let row: Option<(String, String, Option<String>)> = query_as(
            "SELECT status, source, email FROM identity.signup_request WHERE id = $1 FOR UPDATE",
        )
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?;
        let (status, source, email) = row.ok_or(IdentityError::NotFound)?;
        if status != "pending" {
            return Err(IdentityError::Conflict("the request is not pending"));
        }
        let email = email.ok_or(IdentityError::Internal("a pending request has no address"))?;
        let user = self
            .create_user_in_tx(
                &mut tx,
                &NewUser {
                    email: &email,
                    google_sub: None,
                    name: None,
                    picture: None,
                    role,
                    invited_by: Some(admin),
                    gated,
                },
                now,
            )
            .await?
            .ok_or(IdentityError::Conflict("a user with this address exists"))?;
        query(
            "UPDATE identity.signup_request
             SET status = 'approved', email = NULL, email_hash = NULL, token_hash = NULL,
                 role = $2, user_id = $3, decided_by = $4, decided_at = $5
             WHERE id = $1",
        )
        .bind(request_id)
        .bind(role.as_str())
        .bind(user.id.as_uuid())
        .bind(admin.as_uuid())
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::UserProvisioned {
                    user_id: user.id,
                    role: user.role,
                },
            )
            .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::SignupApproved {
                    request_id,
                    user_id: user.id,
                    role,
                    by: admin,
                },
            )
            .await?;
        tx.commit().await?;
        if source == "mail"
            && self.signup_notifier().is_some()
            && let Err(e) = self.passwords().request_reset(&email, None).await
        {
            tracing::warn!(code = ?e.error_code(), "identity: the approval's password link could not be issued");
        }
        Ok(ApprovedSignup { request_id, user })
    }

    /// Denies a `pending` request. Quiet: nobody is told and nothing is mailed; the person who
    /// asks again gets the usual answer and no mail until the row is swept (30 days). Denying a
    /// denied request changes nothing. Admin plus a fresh browser sign-in.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] (not an admin, or no such request), `step_up_required`,
    /// [`IdentityError::Conflict`] when the request is not pending, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn deny_signup(&self, cx: &Ctx, request_id: Uuid) -> Result<(), IdentityError> {
        authorize_write(cx)?;
        let now = cx.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let status: Option<String> =
            query_scalar("SELECT status FROM identity.signup_request WHERE id = $1 FOR UPDATE")
                .bind(request_id)
                .fetch_optional(&mut *tx)
                .await?;
        match status.as_deref() {
            None => return Err(IdentityError::NotFound),
            Some("denied") => {
                tx.rollback().await?;
                return Ok(());
            }
            Some("pending") => {}
            Some(_) => return Err(IdentityError::Conflict("the request is not pending")),
        }
        query(
            "UPDATE identity.signup_request
             SET status = 'denied', token_hash = NULL, decided_by = $2, decided_at = $3,
                 expires_at = $4
             WHERE id = $1",
        )
        .bind(request_id)
        .bind(cx.principal().user_id.as_uuid())
        .bind(now)
        .bind(plus(now, REQUEST_RETENTION_SECS))
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::SignupDenied {
                    request_id,
                    by: cx.principal().user_id,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The requests, newest first, optionally of one status. Admin only (a member gets
    /// `NotFound`). Never returns a token or an address hash.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn list_signup_requests(
        &self,
        cx: &Ctx,
        q: &SignupRequestQuery,
    ) -> Result<SignupRequestPage, IdentityError> {
        authorize_read(cx)?;
        let limit = q.limit.unwrap_or(PAGE_DEFAULT).clamp(1, PAGE_MAX);
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let rows: Vec<RequestRow> = query_as(
            "SELECT id, email, source, status, role, requested_at, confirmed_at, decided_at,
                    decided_by, user_id
             FROM identity.signup_request
             WHERE ($1::text IS NULL OR status = $1) AND ($2::uuid IS NULL OR id < $2)
             ORDER BY id DESC LIMIT $3",
        )
        .bind(q.status.map(SignupRequestStatus::as_str))
        .bind(q.after)
        .bind(i64::from(limit) + 1)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut items = rows
            .into_iter()
            .map(SignupRequest::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let next = (items.len() > limit as usize).then(|| {
            items.truncate(limit as usize);
            items.last().map(|r| r.id)
        });
        Ok(SignupRequestPage {
            items,
            next: next.flatten(),
        })
    }
}
