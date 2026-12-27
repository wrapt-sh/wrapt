//! Sessions (plan D8): cookies, lifetimes by tier, rotation, sign-out and the caller's own list.

use std::net::IpAddr;

use http::HeaderMap;
use serde::Serialize;
use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::authn::SessionInfo;
use crate::events::IdentityEvent;
use crate::model::SignInMethod;
use crate::secrets::{b64, b64_32, plus, random, sha256};
use crate::users::load_user;
use crate::{Identity, IdentityError, SCHEMA};

/// The longest user agent kept.
const USER_AGENT_MAX: usize = 512;
const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

/// The lifetimes of a session (ADR-0009): 12 hours in total for an admin or anyone holding a
/// data class, otherwise 7 days idle and 30 days in total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tier {
    pub idle: i64,
    pub absolute: i64,
}

impl Tier {
    /// The lifetimes of a person with no admin role and no data class: what a brand-new member
    /// or guest gets.
    pub const fn plain() -> Self {
        Self {
            idle: 7 * DAY,
            absolute: 30 * DAY,
        }
    }

    pub fn of(principal: &Principal) -> Self {
        if principal.role == Role::Admin || !principal.data_classes.is_empty() {
            Self {
                idle: 12 * HOUR,
                absolute: 12 * HOUR,
            }
        } else {
            Self {
                idle: 7 * DAY,
                absolute: 30 * DAY,
            }
        }
    }
}

/// The absolute and idle expiry a session really has: the stored ones, capped by the tier of the
/// user's current principal (used by resolution and by the session list alike).
pub(crate) fn effective_expiry(
    tier: Tier,
    created_at: Timestamp,
    last_seen_at: Timestamp,
    expires_at: Timestamp,
    idle_expires_at: Timestamp,
) -> (Timestamp, Timestamp) {
    (
        expires_at.min(plus(created_at, tier.absolute)),
        idle_expires_at.min(plus(last_seen_at, tier.idle)),
    )
}

/// What a new session needs.
#[derive(Debug, Clone, Copy)]
pub struct StartSession<'a> {
    /// Who signs in.
    pub user_id: UserId,
    /// How.
    pub method: SignInMethod,
    /// When the person last proved who they are (step-up); `None` when no verified source says.
    pub auth_time: Option<Timestamp>,
    /// The request's headers; a session whose cookie they carry is revoked (rotation).
    pub presented: Option<&'a HeaderMap>,
    /// The client address.
    pub ip: Option<IpAddr>,
    /// The `User-Agent` header (truncated to 512 characters).
    pub user_agent: Option<&'a str>,
    /// The registry provider an `oidc` session signed in through (OS6b), so a step-up returns to it.
    pub provider_id: Option<Uuid>,
}

impl<'a> StartSession<'a> {
    /// A sign-in of `user_id` by `method` with no request context.
    #[must_use]
    pub const fn new(user_id: UserId, method: SignInMethod) -> Self {
        Self {
            user_id,
            method,
            auth_time: None,
            presented: None,
            ip: None,
            user_agent: None,
            provider_id: None,
        }
    }
}

/// A started session: the cookie to set and what the SPA needs.
#[derive(Debug, Clone)]
pub struct NewSession {
    /// The `Set-Cookie` header value.
    pub set_cookie: String,
    /// `Set-Cookie` values that remove the pre-rename cookies of the same session, the Workplace
    /// generation first (ADR-0113, ADR-0124, removed in WR3), so a browser keeps one session cookie.
    pub clear_legacy_cookies: Vec<String>,
    /// The session's id, CSRF token and sign-in time.
    pub info: SessionInfo,
}

/// A session as `/me/sessions` lists it. No hashes, no secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionSummary {
    /// The session's id.
    pub id: Uuid,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last used.
    pub last_seen_at: Timestamp,
    /// The client address at sign-in.
    pub ip: Option<String>,
    /// The browser at sign-in.
    pub user_agent: Option<String>,
    /// How it was created.
    pub sign_in_method: SignInMethod,
    /// The name of the provider an `oidc` session signed in through (`Google` for the Google
    /// method); `None` for a password or development session (OS6g-2).
    pub provider_name: Option<String>,
    /// Whether this is the session of the request asking.
    pub current: bool,
}

