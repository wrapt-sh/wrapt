//! The authentication extension point between the HTTP layer and identity (ADR-0004, ADR-0009).
//!
//! The [`Authenticator`] trait lives in core so that `wrapt-identity` (platform layer 5) can
//! implement it and `wrapt-http` (layer 7) can call it: ADR-0002's layering lets a higher layer
//! depend on a lower one, never the reverse. Everything here is plain data and a boxed future;
//! the crate still does no IO.
//!
//! The HTTP layer only *extracts* [`Credentials`] from a request without judging them. The
//! implementation applies ADR-0009's rules: the credential precedence (on the public listener a
//! session cookie wins and the `Authorization` header is then ignored; otherwise a bearer token;
//! [`Authorization::Other`] alone is unauthenticated) and the listener rules.
//!
//! Secrets never reach logs: the `Debug` impls of the types that carry a session id, a bearer
//! token, a CSRF token or an access fingerprint redact them.

use std::fmt;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;

use std::sync::Arc;

use uuid::Uuid;

use crate::actor::{Actor, AgentInfo, AgentKind};
use crate::error::{ErrorCode, HasErrorCode};
use crate::principal::{Principal, PrincipalKind};

/// The name of the session cookie (`__Host-` prefixed: secure, path `/`, no domain).
pub const SESSION_COOKIE: &str = "__Host-wrapt_session";

/// The name of the development `http://localhost` session cookie, where browsers do not accept
/// `__Host-` cookies reliably.
pub const DEV_HTTP_SESSION_COOKIE: &str = "wrapt_session";

/// The session cookie's name before the Wrapt rename (ADR-0124). Read for one release (removed in
/// WR3): a browser that signed in before the upgrade stays signed in.
pub const LEGACY_WORKPLACE_SESSION_COOKIE: &str = "__Host-workplace_session"; // legacy (ADR-0124): removed in WR3

/// The development `http://localhost` twin of [`LEGACY_WORKPLACE_SESSION_COOKIE`].
pub const LEGACY_WORKPLACE_DEV_HTTP_SESSION_COOKIE: &str = "workplace_session"; // legacy (ADR-0124): removed in WR3

/// The session cookie's name before the Workplace rename (ADR-0113). Read for one release (removed
/// in WR3).
pub const LEGACY_SESSION_COOKIE: &str = "__Host-harness_session";

/// The old name of the development `http://localhost` session cookie (see [`LEGACY_SESSION_COOKIE`]).
pub const LEGACY_DEV_HTTP_SESSION_COOKIE: &str = "harness_session";

const LEGACY_SECURE_NAMES: [&str; 2] = [LEGACY_WORKPLACE_SESSION_COOKIE, LEGACY_SESSION_COOKIE];
const LEGACY_DEV_NAMES: [&str; 2] = [
    LEGACY_WORKPLACE_DEV_HTTP_SESSION_COOKIE,
    LEGACY_DEV_HTTP_SESSION_COOKIE,
];

/// The pre-rename twins of a session cookie name, newest generation first (ADR-0113, ADR-0124,
/// removed in WR3). Empty for any other name.
#[must_use]
pub fn legacy_session_cookie_names(name: &str) -> &'static [&'static str] {
    match name {
        SESSION_COOKIE => &LEGACY_SECURE_NAMES,
        DEV_HTTP_SESSION_COOKIE => &LEGACY_DEV_NAMES,
        // A caller that still configures an older name reads the generations before it.
        LEGACY_WORKPLACE_SESSION_COOKIE => &LEGACY_SECURE_NAMES[1..],
        LEGACY_WORKPLACE_DEV_HTTP_SESSION_COOKIE => &LEGACY_DEV_NAMES[1..],
        _ => &[],
    }
}

/// Which listener a request arrived on (ADR-0009).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Listener {
    /// The public listener (browsers, CLI, integrations).
    Public,
    /// The sandbox listener, reachable only from agent sandboxes.
    Sandbox,
}

/// The `Authorization` header as extracted by the HTTP layer.
#[derive(Clone, PartialEq, Eq)]
pub enum Authorization {
    /// `Authorization: Bearer <token>`.
    Bearer(String),
    /// Any other scheme, or a malformed value.
    Other,
}

impl Authorization {
    /// Classifies one `Authorization` header value: `Bearer <token>` (the scheme is
    /// case-insensitive, surrounding whitespace is ignored) with a non-empty token without inner
    /// whitespace is [`Self::Bearer`]; everything else, including an empty value, is
    /// [`Self::Other`].
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let value = value.trim();
        match value.split_once(char::is_whitespace) {
            Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => {
                let token = token.trim();
                if token.is_empty() || token.contains(char::is_whitespace) {
                    Self::Other
                } else {
                    Self::Bearer(token.to_owned())
                }
            }
            _ => Self::Other,
        }
    }
}

