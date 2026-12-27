//! Test support for other crates (feature `testing`): [`StaticAuthenticator`].

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use wrapt_core::auth::{
    AuthError, AuthFuture, Authenticated, Authenticator, Authorization, Credentials, Listener,
};
use wrapt_core::principal::PrincipalKind;

/// An [`Authenticator`] that maps fixed session ids and bearer tokens to fixed callers.
///
/// It implements ADR-0009's precedence: on the public listener a session cookie that maps to a
/// session wins and the `Authorization` header is ignored, whatever it holds; otherwise a bearer
/// token that maps; [`Authorization::Other`] alone is `Unauthenticated`. The sandbox listener
/// accepts agent tokens only. It can be told to fail with `Unavailable`, counts its calls and
/// records the last [`Credentials`] it saw.
#[derive(Debug, Default)]
pub struct StaticAuthenticator {
    sessions: HashMap<String, Authenticated>,
    tokens: HashMap<String, Authenticated>,
    unavailable: AtomicBool,
    calls: AtomicUsize,
    last: Mutex<Option<Credentials>>,
}

impl StaticAuthenticator {
    /// An authenticator that knows no credential.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Maps a session cookie value to a caller.
    #[must_use]
    pub fn with_session(mut self, session_id: impl Into<String>, who: Authenticated) -> Self {
        self.sessions.insert(session_id.into(), who);
        self
    }

    /// Maps a bearer token to a caller.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>, who: Authenticated) -> Self {
        self.tokens.insert(token.into(), who);
        self
    }

    /// Makes every call fail with [`AuthError::Unavailable`] (or stop doing so).
    pub fn set_unavailable(&self, unavailable: bool) {
        self.unavailable.store(unavailable, Ordering::SeqCst);
    }

    /// How many times [`Authenticator::authenticate`] was called.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// The credentials of the most recent call.
    #[must_use]
    pub fn last_credentials(&self) -> Option<Credentials> {
        self.last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn resolve(&self, credentials: &Credentials) -> Result<Authenticated, AuthError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AuthError::Unavailable);
        }
        if credentials.listener == Listener::Public
            && let Some(who) = credentials
                .session
                .as_ref()
                .and_then(|id| self.sessions.get(id))
        {
            return Ok(who.clone());
        }
        let Some(Authorization::Bearer(token)) = &credentials.authorization else {
            return Err(AuthError::Unauthenticated);
        };
        let who = self.tokens.get(token).ok_or(AuthError::Unauthenticated)?;
        if credentials.listener == Listener::Sandbox && who.principal.kind != PrincipalKind::Agent {
            return Err(AuthError::Unauthenticated);
        }
        Ok(who.clone())
    }
}

impl Authenticator for StaticAuthenticator {
    fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(credentials.clone());
        let result = self.resolve(credentials);
        Box::pin(async move { result })
    }
}
