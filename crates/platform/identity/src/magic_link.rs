//! Magic-link sign-in (OS6i, ADR-0120 section 3): a person who already has an account asks for a
//! one-time link by email and signs in with one click and one POST.
//!
//! A token is `wpm_` and 32 random bytes in base64url; only its SHA-256 is stored. It lasts 15
//! minutes and works once, in the browser that asked: the request sets a binding cookie whose
//! SHA-256 is stored with the link, and confirming compares it in constant time. The token travels
//! in the URL fragment, so no GET can consume it. A person has at most five live links. The request
//! answers the same for every address and never creates an account; an unknown address, an inactive
//! person and a throttled request all look like success. Tokens, cookie values, addresses and links
//! are never logged and never put in an event.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;

use futures_core::future::BoxFuture;
use sqlx::{query, query_as, query_scalar};
use subtle::ConstantTimeEq as _;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::invites::hex;
use crate::model::SignInMethod;
use crate::password::SessionRequest;
use crate::password::throttle::ThrottleKey;
use crate::providers::model::{MAGIC_LINK_LOCK, MAGIC_LINK_SLUG};
use crate::secrets::{b64, b64_32, plus, random, sha256};
use crate::sessions::StartSession;
use crate::{Identity, IdentityError, NewSession, SCHEMA};

/// The prefix of a magic-link token.
pub const MAGIC_PREFIX: &str = "wpm_";
/// How long a link works, in seconds.
pub const MAGIC_TTL_SECS: i64 = 900;
/// The most live links one person has.
const LIVE_MAX: i64 = 5;
/// The longest address a request will look up.
const EMAIL_MAX: usize = 320;

/// What a [`MagicLinkNotifier`] is given. `Debug` omits the address and the link.
#[derive(Clone)]
pub struct MagicLinkNotice {
    /// The link row's id (a stable idempotency key for the mail).
    pub link_id: Uuid,
    /// Where to send it: the person's address on file.
    pub to: String,
    /// The link with the token in its fragment. Never log it.
    pub link: String,
    /// When the link stops working.
    pub expires_at: Timestamp,
}

impl fmt::Debug for MagicLinkNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MagicLinkNotice")
            .field("link_id", &self.link_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Delivers a sign-in link to a person. Identity cannot depend on the mail crate, so the
/// composition root implements this over the platform mail service and installs it only when mail
/// is on. A failure is the implementation's to log (without the address or the link): the request's
/// answer never changes.
pub trait MagicLinkNotifier: Send + Sync {
    /// Whether links can be delivered right now; an unavailable notifier counts as none (mail off),
    /// and the answer may change at run time without a restart (OS6j).
    fn available(&self) -> bool {
        true
    }

    /// Sends the link to `notice.to`.
    fn notify<'a>(&'a self, notice: &'a MagicLinkNotice) -> BoxFuture<'a, ()>;
}

/// A started magic-link sign-in. `Debug` omits the session's secrets.
#[derive(Debug)]
pub struct MagicSignIn {
    /// The session and its cookies.
    pub session: NewSession,
    /// The person who signed in.
    pub user_id: UserId,
    /// Where to send the browser: the same-origin path the request asked for, else `/`. The
    /// caller overrides it for a person pending onboarding.
    pub return_path: String,
}

/// A magic-link operation that did not succeed.
#[derive(Debug)]
pub enum MagicLinkFailure {
    /// The method is not available: its provider is off or mail is off. An instance-wide fact,
    /// never about an address.
    Unavailable,
    /// The token is malformed, unknown, used, expired or of a person who cannot sign in: one
    /// answer for every cause.
    Invalid,
    /// The link is live but this browser did not ask for it. The link is not consumed.
    WrongBrowser,
    /// Too many failed confirmations from this client address.
    Throttled {
        /// Seconds until the lock ends (at least 1).
        retry_after_secs: i64,
    },
    /// Anything else (a database failure).
    Error(IdentityError),
}

impl<E: Into<IdentityError>> From<E> for MagicLinkFailure {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

/// The magic-link service functions. Get one from [`Identity::magic_links`].
#[derive(Debug, Clone, Copy)]
pub struct MagicLinks<'a> {
    identity: &'a Identity,
}

impl Identity {
    /// The magic-link service: request a link, confirm one.
    #[must_use]
    pub fn magic_links(&self) -> MagicLinks<'_> {
        MagicLinks { identity: self }
    }

    /// The link a token is delivered as: the token travels in the URL fragment, which no server,
    /// log or `Referer` ever sees.
    fn magic_link_url(&self, token: &str) -> String {
        let origin = self.config().public_origin.as_str().trim_end_matches('/');
        format!("{origin}/auth/magic-link/confirm#token={token}")
    }
}