impl fmt::Debug for Authorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bearer(_) => f.debug_tuple("Bearer").field(&REDACTED).finish(),
            Self::Other => f.write_str("Other"),
        }
    }
}

/// Stands in for a secret in `Debug` output.
struct Redacted;

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

const REDACTED: Redacted = Redacted;

/// What the HTTP layer extracted from a request, unjudged.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    /// The listener the request arrived on.
    pub listener: Listener,
    /// The `__Host-workplace_session` cookie value.
    pub session: Option<String>,
    /// The `Authorization` header.
    pub authorization: Option<Authorization>,
    /// The client address, when the server knows it.
    pub client_ip: Option<IpAddr>,
    /// The sandbox the request came from (`X-Wrapt-Sandbox`, set by the egress proxy). Only the
    /// sandbox listener fills it. Not a secret.
    pub sandbox: Option<String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("listener", &self.listener)
            .field("session", &self.session.as_ref().map(|_| REDACTED))
            .field("authorization", &self.authorization)
            .field("client_ip", &self.client_ip)
            .field("sandbox", &self.sandbox)
            .finish()
    }
}

/// An authenticated caller: the resolved [`Principal`] plus what only the credential knows.
///
/// The actor, the rate-limit subject and the credential kind are derived from the principal
/// ([`Authenticated::actor`], [`Authenticated::subject`], `principal.kind`), never stored twice.
#[derive(Clone, PartialEq, Eq)]
pub struct Authenticated {
    /// The resolved caller (ADR-0009); `principal.kind` says how it authenticated.
    pub principal: Arc<Principal>,
    /// The credential that scopes idempotency keys: the session, token or agent grant.
    pub credential_id: Uuid,
    /// Opaque; changes whenever what the credential may read or do changes.
    pub access_fingerprint: String,
    /// The session's CSRF token, for cookie sessions only.
    pub csrf_token: Option<String>,
}

impl Authenticated {
    /// The actor a `Ctx` is built from, derived from the principal.
    ///
    /// By credential kind:
    /// - an `Agent` principal that carries its [`AgentScope`](crate::principal::AgentScope)
    ///   becomes `Actor::Agent` (thread or loop run by the reference's prefix, `TH-` is a
    ///   thread; provider `unknown`); without a scope it is a plain user actor;
    /// - a `ServiceAccount` becomes `Actor::Integration` named `service_account`;
    /// - `System` becomes `Actor::System` named `http` (unreachable over HTTP);
    /// - `Session`, `Pat` and `Ticket` are `Actor::User`.
    ///
    /// Every actor names the principal's user, as `Ctx` requires.
    #[must_use]
    pub fn actor(&self) -> Actor {
        let p = &self.principal;
        let user_id = p.user_id;
        match (p.kind, &p.agent) {
            (PrincipalKind::Agent, Some(scope)) => Actor::Agent {
                user_id,
                agent: AgentInfo {
                    kind: AgentKind::of_subject(&scope.subject),
                    reference: scope.subject.clone(),
                    grant_id: scope.grant_id,
                    provider: "unknown".to_owned(),
                },
            },
            (PrincipalKind::ServiceAccount, _) => Actor::Integration {
                user_id,
                integration: p
                    .plugin_id
                    .as_ref()
                    .map_or_else(|| "service_account".to_owned(), |id| format!("plugin:{id}")),
            },
            (PrincipalKind::System, _) => Actor::System {
                user_id,
                component: "http".to_owned(),
            },
            _ => Actor::User { user_id },
        }
    }

    /// The principal rate limits count: the user, or for an agent the agent grant
    /// ([`Self::credential_id`]), so that each grant has its own budget (ADR-0004).
    #[must_use]
    pub fn subject(&self) -> Uuid {
        if self.principal.kind == PrincipalKind::Agent {
            self.credential_id
        } else {
            self.principal.user_id.as_uuid()
        }
    }
}

impl fmt::Debug for Authenticated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Authenticated")
            .field("principal", &self.principal)
            .field("credential_id", &self.credential_id)
            .field("access_fingerprint", &REDACTED)
            .field("csrf_token", &self.csrf_token.as_ref().map(|_| REDACTED))
            .finish()
    }
}

/// Why authentication did not produce a caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// The credentials are missing, invalid, expired or revoked.
    #[error("authentication is required")]
    Unauthenticated,
    /// The credential store could not be reached.
    #[error("authentication is temporarily unavailable")]
    Unavailable,
}

impl HasErrorCode for AuthError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Unauthenticated => ErrorCode::Unauthenticated,
            Self::Unavailable => ErrorCode::ServiceUnavailable,
        }
    }
}

