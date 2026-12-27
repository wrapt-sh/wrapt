//! What the realtime socket and the collaboration socket share (WK2a plan D9, D24): the upgrade
//! checks and credential extraction ([`credentials`], [`origin_allowed`], [`session_cookie`],
//! [`authorization`]), the authentication lifecycle of an open socket ([`AuthSession`]: ADR-0005's
//! re-authentication every `reauth_interval`, close `1013` when the last success is older than
//! `max_auth_age`, close `4401` when the credential is no longer valid) and the nudge from the
//! server's identity hook that asks the sockets of one user to re-check at once ([`RecheckBus`]).
//!
//! The close codes are [`CloseCode`]; the timings and their validation against the 60 s
//! revocation bound are [`Timings`] and [`RealtimeConfig::validate`](crate::RealtimeConfig::validate).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::http::header::{AUTHORIZATION, COOKIE, ORIGIN};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use tokio::sync::broadcast;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at, timeout_at};
use uuid::Uuid;
use wrapt_core::auth::{
    AuthError, Authenticated, Authenticator, Authorization, Credentials, Listener,
};

use crate::config::{RealtimeConfig, Timings};
use crate::protocol::CloseCode;

/// The session cookie value in the `Cookie` headers (the first pair of that name that is not
/// empty), else the same for the pre-rename twins of the name (ADR-0113, ADR-0124, removed in WR3).
#[must_use]
pub fn session_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let find = |wanted: &str| {
        headers
            .get_all(COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(n, value)| *n == wanted && !value.is_empty())
            .map(|(_, value)| value.to_owned())
    };
    find(name).or_else(|| {
        wrapt_core::auth::legacy_session_cookie_names(name)
            .iter()
            .find_map(|legacy| find(legacy))
    })
}

/// `Authorization: Bearer <token>` as `Bearer`; any other scheme, a malformed value or several
/// headers as `Other` (precedence is the authenticator's, ADR-0009).
#[must_use]
pub fn authorization(headers: &HeaderMap) -> Option<Authorization> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return Some(Authorization::Other);
    }
    Some(
        first
            .to_str()
            .map_or(Authorization::Other, Authorization::parse),
    )
}

/// With a cookie the `Origin` is required; any `Origin` present must be the app's (ADR-0018).
#[must_use]
pub fn origin_allowed(headers: &HeaderMap, has_cookie: bool, app_origin: &str) -> bool {
    let mut origins = headers.get_all(ORIGIN).iter();
    match (origins.next(), origins.next()) {
        (None, _) => !has_cookie,
        (Some(origin), None) => origin
            .to_str()
            .is_ok_and(|o| o.eq_ignore_ascii_case(app_origin)),
        (Some(_), Some(_)) => false,
    }
}

/// The `Origin` check and the credential extraction of a WebSocket upgrade request, exactly as
/// `/api/v1/ws` does them.
///
/// # Errors
/// `403 Forbidden` when the `Origin` is not allowed.
pub fn credentials(parts: &Parts, config: &RealtimeConfig) -> Result<Credentials, StatusCode> {
    let session = session_cookie(&parts.headers, &config.session_cookie);
    if !origin_allowed(&parts.headers, session.is_some(), &config.app_origin) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Credentials {
        listener: Listener::Public,
        sandbox: None,
        session,
        authorization: authorization(&parts.headers),
        client_ip: parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip()),
    })
}

/// Why an authenticated socket must end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthEnd {
    /// The credential is no longer valid: close `4401`, the client signs in again.
    Revoked,
    /// The last successful check is too old or the authenticator is unavailable: close `1013`,
    /// the client reconnects with backoff.
    Expired,
}

impl AuthEnd {
    /// The WebSocket close code of this end.
    #[must_use]
    pub const fn close_code(self) -> CloseCode {
        match self {
            Self::Revoked => CloseCode::AuthEnded,
            Self::Expired => CloseCode::TryAgainLater,
        }
    }
}

/// The result of a successful [`AuthSession::recheck`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recheck {
    /// The credential is valid and its access fingerprint is the same.
    Unchanged,
    /// The credential is valid and what it may read or do changed; [`AuthSession::current`] is
    /// the new caller.
    Changed,
    /// The authenticator was unavailable. The session stays, until `max_auth_age` after the last
    /// success ends it.
    Unavailable,
}

/// The authentication lifecycle of one open socket (ADR-0005 as built, plan D9).
///
/// It remembers the credentials the socket was opened with and the time of the last success.
/// The owner calls [`recheck`](Self::recheck) every [`reauth_interval`](Self::reauth_interval)
/// (see [`ticker`](Self::ticker)) and when it is nudged, and ends the socket with
/// [`AuthEnd::close_code`] when `recheck` fails or [`deadline`](Self::deadline) passes.
pub struct AuthSession {
    authenticator: Arc<dyn Authenticator>,
    credentials: Credentials,
    reauth_interval: Duration,
    max_auth_age: Duration,
    current: Authenticated,
    last_ok: Instant,
}