#[derive(sqlx::FromRow)]
struct TargetRow {
    id: Uuid,
    email: String,
    status: String,
    is_system: bool,
}

/// Whom a request is for.
#[derive(Clone, Copy)]
enum Lookup<'a> {
    /// The address a caller named (the anonymous request).
    Email(&'a str),
    /// The person themselves, with the address read from their row.
    User { id: UserId, email: &'a str },
}

impl Lookup<'_> {
    fn email(&self) -> &str {
        match self {
            Self::Email(email) | Self::User { email, .. } => email,
        }
    }
}

fn new_token() -> Result<String, IdentityError> {
    Ok(format!("{MAGIC_PREFIX}{}", b64(&random::<32>()?)))
}

/// The SHA-256 of a well-formed token, or `None` for anything else.
fn token_hash(token: &str) -> Option<[u8; 32]> {
    let rest = token.strip_prefix(MAGIC_PREFIX)?;
    b64_32(rest)?;
    Some(sha256(token.as_bytes()))
}

fn seconds_until(now: Timestamp, until: Timestamp) -> i64 {
    let nanos = until.as_nanosecond() - now.as_nanosecond();
    i64::try_from((nanos + 999_999_999) / 1_000_000_000)
        .unwrap_or(i64::MAX)
        .max(1)
}