use wrapt_core::auth::legacy_session_cookie_names;
pub use wrapt_core::auth::{DEV_HTTP_SESSION_COOKIE, SESSION_COOKIE};

/// The hash a session cookie value is stored under, if the value has the shape of a session id.
pub(crate) fn session_hash(value: &str) -> Option<[u8; 32]> {
    let raw = b64_32(value)?;
    Some(sha256(&raw))
}

impl Identity {
    fn secure_cookie(&self) -> bool {
        self.config().public_origin.scheme() == "https"
    }

    /// The session cookie's name: `__Host-wrapt_session` for an `https` origin,
    /// `wrapt_session` for the development `http://localhost` origin.
    #[must_use]
    pub fn session_cookie_name(&self) -> &'static str {
        if self.secure_cookie() {
            SESSION_COOKIE
        } else {
            DEV_HTTP_SESSION_COOKIE
        }
    }

    fn cookie(&self, value: &str, max_age: i64) -> String {
        let secure = if self.secure_cookie() { "; Secure" } else { "" };
        format!(
            "{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}",
            self.session_cookie_name()
        )
    }

    /// The same cookie under its pre-rename names (ADR-0113, ADR-0124, removed in WR3); only ever
    /// sent with `Max-Age=0`.
    fn legacy_cookies(&self, value: &str, max_age: i64) -> Vec<String> {
        let secure = if self.secure_cookie() { "; Secure" } else { "" };
        legacy_session_cookie_names(self.session_cookie_name())
            .iter()
            .map(|name| {
                format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")
            })
            .collect()
    }

    /// `Set-Cookie` values that remove the pre-rename session cookies (ADR-0113, ADR-0124, removed
    /// in WR3).
    #[must_use]
    pub fn clear_legacy_session_cookies(&self) -> Vec<String> {
        self.legacy_cookies("", 0)
    }

    /// A `Set-Cookie` value that removes the session cookie.
    #[must_use]
    pub fn clear_session_cookie(&self) -> String {
        self.cookie("", 0)
    }

    /// The value of the session cookie in `headers`, if one is present (valid or not). Empty values
    /// are skipped, exactly as the HTTP layer does, so both read the same session.
    pub(crate) fn session_cookie_value<'h>(&self, headers: &'h HeaderMap) -> Option<&'h str> {
        let find = |wanted: &str| {
            headers
                .get_all(http::header::COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(';'))
                .filter_map(|pair| pair.trim().split_once('='))
                .find_map(|(n, v)| (n == wanted && !v.is_empty()).then_some(v))
        };
        // The new name wins; the pre-rename names are read for one release (ADR-0113, ADR-0124,
        // removed in WR3).
        find(self.session_cookie_name()).or_else(|| {
            legacy_session_cookie_names(self.session_cookie_name())
                .iter()
                .find_map(|legacy| find(legacy))
        })
    }

    /// The hash of the session id in `headers`' cookie, if it has the shape of one.
    pub(crate) fn presented_session_hash(&self, headers: &HeaderMap) -> Option<[u8; 32]> {
        session_hash(self.session_cookie_value(headers)?)
    }

    /// Starts a session for an active user in one transaction: inserts the row with the lifetimes
    /// of the user's current tier, revokes the session the request presented (rotation, so an id
    /// seen before sign-in is never valid after it) and records the sign-in.
    ///
    /// # Errors
    /// [`IdentityError::Unauthenticated`] when the user does not exist, is not active or is the
    /// system user; a database failure.
    #[tracing::instrument(skip_all, fields(user_id = %start.user_id, method = start.method.as_str()))]
    pub async fn start_session(
        &self,
        start: StartSession<'_>,
    ) -> Result<NewSession, IdentityError> {
        let tier = self.session_tier(start.user_id).await?;
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let (session, rotated) = self.start_session_in(&mut tx, start, tier).await?;
        tx.commit().await?;
        if let Some(user) = rotated {
            self.evict_user(user);
        }
        Ok(session)
    }

    /// The lifetimes tier of `user`'s current principal. Resolving a principal needs its own
    /// connection, so a caller that holds a transaction open calls this before it begins one.
    ///
    /// # Errors
    /// [`IdentityError::Unauthenticated`] when the user does not exist, is not active or is the
    /// system user; a database failure.
    pub(crate) async fn session_tier(&self, user: UserId) -> Result<Tier, IdentityError> {
        let principal = self
            .principal_for(user, PrincipalKind::Session)
            .await?
            .ok_or(IdentityError::Unauthenticated)?;
        Ok(Tier::of(&principal))
    }

    /// [`start_session`](Self::start_session) inside the caller's transaction: the user must be
    /// active under a lock, the row is inserted with the lifetimes of `tier` (from
    /// [`session_tier`](Self::session_tier), read before the transaction began), the presented
    /// session is revoked and the sign-in recorded. The caller commits, so ticket consumption
    /// and the session commit together or not at all. Returns the session and the user whose
    /// cached principal the caller must evict after the commit, when a session was rotated.
    ///
    /// # Errors
    /// [`IdentityError::Unauthenticated`] when the user is not active or is the system user; a
    /// database failure or a sink failure (the caller then rolls back).
    pub(crate) async fn start_session_in(
        &self,
        tx: &mut Tx,
        start: StartSession<'_>,
        tier: Tier,
    ) -> Result<(NewSession, Option<UserId>), IdentityError> {
        let id_bytes = random::<32>()?;
        let csrf_secret = random::<32>()?;
        let id_hash = sha256(&id_bytes);
        let id = Uuid::now_v7();
        let now = self.system_cx().now();
        let expires_at = plus(now, tier.absolute);
        let idle_expires_at = plus(now, tier.idle);
        let agent: Option<String> = start
            .user_agent
            .map(|ua| ua.chars().take(USER_AGENT_MAX).collect());
        let ip = start.ip.map(|ip| ip.to_string());
        let presented = start
            .presented
            .and_then(|headers| self.presented_session_hash(headers));

        // The user must still be active when the row exists (a deactivation holds this lock).
        let user = load_user(tx, start.user_id, true)
            .await?
            .ok_or(IdentityError::Unauthenticated)?;
        if user.is_system || user.status != crate::model::UserStatus::Active {
            return Err(IdentityError::Unauthenticated);
        }
        let mut rotated = None;
        if let Some(hash) = presented {
            rotated = query!(
                r#"UPDATE identity.session SET revoked_at = $2, revoked_reason = 'rotated'
                   WHERE id_hash = $1 AND revoked_at IS NULL
                   RETURNING id, user_id"#,
                hash.as_slice(),
                now
            )
            .fetch_optional(&mut **tx)
            .await?;
        }
        sqlx::query(
            "INSERT INTO identity.session
                 (id, id_hash, user_id, created_at, last_seen_at, idle_expires_at, expires_at,
                  auth_time, csrf_secret, ip, user_agent, sign_in_method, provider_id)
             VALUES ($1, $2, $3, $4, $4, $5, $6, $7, $8, $9::text::inet, $10, $11, $12)",
        )
        .bind(id)
        .bind(id_hash.as_slice())
        .bind(start.user_id.as_uuid())
        .bind(now)
        .bind(idle_expires_at)
        .bind(expires_at)
        .bind(start.auth_time)
        .bind(csrf_secret.as_slice())
        .bind(ip)
        .bind(agent)
        .bind(start.method.as_str())
        .bind(start.provider_id)
        .execute(&mut **tx)
        .await?;
        if let Some(old) = &rotated {
            self.sink()
                .record(
                    tx,
                    IdentityEvent::SessionRevoked {
                        user_id: UserId::from_uuid(old.user_id),
                        session_id: old.id,
                        reason: "rotated".to_owned(),
                        by: start.user_id,
                    },
                )
                .await?;
        }
        self.sink()
            .record(
                tx,
                IdentityEvent::SignedIn {
                    user_id: start.user_id,
                    method: start.method,
                },
            )
            .await?;
        Ok((
            NewSession {
                set_cookie: self.cookie(&b64(&id_bytes), tier.absolute),
                clear_legacy_cookies: self.legacy_cookies("", 0),
                info: SessionInfo {
                    id,
                    csrf_token: b64(&csrf_secret),
                    auth_time: start.auth_time,
                },
            },
            rotated.map(|old| UserId::from_uuid(old.user_id)),
        ))
    }

    /// Ends the session the request presented, if it names one, and returns the `Set-Cookie`
    /// value that clears the cookie. Signing out without a live session is not an error.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn sign_out(&self, headers: &HeaderMap) -> Result<String, IdentityError> {
        let clear = self.clear_session_cookie();
        let Some(hash) = self.presented_session_hash(headers) else {
            return Ok(clear);
        };
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let ended = query!(
            r#"UPDATE identity.session SET revoked_at = $2, revoked_reason = 'signed_out'
               WHERE id_hash = $1 AND revoked_at IS NULL
               RETURNING id, user_id"#,
            hash.as_slice(),
            cx.now()
        )
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(row) = &ended {
            self.sink()
                .record(
                    &mut tx,
                    IdentityEvent::SignedOut {
                        user_id: UserId::from_uuid(row.user_id),
                        session_id: row.id,
                    },
                )
                .await?;
        }
        tx.commit().await?;
        if let Some(row) = ended {
            self.evict_user(UserId::from_uuid(row.user_id));
        }
        Ok(clear)
    }

    /// The caller's own sessions.
    #[must_use]
    pub fn sessions(&self) -> Sessions<'_> {
        Sessions { identity: self }
    }
}