/// The future an [`Authenticator`] returns.
pub type AuthFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Authenticated, AuthError>> + Send + 'a>>;

/// Turns extracted credentials into an authenticated caller. Implemented by `wrapt-identity`.
pub trait Authenticator: Send + Sync + 'static {
    /// Authenticates one request.
    ///
    /// # Errors
    /// [`AuthError::Unauthenticated`] for credentials that do not authenticate,
    /// [`AuthError::Unavailable`] when the credential store cannot answer.
    fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a>;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::id::{GrantId, UserId};
    use crate::principal::{AgentScope, Role};
    use crate::refs::Ref;

    const SESSION: &str = "sess-FICTIONAL-7f3a9c";
    const BEARER: &str = "hpat_FICTIONAL_b41d77";
    const CSRF: &str = "csrf-FICTIONAL-5e02aa";
    const FINGERPRINT: &str = "fp-FICTIONAL-c9d1e3";

    fn credentials() -> Credentials {
        Credentials {
            listener: Listener::Public,
            session: Some(SESSION.to_owned()),
            authorization: Some(Authorization::Bearer(BEARER.to_owned())),
            client_ip: Some("192.0.2.7".parse().unwrap()),
            sandbox: Some("sb-fictional-1".to_owned()),
        }
    }

    fn principal(kind: PrincipalKind) -> Principal {
        Principal::new(UserId::new(), Role::Member, kind)
    }

    fn of(principal: Principal) -> Authenticated {
        Authenticated {
            principal: Arc::new(principal),
            credential_id: Uuid::now_v7(),
            access_fingerprint: FINGERPRINT.to_owned(),
            csrf_token: None,
        }
    }

    fn authenticated() -> Authenticated {
        Authenticated {
            principal: Arc::new(principal(PrincipalKind::Session)),
            credential_id: Uuid::now_v7(),
            access_fingerprint: FINGERPRINT.to_owned(),
            csrf_token: Some(CSRF.to_owned()),
        }
    }

    #[test]
    fn session_cookie_name() {
        assert_eq!(SESSION_COOKIE, "__Host-wrapt_session");
        assert_eq!(DEV_HTTP_SESSION_COOKIE, "wrapt_session");
        assert_eq!(
            legacy_session_cookie_names(SESSION_COOKIE),
            ["__Host-workplace_session", "__Host-harness_session"]
        );
        assert_eq!(
            legacy_session_cookie_names(DEV_HTTP_SESSION_COOKIE),
            ["workplace_session", "harness_session"]
        );
        assert!(legacy_session_cookie_names("other").is_empty());
    }

    #[test]
    fn authorization_parse() {
        for (value, expected) in [
            ("Bearer abc", Authorization::Bearer("abc".to_owned())),
            ("bearer abc", Authorization::Bearer("abc".to_owned())),
            ("BEARER   abc  ", Authorization::Bearer("abc".to_owned())),
            ("Basic dXNlcjpwYXNz", Authorization::Other),
            ("Bearer", Authorization::Other),
            ("Bearer   ", Authorization::Other),
            ("Bearer a b", Authorization::Other),
            ("abc", Authorization::Other),
            ("", Authorization::Other),
        ] {
            assert_eq!(Authorization::parse(value), expected, "{value:?}");
        }
    }

    #[test]
    fn actor_follows_the_principal_kind() {
        for kind in [
            PrincipalKind::Session,
            PrincipalKind::Pat,
            PrincipalKind::Ticket,
        ] {
            let a = of(principal(kind));
            assert_eq!(
                a.actor(),
                Actor::User {
                    user_id: a.principal.user_id
                }
            );
        }
        let sa = of(principal(PrincipalKind::ServiceAccount));
        assert_eq!(sa.actor().kind(), crate::actor::ActorKind::Integration);
        assert_eq!(sa.actor().user_id(), sa.principal.user_id);
        let sys = of(principal(PrincipalKind::System));
        assert_eq!(sys.actor().kind(), crate::actor::ActorKind::System);
        let mut p = principal(PrincipalKind::Agent);
        let grant = GrantId::new();
        p.agent = Some(AgentScope::new(
            grant,
            "TH-7".parse::<Ref>().unwrap(),
            "2026-10-24T10:00:00Z".parse().unwrap(),
        ));
        match of(p).actor() {
            Actor::Agent { agent, user_id } => {
                assert_eq!(agent.kind, AgentKind::Thread);
                assert_eq!(agent.grant_id, grant);
                assert_eq!(agent.reference.to_string(), "TH-7");
                assert_ne!(user_id.as_uuid(), Uuid::nil());
            }
            other => panic!("{other:?}"),
        }
        // An agent principal without its scope degrades to the accountable user.
        let bare = of(principal(PrincipalKind::Agent));
        assert_eq!(bare.actor().kind(), crate::actor::ActorKind::User);
    }

    #[test]
    fn subject_is_the_user_except_for_an_agent_grant() {
        let s = of(principal(PrincipalKind::Pat));
        assert_eq!(s.subject(), s.principal.user_id.as_uuid());
        let a = of(principal(PrincipalKind::Agent));
        assert_eq!(a.subject(), a.credential_id);
        assert_ne!(a.subject(), a.principal.user_id.as_uuid());
    }

    #[test]
    fn credentials_debug_redacts_secrets() {
        let text = format!("{:?}", credentials());
        assert!(!text.contains(SESSION), "{text}");
        assert!(!text.contains(BEARER), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
        assert!(text.contains("192.0.2.7"), "{text}");
        assert!(text.contains("Public"), "{text}");
        let pretty = format!("{:#?}", credentials());
        assert!(
            !pretty.contains(SESSION) && !pretty.contains(BEARER),
            "{pretty}"
        );
    }

    #[test]
    fn credentials_debug_shows_the_sandbox_but_not_the_secrets() {
        let text = format!("{:?}", credentials());
        assert!(text.contains("sb-fictional-1"), "{text}");
        assert!(!text.contains(SESSION) && !text.contains(BEARER), "{text}");
    }

    #[test]
    fn credentials_debug_without_secrets_shows_none() {
        let text = format!(
            "{:?}",
            Credentials {
                listener: Listener::Sandbox,
                session: None,
                authorization: Some(Authorization::Other),
                client_ip: None,
                sandbox: None,
            }
        );
        assert!(text.contains("sandbox: None"), "{text}");
        assert!(text.contains("session: None"), "{text}");
        assert!(text.contains("Other"), "{text}");
    }

    #[test]
    fn authorization_debug_redacts_the_bearer_token() {
        let text = format!("{:?}", Authorization::Bearer(BEARER.to_owned()));
        assert!(!text.contains(BEARER), "{text}");
        assert!(text.contains("Bearer"), "{text}");
    }

    #[test]
    fn authenticated_debug_redacts_csrf_and_fingerprint() {
        let text = format!("{:?}", authenticated());
        assert!(!text.contains(CSRF), "{text}");
        assert!(!text.contains(FINGERPRINT), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
        assert!(text.contains("Session"), "{text}");
        let pretty = format!("{:#?}", authenticated());
        assert!(
            !pretty.contains(CSRF) && !pretty.contains(FINGERPRINT),
            "{pretty}"
        );
    }

    #[test]
    fn auth_errors_map_to_codes() {
        assert_eq!(AuthError::Unauthenticated.error_code().status(), 401);
        assert_eq!(AuthError::Unavailable.error_code().status(), 503);
        assert_eq!(
            AuthError::Unauthenticated.problem().code,
            ErrorCode::Unauthenticated
        );
        assert_eq!(
            AuthError::Unavailable.problem().code,
            ErrorCode::ServiceUnavailable
        );
        assert!(!AuthError::Unauthenticated.to_string().is_empty());
        assert!(!AuthError::Unavailable.to_string().is_empty());
    }

    struct Fixed(Result<Authenticated, AuthError>);

    impl Authenticator for Fixed {
        fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
            Box::pin(async move {
                if credentials.session.is_none() && credentials.authorization.is_none() {
                    return Err(AuthError::Unauthenticated);
                }
                self.0.clone()
            })
        }
    }

    fn assert_send_sync<T: Send + Sync + ?Sized>() {}

    fn poll_ready<T>(mut fut: Pin<Box<dyn Future<Output = T> + Send + '_>>) -> T {
        let mut cx = Context::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("future was not ready"),
        }
    }

    #[test]
    fn authenticator_objects_are_send_sync_and_can_be_polled() {
        assert_send_sync::<dyn Authenticator>();
        assert_send_sync::<Arc<dyn Authenticator>>();
        let expected = authenticated();
        let auth: Arc<dyn Authenticator> = Arc::new(Fixed(Ok(expected.clone())));
        let creds = credentials();
        assert_eq!(poll_ready(auth.authenticate(&creds)), Ok(expected));

        let none = Credentials {
            session: None,
            authorization: None,
            ..credentials()
        };
        assert_eq!(
            poll_ready(auth.authenticate(&none)),
            Err(AuthError::Unauthenticated)
        );
        let down: Arc<dyn Authenticator> = Arc::new(Fixed(Err(AuthError::Unavailable)));
        assert_eq!(
            poll_ready(down.authenticate(&creds)),
            Err(AuthError::Unavailable)
        );
    }
}