impl MagicLinks<'_> {
    /// A fresh value for the browser-binding cookie: 32 random bytes in base64url.
    ///
    /// # Errors
    /// [`IdentityError::Internal`] when the system random source fails.
    pub fn new_browser_value() -> Result<String, IdentityError> {
        Ok(b64(&random::<32>()?))
    }

    /// Whether `value` has the shape of a binding-cookie value this service made (43 base64url
    /// characters): a request from a browser that holds one reuses it.
    #[must_use]
    pub fn is_browser_value(value: &str) -> bool {
        b64_32(value).is_some()
    }

    /// The notifier, when the method is available: a notifier is installed and the registry row
    /// is on.
    async fn available(&self) -> Result<Arc<dyn MagicLinkNotifier>, MagicLinkFailure> {
        let Some(notifier) = self.identity.magic_notifier() else {
            return Err(MagicLinkFailure::Unavailable);
        };
        if !self.identity.magic_link_enabled().await? {
            return Err(MagicLinkFailure::Unavailable);
        }
        Ok(notifier)
    }

    /// Takes the method's lock shared, first in a transaction, and checks that the registry row is
    /// still there under it: a disable that committed first is seen, and one that comes later
    /// waits for this transaction. Rolls back and answers `Unavailable` when the row is gone.
    async fn hold_enabled(tx: &mut Tx) -> Result<(), MagicLinkFailure> {
        query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(MAGIC_LINK_LOCK)
            .execute(&mut **tx)
            .await?;
        let on: bool =
            query_scalar("SELECT EXISTS (SELECT 1 FROM identity.auth_provider WHERE slug = $1)")
                .bind(MAGIC_LINK_SLUG)
                .fetch_one(&mut **tx)
                .await?;
        if on {
            Ok(())
        } else {
            Err(MagicLinkFailure::Unavailable)
        }
    }

    /// Answers a request for a link. `Ok` for every well-formed call, whether the address is known
    /// or not, active or not, throttled or not. For an active person with both throttle keys
    /// admitting, it stores a 15-minute link bound to `browser` (the binding cookie's value) and
    /// hands the link to the notifier after the answer is ready, in a detached task, so the
    /// answer's timing does not tell a known address from an unknown one. Never creates an
    /// account. `ret` is a same-origin path to return to after sign-in; anything else is dropped.
    ///
    /// # Errors
    /// [`MagicLinkFailure::Unavailable`] (provider off or no notifier: the same for every address)
    /// or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn request(
        &self,
        email: &str,
        ip: Option<IpAddr>,
        browser: &str,
        ret: Option<&str>,
    ) -> Result<(), MagicLinkFailure> {
        let notifier = self.available().await?;
        let email = email.trim().to_lowercase();
        if email.is_empty() || email.len() > EMAIL_MAX {
            return Ok(());
        }
        self.issue(notifier, Lookup::Email(&email), ip, browser, ret)
            .await
    }

    /// The step-up request (OS6g-5): like [`request`](Self::request), but for the person `user`
    /// themselves, at the address on file, never one the caller names. Shares the throttle keys
    /// (by address and by client address), the live-link cap, the expiry, the event and the
    /// detached delivery with `request`, and answers `Ok` for every outcome (an inactive or system
    /// person, a throttled call, an address that moved in between: nothing is sent).
    ///
    /// # Errors
    /// [`MagicLinkFailure::Unavailable`] (provider off or no notifier) or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn request_for_user(
        &self,
        user: UserId,
        ip: Option<IpAddr>,
        browser: &str,
        ret: Option<&str>,
    ) -> Result<(), MagicLinkFailure> {
        let notifier = self.available().await?;
        // The address is read before the transaction; the row is then locked by id and this exact
        // address, so an address that changed in between sends nothing.
        let Some(person) = self.identity.user(user).await? else {
            return Ok(());
        };
        if person.email.is_empty() || person.email.len() > EMAIL_MAX {
            return Ok(());
        }
        self.issue(
            notifier,
            Lookup::User {
                id: user,
                email: &person.email,
            },
            ip,
            browser,
            ret,
        )
        .await
    }

    /// The body of both requests. `Ok` for every well-formed call.
    async fn issue(
        &self,
        notifier: Arc<dyn MagicLinkNotifier>,
        lookup: Lookup<'_>,
        ip: Option<IpAddr>,
        browser: &str,
        ret: Option<&str>,
    ) -> Result<(), MagicLinkFailure> {
        let identity = self.identity;
        let email = lookup.email().trim().to_lowercase();
        let ret = ret
            .map(|raw| identity.return_path(Some(raw)))
            .filter(|path| path != "/");
        let cx = identity.system_cx();
        let now = cx.now();
        let throttle = identity.throttle();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        Self::hold_enabled(&mut tx).await?;
        // Both keys count before the address is looked up, so the database work is the same for a
        // known and an unknown address. Lock order: the method's lock (shared), the address
        // key, the client key, the person's row, then the links.
        let by_address = throttle.admit(&mut tx, &ThrottleKey::magic(&email)).await?;
        let by_client = match ip {
            Some(ip) => {
                throttle
                    .admit(&mut tx, &ThrottleKey::magic_ip(&ip.to_string()))
                    .await?
            }
            None => true,
        };
        let target: Option<TargetRow> = match lookup {
            Lookup::Email(_) => {
                query_as(
                    "SELECT id, email, status, is_system FROM identity.\"user\" \
                     WHERE email = $1 FOR NO KEY UPDATE",
                )
                .bind(&email)
                .fetch_optional(&mut *tx)
                .await?
            }
            Lookup::User { id, email: on_file } => {
                query_as(
                    "SELECT id, email, status, is_system FROM identity.\"user\" \
                     WHERE id = $1 AND email = $2 FOR NO KEY UPDATE",
                )
                .bind(id.as_uuid())
                .bind(on_file)
                .fetch_optional(&mut *tx)
                .await?
            }
        };
        let target = target.filter(|t| t.status == "active" && !t.is_system);
        let mut issued = None;
        if let Some(target) = target
            && by_address
            && by_client
        {
            let token = new_token()?;
            let id = Uuid::now_v7();
            let expires = plus(now, MAGIC_TTL_SECS);
            // Keep the newest four live links; the one inserted below makes five.
            query(
                "DELETE FROM identity.magic_link WHERE id IN ( \
                   SELECT id FROM identity.magic_link \
                   WHERE user_id = $1 AND used_at IS NULL AND expires_at > $2 \
                   ORDER BY created_at DESC, id DESC OFFSET $3)",
            )
            .bind(target.id)
            .bind(now)
            .bind(LIVE_MAX - 1)
            .execute(&mut *tx)
            .await?;
            query(
                "INSERT INTO identity.magic_link \
                 (id, user_id, token_hash, browser_hash, return_path, created_at, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id)
            .bind(target.id)
            .bind(sha256(token.as_bytes()).to_vec())
            .bind(sha256(browser.as_bytes()).to_vec())
            .bind(&ret)
            .bind(now)
            .bind(expires)
            .execute(&mut *tx)
            .await?;
            identity
                .sink()
                .record(
                    &mut tx,
                    IdentityEvent::MagicLinkRequested {
                        user_id: UserId::from_uuid(target.id),
                    },
                )
                .await?;
            issued = Some(MagicLinkNotice {
                link_id: id,
                to: target.email,
                link: identity.magic_link_url(&token),
                expires_at: expires,
            });
        }
        tx.commit().await?;
        if let Some(notice) = issued {
            tokio::spawn(async move {
                notifier.notify(&notice).await;
            });
        }
        Ok(())
    }

    /// Whether the live session `session` of `user` was signed in by email link (OS6g-5: the
    /// step-up page offers such a person the link again rather than sending them to Google).
    ///
    /// # Errors
    /// A database failure.
    pub(crate) async fn is_magic_link_session(
        &self,
        user: UserId,
        session: Uuid,
    ) -> Result<bool, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let method: Option<String> = query_scalar(
            "SELECT sign_in_method FROM identity.session \
             WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
        )
        .bind(session)
        .bind(user.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(method.as_deref() == Some(SignInMethod::MagicLink.as_str()))
    }

    /// Counts one failed confirmation against the client address and records `ThrottleEngaged`
    /// when it locks.
    async fn count_failure(&self, tx: &mut Tx, ip: Option<IpAddr>) -> Result<(), IdentityError> {
        let Some(ip) = ip else { return Ok(()) };
        let identity = self.identity;
        let state = identity
            .throttle()
            .record_failure(tx, &ThrottleKey::magic_ip(&ip.to_string()))
            .await?;
        if state.locked_until.is_some() {
            identity
                .sink()
                .record(
                    tx,
                    IdentityEvent::ThrottleEngaged {
                        failures: u32::try_from(state.failures).unwrap_or(0),
                        scope: "ip".to_owned(),
                    },
                )
                .await?;
        }
        Ok(())
    }

    /// The uniform failure, after counting it against the client address.
    async fn invalid(&self, ip: Option<IpAddr>) -> MagicLinkFailure {
        let result = async {
            let identity = self.identity;
            let cx = identity.system_cx();
            let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
            self.count_failure(&mut tx, ip).await?;
            tx.commit().await?;
            Ok::<(), IdentityError>(())
        }
        .await;
        match result {
            Ok(()) => MagicLinkFailure::Invalid,
            Err(e) => MagicLinkFailure::Error(e),
        }
    }

    /// Signs in with a link: the token must be well-formed, live and unused, its person active, and
    /// `browser` (the binding cookie's value) must be the one the link was requested with. One
    /// transaction locks the person and the link, marks the link used and starts the session
    /// (method `magic_link`, `auth_time` now, the presented session rotated), and clears the
    /// account's sign-in failure counter. A live link opened in another browser is refused with
    /// [`MagicLinkFailure::WrongBrowser`] and stays live.
    ///
    /// # Errors
    /// [`MagicLinkFailure`].
    #[tracing::instrument(skip_all)]
    pub async fn confirm(
        &self,
        token: &str,
        browser: Option<&str>,
        request: &SessionRequest<'_>,
    ) -> Result<MagicSignIn, MagicLinkFailure> {
        self.confirm_for(token, browser, request, None).await
    }

    /// [`confirm`](Self::confirm) for a caller that already holds a session of `only_user`
    /// (OS6g-5: a person whose onboarding is pending): after the link is read and locked, a link
    /// of anyone else is the uniform [`MagicLinkFailure::Invalid`], counted against the client
    /// address and left unconsumed. `None` is the plain confirm.
    ///
    /// # Errors
    /// [`MagicLinkFailure`].
    #[tracing::instrument(skip_all)]
    pub async fn confirm_for(
        &self,
        token: &str,
        browser: Option<&str>,
        request: &SessionRequest<'_>,
        only_user: Option<UserId>,
    ) -> Result<MagicSignIn, MagicLinkFailure> {
        self.available().await?;
        let identity = self.identity;
        let cx = identity.system_cx();
        let now = cx.now();

        if let Some(ip) = request.ip {
            let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
            let until = identity
                .throttle()
                .locked_until(&mut tx, &ThrottleKey::magic_ip(&ip.to_string()))
                .await?;
            tx.rollback().await?;
            if let Some(until) = until {
                return Err(MagicLinkFailure::Throttled {
                    retry_after_secs: seconds_until(now, until),
                });
            }
        }
        let Some(hash) = token_hash(token) else {
            return Err(self.invalid(request.ip).await);
        };

        // Read first, so the session tier is known before the transaction that writes.
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let found: Option<Uuid> = query_scalar(
            "SELECT user_id FROM identity.magic_link \
             WHERE token_hash = $1 AND used_at IS NULL AND expires_at > $2",
        )
        .bind(hash.to_vec())
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(user) = found else {
            return Err(self.invalid(request.ip).await);
        };
        let user_id = UserId::from_uuid(user);
        if only_user.is_some_and(|only| only != user_id) {
            return Err(self.invalid(request.ip).await);
        }
        let tier = match identity.session_tier(user_id).await {
            Ok(tier) => tier,
            Err(IdentityError::Unauthenticated) => return Err(self.invalid(request.ip).await),
            Err(e) => return Err(e.into()),
        };

        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        Self::hold_enabled(&mut tx).await?;
        // The lock order: the method's lock (shared), the person's row, then the link. Two confirmations of one link
        // serialize on the first lock, so the second finds it used.
        let person: Option<(String, bool, String)> = query_as(
            "SELECT status, is_system, email FROM identity.\"user\" WHERE id = $1 \
             FOR NO KEY UPDATE",
        )
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
        let email = match person {
            Some((status, false, email)) if status == "active" => email,
            _ => {
                tx.rollback().await?;
                return Err(self.invalid(request.ip).await);
            }
        };
        let link: Option<(Uuid, Vec<u8>, Option<String>)> = query_as(
            "SELECT id, browser_hash, return_path FROM identity.magic_link \
             WHERE token_hash = $1 AND user_id = $2 AND used_at IS NULL AND expires_at > $3 \
             FOR UPDATE",
        )
        .bind(hash.to_vec())
        .bind(user)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((link_id, stored_browser, return_path)) = link else {
            tx.rollback().await?;
            return Err(self.invalid(request.ip).await);
        };
        let same_browser = browser.is_some_and(|value| {
            bool::from(
                sha256(value.as_bytes())
                    .as_slice()
                    .ct_eq(stored_browser.as_slice()),
            )
        });
        if !same_browser {
            // Release the person and the link first, then record: the client key is never
            // waited for while the person's row is held (the request locks them the other way).
            tx.rollback().await?;
            let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
            identity
                .sink()
                .record(
                    &mut tx,
                    IdentityEvent::SignInFailed {
                        reason: "magic_wrong_browser".to_owned(),
                        email_sha256: hex(&sha256(email.as_bytes())),
                        ip_hash: request
                            .ip
                            .map(|ip| hex(&sha256(format!("ip:{ip}").as_bytes()))),
                    },
                )
                .await?;
            self.count_failure(&mut tx, request.ip).await?;
            tx.commit().await?;
            return Err(MagicLinkFailure::WrongBrowser);
        }
        // Single use: only the request that flips `used_at` goes on.
        let used =
            query("UPDATE identity.magic_link SET used_at = $2 WHERE id = $1 AND used_at IS NULL")
                .bind(link_id)
                .bind(now)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        if used != 1 {
            tx.rollback().await?;
            return Err(self.invalid(request.ip).await);
        }
        let started = identity
            .start_session_in(
                &mut tx,
                StartSession {
                    user_id,
                    method: SignInMethod::MagicLink,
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
                return Err(self.invalid(request.ip).await);
            }
            Err(e) => return Err(e.into()),
        };
        identity
            .throttle()
            .clear(&mut tx, &ThrottleKey::account(&email))
            .await?;
        tx.commit().await?;
        if let Some(user) = rotated {
            identity.evict_user(user);
        }
        Ok(MagicSignIn {
            session,
            user_id,
            return_path: return_path.unwrap_or_else(|| "/".to_owned()),
        })
    }
}

/// Deletes `user`'s links: erasure (ADR-0019). Returns how many went.
pub(crate) async fn delete_for_user(tx: &mut Tx, user: Uuid) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM identity.magic_link WHERE user_id = $1")
            .bind(user)
            .execute(&mut **tx)
            .await?
            .rows_affected(),
    )
}