/// The session service functions.
#[derive(Debug, Clone, Copy)]
pub struct Sessions<'a> {
    identity: &'a Identity,
}

struct SummaryRow {
    id: Uuid,
    created_at: Timestamp,
    last_seen_at: Timestamp,
    ip: Option<String>,
    user_agent: Option<String>,
    sign_in_method: String,
    expires_at: Timestamp,
    idle_expires_at: Timestamp,
    provider_name: Option<String>,
}

/// Session management belongs to a browser session; a token, whatever its scopes, is refused.
fn require_session(cx: &Ctx) -> Result<(), IdentityError> {
    if cx.principal().kind == PrincipalKind::Session {
        Ok(())
    } else {
        Err(IdentityError::Forbidden(
            "sessions are managed from a browser session",
        ))
    }
}

impl Sessions<'_> {
    /// The caller's live sessions, newest first. `current` is the session of the request asking
    /// (the one `authenticate` resolved), which is marked.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] for a principal that is not a browser session, or a
    /// database failure.
    #[tracing::instrument(skip_all)]
    pub async fn list_mine(
        &self,
        cx: &Ctx,
        current: Option<&SessionInfo>,
    ) -> Result<Vec<SessionSummary>, IdentityError> {
        require_session(cx)?;
        let identity = self.identity;
        let now = cx.now();
        let me = cx.principal().user_id;
        // Resolution applies the tier of the user's current principal; the list does the same.
        let Some(principal) = identity.principal_for(me, PrincipalKind::Session).await? else {
            return Ok(Vec::new());
        };
        let tier = Tier::of(&principal);
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let rows = query_as!(
            SummaryRow,
            r#"SELECT s.id, s.created_at, s.last_seen_at, host(s.ip) AS ip, s.user_agent,
                      s.sign_in_method, s.expires_at, s.idle_expires_at,
                      CASE WHEN s.sign_in_method = 'google' THEN 'Google'
                           ELSE p.display_name END AS "provider_name?"
               FROM identity.session s
               LEFT JOIN identity.auth_provider p ON p.id = s.provider_id
               WHERE s.user_id = $1 AND s.revoked_at IS NULL AND s.expires_at > $2
                 AND s.idle_expires_at > $2
               ORDER BY s.created_at DESC, s.id"#,
            cx.principal().user_id.as_uuid(),
            now
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .filter(|r| {
                let (absolute, idle) = effective_expiry(
                    tier,
                    r.created_at,
                    r.last_seen_at,
                    r.expires_at,
                    r.idle_expires_at,
                );
                now < absolute && now < idle
            })
            .map(|r| {
                Ok(SessionSummary {
                    current: current.is_some_and(|c| c.id == r.id),
                    id: r.id,
                    created_at: r.created_at,
                    last_seen_at: r.last_seen_at,
                    ip: r.ip,
                    user_agent: r.user_agent,
                    sign_in_method: SignInMethod::from_stored(&r.sign_in_method).ok_or(
                        IdentityError::Internal("unknown sign-in method in the database"),
                    )?,
                    provider_name: r.provider_name,
                })
            })
            .collect()
    }

    /// Revokes one of the caller's own sessions. Revoking a revoked session is a no-op; another
    /// user's session is `not_found`.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] for a principal that is not a browser session,
    /// [`IdentityError::NotFound`] or a database failure.
    #[tracing::instrument(skip_all, fields(session_id = %session_id))]
    pub async fn revoke_mine(&self, cx: &Ctx, session_id: Uuid) -> Result<(), IdentityError> {
        require_session(cx)?;
        let identity = self.identity;
        let me = cx.principal().user_id;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let revoked = query_scalar!(
            r#"UPDATE identity.session SET revoked_at = $3, revoked_reason = 'revoked'
               WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL
               RETURNING id"#,
            session_id,
            me.as_uuid(),
            cx.now()
        )
        .fetch_optional(&mut *tx)
        .await?;
        if revoked.is_none() {
            let exists = query_scalar!(
                r#"SELECT EXISTS (SELECT 1 FROM identity.session WHERE id = $1 AND user_id = $2) AS "exists!""#,
                session_id,
                me.as_uuid()
            )
            .fetch_one(&mut *tx)
            .await?;
            tx.rollback().await?;
            return if exists {
                Ok(())
            } else {
                Err(IdentityError::NotFound)
            };
        }
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::SessionRevoked {
                    user_id: me,
                    session_id,
                    reason: "revoked".to_owned(),
                    by: me,
                },
            )
            .await?;
        tx.commit().await?;
        identity.evict_user(me);
        Ok(())
    }

    /// Revokes every live browser session of every person and returns how many (OV4f plan D6
    /// step 9: a moved copy starts with nobody signed in; personal access tokens stay valid).
    /// The system principal only.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] for any other principal; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn revoke_all(&self, cx: &Ctx, reason: &str) -> Result<u64, IdentityError> {
        if !cx.principal().is_system() {
            return Err(IdentityError::Forbidden(
                "only the system revokes every session",
            ));
        }
        let identity = self.identity;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let rows: Vec<(Uuid, Uuid)> = query_as(
            "UPDATE identity.session SET revoked_at = $1, revoked_reason = $2 \
             WHERE revoked_at IS NULL RETURNING id, user_id",
        )
        .bind(cx.now())
        .bind(reason)
        .fetch_all(&mut *tx)
        .await?;
        for (session_id, user) in &rows {
            identity
                .sink()
                .record(
                    &mut tx,
                    IdentityEvent::SessionRevoked {
                        user_id: UserId::from_uuid(*user),
                        session_id: *session_id,
                        reason: reason.to_owned(),
                        by: cx.principal().user_id,
                    },
                )
                .await?;
        }
        tx.commit().await?;
        for (_, user) in &rows {
            identity.evict_user(UserId::from_uuid(*user));
        }
        Ok(u64::try_from(rows.len()).unwrap_or(u64::MAX))
    }

    /// Revokes every live session of `user` and returns how many. The caller must be that user
    /// or an admin with a recent sign-in (step-up).
    ///
    /// # Errors
    /// [`IdentityError::Authz`] for anyone else, or for an admin without step-up; a database failure.
    #[tracing::instrument(skip_all, fields(user_id = %user))]
    pub async fn revoke_all_for_user(
        &self,
        cx: &Ctx,
        user: UserId,
        reason: &str,
    ) -> Result<u64, IdentityError> {
        let identity = self.identity;
        if cx.principal().user_id != user {
            require_admin(cx.principal())?;
            require_step_up(cx.principal(), cx.now())?;
        }
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let ids = query_scalar!(
            r#"UPDATE identity.session SET revoked_at = $2, revoked_reason = $3
               WHERE user_id = $1 AND revoked_at IS NULL
               RETURNING id"#,
            user.as_uuid(),
            cx.now(),
            reason
        )
        .fetch_all(&mut *tx)
        .await?;
        for session_id in &ids {
            identity
                .sink()
                .record(
                    &mut tx,
                    IdentityEvent::SessionRevoked {
                        user_id: user,
                        session_id: *session_id,
                        reason: reason.to_owned(),
                        by: cx.principal().user_id,
                    },
                )
                .await?;
        }
        tx.commit().await?;
        identity.evict_user(user);
        Ok(u64::try_from(ids.len()).unwrap_or(u64::MAX))
    }
}