impl std::fmt::Debug for AuthSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthSession").finish_non_exhaustive()
    }
}

impl AuthSession {
    /// Authenticates `credentials` once. The caller has checked the `Origin` and upgraded.
    ///
    /// # Errors
    /// [`AuthEnd::Revoked`] when the credentials are not valid, [`AuthEnd::Expired`] when the
    /// authenticator is unavailable.
    pub async fn start(
        authenticator: Arc<dyn Authenticator>,
        credentials: Credentials,
        timings: &Timings,
    ) -> Result<Self, AuthEnd> {
        let current = match authenticator.authenticate(&credentials).await {
            Ok(current) => current,
            Err(AuthError::Unauthenticated) => return Err(AuthEnd::Revoked),
            Err(AuthError::Unavailable) => return Err(AuthEnd::Expired),
        };
        Ok(Self {
            authenticator,
            credentials,
            reauth_interval: timings.reauth_interval,
            max_auth_age: timings.max_auth_age,
            current,
            last_ok: Instant::now(),
        })
    }

    /// The caller as of the last successful check.
    #[must_use]
    pub fn current(&self) -> &Authenticated {
        &self.current
    }

    /// When the last successful check happened.
    #[must_use]
    pub fn last_ok(&self) -> Instant {
        self.last_ok
    }

    /// The instant after which the session is [`AuthEnd::Expired`] whatever the authenticator
    /// says: `max_auth_age` after the last success.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        self.last_ok + self.max_auth_age
    }

    /// How often the owner re-checks.
    #[must_use]
    pub fn reauth_interval(&self) -> Duration {
        self.reauth_interval
    }

    /// A ticker that fires every `reauth_interval`, first one interval from now; missed ticks
    /// are delayed, not bursts.
    #[must_use]
    pub fn ticker(&self) -> Interval {
        let mut ticker = interval_at(Instant::now() + self.reauth_interval, self.reauth_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticker
    }

    /// Authenticates again with the original credentials, bounded by the age deadline.
    ///
    /// # Errors
    /// [`AuthEnd::Revoked`] when the credential is no longer valid; [`AuthEnd::Expired`] when
    /// the answer did not arrive before `max_auth_age` after the last success.
    pub async fn recheck(&mut self) -> Result<Recheck, AuthEnd> {
        let authenticator = Arc::clone(&self.authenticator);
        let answer = timeout_at(
            self.deadline(),
            authenticator.authenticate(&self.credentials),
        )
        .await
        .map_err(|_| AuthEnd::Expired)?;
        match answer {
            Err(AuthError::Unauthenticated) => Err(AuthEnd::Revoked),
            Err(AuthError::Unavailable) => {
                if Instant::now() >= self.deadline() {
                    Err(AuthEnd::Expired)
                } else {
                    Ok(Recheck::Unavailable)
                }
            }
            Ok(fresh) => {
                self.last_ok = Instant::now();
                let changed = fresh.access_fingerprint != self.current.access_fingerprint;
                self.current = fresh;
                Ok(if changed {
                    Recheck::Changed
                } else {
                    Recheck::Unchanged
                })
            }
        }
    }
}

/// Whose sockets should re-check now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecheckTarget {
    /// The sockets of this user.
    User(Uuid),
    /// Every socket (a group or the agent epoch changed).
    All,
}

/// A broadcast the server's identity hook sends when an `identity.*` item for a user arrives, so
/// that sockets authenticated as that user re-check at once instead of at the next tick. A
/// notification only makes the check faster; the tick bounds staleness without it.
#[derive(Debug, Clone)]
pub struct RecheckBus {
    sender: broadcast::Sender<RecheckTarget>,
}

impl Default for RecheckBus {
    fn default() -> Self {
        Self::new()
    }
}

impl RecheckBus {
    /// A bus with no subscribers.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sender: broadcast::channel(256).0,
        }
    }

    /// Asks the sockets of `target` to re-check. Nobody listening is fine.
    pub fn notify(&self, target: RecheckTarget) {
        let _ = self.sender.send(target);
    }

    /// Asks for the canonical subject text of an identity item (`user:<id>`; anything else is
    /// everyone).
    pub fn notify_subject(&self, subject: &str) {
        let target = subject
            .strip_prefix("user:")
            .and_then(|id| Uuid::parse_str(id).ok())
            .map_or(RecheckTarget::All, RecheckTarget::User);
        self.notify(target);
    }

    /// A receiver of the requests made from now on. A receiver that lags has missed requests and
    /// must treat that as [`RecheckTarget::All`].
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<RecheckTarget> {
        self.sender.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::http::HeaderValue;
    use wrapt_core::auth::{AuthFuture, Authenticated};
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{Principal, PrincipalKind, Role};

    use super::*;

    enum Answer {
        Ok(&'static str),
        Revoked,
        Unavailable,
    }

    struct Fake(Mutex<Answer>);

    impl Fake {
        fn set(&self, answer: Answer) {
            *self.0.lock().unwrap() = answer;
        }
    }

    impl Authenticator for Fake {
        fn authenticate<'a>(&'a self, _credentials: &'a Credentials) -> AuthFuture<'a> {
            Box::pin(async move {
                match &*self.0.lock().unwrap() {
                    Answer::Ok(fingerprint) => Ok(Authenticated {
                        principal: Arc::new(Principal::new(
                            UserId::new(),
                            Role::Member,
                            PrincipalKind::Session,
                        )),
                        credential_id: Uuid::nil(),
                        access_fingerprint: (*fingerprint).to_owned(),
                        csrf_token: None,
                    }),
                    Answer::Revoked => Err(AuthError::Unauthenticated),
                    Answer::Unavailable => Err(AuthError::Unavailable),
                }
            })
        }
    }

    fn credentials_of_test() -> Credentials {
        Credentials {
            listener: Listener::Public,
            sandbox: None,
            session: Some("s1".to_owned()),
            authorization: None,
            client_ip: None,
        }
    }

    async fn session(fake: &Arc<Fake>) -> AuthSession {
        let authenticator: Arc<dyn Authenticator> = fake.clone();
        AuthSession::start(authenticator, credentials_of_test(), &Timings::default())
            .await
            .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn start_maps_failures_to_ends() {
        let fake = Arc::new(Fake(Mutex::new(Answer::Revoked)));
        let a: Arc<dyn Authenticator> = fake.clone();
        let revoked = AuthSession::start(a.clone(), credentials_of_test(), &Timings::default())
            .await
            .unwrap_err();
        assert_eq!(revoked.close_code().code(), 4401);
        fake.set(Answer::Unavailable);
        let expired = AuthSession::start(a, credentials_of_test(), &Timings::default())
            .await
            .unwrap_err();
        assert_eq!(expired.close_code().code(), 1013);
    }

    #[tokio::test(start_paused = true)]
    async fn recheck_reports_changes_and_revocation() {
        let fake = Arc::new(Fake(Mutex::new(Answer::Ok("a"))));
        let mut s = session(&fake).await;
        assert_eq!(s.recheck().await, Ok(Recheck::Unchanged));
        fake.set(Answer::Ok("b"));
        assert_eq!(s.recheck().await, Ok(Recheck::Changed));
        assert_eq!(s.current().access_fingerprint, "b");
        fake.set(Answer::Revoked);
        assert_eq!(s.recheck().await, Err(AuthEnd::Revoked));
    }

    #[tokio::test(start_paused = true)]
    async fn an_unavailable_authenticator_expires_the_session_after_max_auth_age() {
        let fake = Arc::new(Fake(Mutex::new(Answer::Ok("a"))));
        let mut s = session(&fake).await;
        let started = Instant::now();
        fake.set(Answer::Unavailable);
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(s.recheck().await, Ok(Recheck::Unavailable));
        assert_eq!(s.deadline(), started + Duration::from_secs(25));
        tokio::time::advance(Duration::from_secs(15)).await;
        assert_eq!(s.recheck().await, Err(AuthEnd::Expired));
        // A success moves the deadline.
        let fake = Arc::new(Fake(Mutex::new(Answer::Ok("a"))));
        let mut s = session(&fake).await;
        tokio::time::advance(Duration::from_secs(20)).await;
        assert_eq!(s.recheck().await, Ok(Recheck::Unchanged));
        assert_eq!(s.deadline(), Instant::now() + Duration::from_secs(25));
    }

    #[test]
    fn the_bus_maps_subjects_to_targets() {
        let bus = RecheckBus::new();
        let mut rx = bus.subscribe();
        let id = Uuid::now_v7();
        bus.notify_subject(&format!("user:{id}"));
        bus.notify_subject("group:1");
        assert_eq!(rx.try_recv().unwrap(), RecheckTarget::User(id));
        assert_eq!(rx.try_recv().unwrap(), RecheckTarget::All);
    }

    #[test]
    fn upgrade_credentials_need_an_allowed_origin() {
        let config = RealtimeConfig::default();
        let request = |origin: Option<&str>| {
            let mut builder = axum::http::Request::builder().header("cookie", "wrapt_session=s1");
            if let Some(origin) = origin {
                builder = builder.header("origin", HeaderValue::from_str(origin).unwrap());
            }
            builder.body(()).unwrap().into_parts().0
        };
        assert_eq!(
            credentials(&request(None), &config).unwrap_err(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            credentials(&request(Some("https://evil.example")), &config).unwrap_err(),
            StatusCode::FORBIDDEN
        );
        let ok = credentials(&request(Some(&config.app_origin)), &config).unwrap();
        assert_eq!(ok.session.as_deref(), Some("s1"));
    }
}
