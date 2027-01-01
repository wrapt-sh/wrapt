//! The WebSockets the plugin speaks with the browsers of people.
//!
//! Wrapt checks the sign-in and the page's origin and then passes the bytes through, so the plugin
//! sees a handshake like any other, from a caller that Wrapt names. Such a connection outlives the
//! 30 seconds for which a caller is known: [`SignIn`] asks Wrapt again and again who it is now.
//!
//! Work on documents that people edit together also outlives every request. It runs as
//! [`WebSockets::run`] for as long as the plugin may write, and a pause is over only when it has
//! saved everything and ended.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use axum::response::{IntoResponse as _, Response};
use futures_util::future::BoxFuture;
use http::header::{AUTHORIZATION, ORIGIN};
use http::{HeaderValue, StatusCode};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use uuid::Uuid;
use wrapt_core::auth::{
    AuthError, AuthFuture, Authenticated, Authenticator, Authorization, Credentials,
};
use wrapt_core::time::Timestamp;
use wrapt_plugin_link::caller::{self, RENEWABLE_SECONDS};
use wrapt_plugin_link::server::refuse;
use wrapt_plugin_link::{CallerOf, Mode};
use wrapt_realtime::RealtimeConfig;
use wrapt_realtime::handshake::{RecheckBus, RecheckTarget};

use crate::core::{ActorError, Core, seconds_between};
use crate::gate::{Gate, Work};

/// How long the work behind the sockets waits when it ended without being asked.
const AGAIN: Duration = Duration::from_secs(1);

/// The work behind the sockets: it runs until the token is cancelled, then saves and ends.
pub type Run = Arc<dyn Fn(CancellationToken) -> BoxFuture<'static, ()> + Send + Sync>;

/// What a plugin answers at the path of a WebSocket.
pub struct WebSockets {
    /// Answers the handshake at that path, and speaks.
    pub routes: Router,
    /// The work behind it, such as the documents that are open. It runs whenever the plugin may
    /// change its data: also while the plugin is off and only takes care of what it holds about
    /// people, when nobody can connect. When the token is cancelled it has about three seconds to
    /// save, to close its sockets and to end.
    pub run: Run,
}

impl std::fmt::Debug for WebSockets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSockets").finish_non_exhaustive()
    }
}

/// Says who is at the other end of an open WebSocket, for as long as it is open.
///
/// It is the [`Authenticator`] of a socket that looks from time to time who its caller is, such as
/// [`AuthSession`](wrapt_realtime::handshake::AuthSession). Cheap to clone.
#[derive(Clone)]
pub struct SignIn(Arc<Inner>);

struct Inner {
    core: Core,
    plugin: String,
    origin: String,
    /// The callers of the sockets, by the token each got with its handshake.
    callers: Mutex<HashMap<String, Known>>,
    recheck: RecheckBus,
}

#[derive(Clone)]
struct Known {
    user: Uuid,
    /// The sealed text Wrapt gave last.
    text: String,
    since: Timestamp,
    /// Whether it came with the handshake and nobody has used it. A socket asks when it opens,
    /// every few seconds and when rights change, and each time but the first Wrapt must answer.
    new: bool,
}

impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIn").finish_non_exhaustive()
    }
}

impl SignIn {
    pub(crate) fn new(core: Core, plugin: &str, origin: &str) -> Self {
        Self(Arc::new(Inner {
            core,
            plugin: plugin.to_owned(),
            origin: origin.to_owned(),
            callers: Mutex::default(),
            recheck: RecheckBus::new(),
        }))
    }

    /// How a socket in the plugin works. Wrapt has checked the page's origin and the session.
    #[must_use]
    pub fn realtime(&self) -> RealtimeConfig {
        RealtimeConfig {
            app_origin: self.0.origin.clone(),
            ..RealtimeConfig::default()
        }
    }

    /// Says whose sockets should ask at once.
    #[must_use]
    pub fn recheck(&self) -> RecheckBus {
        self.0.recheck.clone()
    }

    fn callers(&self) -> std::sync::MutexGuard<'_, HashMap<String, Known>> {
        let callers = self.0.callers.lock();
        callers.unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Timestamp {
        self.0.core.now()
    }

    /// Gives `who` a token for the time the socket is open.
    fn admit(&self, who: CallerOf) -> String {
        let token = Uuid::new_v4().simple().to_string();
        let now = self.now();
        let mut callers = self.callers();
        // A socket asks every few seconds. One that did not for this long is closed, and Wrapt
        // would not answer it any more.
        callers.retain(|_, known| seconds_between(known.since, now) < RENEWABLE_SECONDS);
        callers.insert(
            token.clone(),
            Known {
                user: who.caller.principal.user_id.as_uuid(),
                text: who.sealed,
                since: now,
                new: true,
            },
        );
        token
    }

    /// The rights of `user` may have changed, or everybody's.
    pub(crate) fn rights_changed(&self, user: Option<Uuid>) {
        for known in self.callers().values_mut() {
            known.new &= user.is_some_and(|user| user != known.user);
        }
        self.0
            .recheck
            .notify(user.map_or(RecheckTarget::All, RecheckTarget::User));
    }

    async fn who(&self, token: &str) -> Result<Authenticated, AuthError> {
        let known = self.callers().get_mut(token).map(|known| {
            let now = known.clone();
            known.new = false;
            now
        });
        let known = known.ok_or(AuthError::Unauthenticated)?;
        let text = if known.new {
            known.text
        } else {
            match self.0.core.again(known.text).await {
                Ok(text) => {
                    if let Some(known) = self.callers().get_mut(token) {
                        known.text.clone_from(&text);
                        known.since = self.now();
                    }
                    text
                }
                Err(ActorError::Refused { .. }) => {
                    self.callers().remove(token);
                    return Err(AuthError::Unauthenticated);
                }
                Err(ActorError::Link(error)) => {
                    tracing::warn!(%error, "Wrapt does not say who is at a WebSocket");
                    return Err(AuthError::Unavailable);
                }
            }
        };
        caller::read(&text, &self.0.plugin, self.now())
            .map(|caller| caller.authenticated())
            .map_err(|_| AuthError::Unauthenticated)
    }
}

impl Authenticator for SignIn {
    fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
        Box::pin(async move {
            match &credentials.authorization {
                Some(Authorization::Bearer(token)) => self.who(token).await,
                _ => Err(AuthError::Unauthenticated),
            }
        })
    }
}

/// Answers a handshake.
pub(crate) async fn open(
    routes: &Router,
    sign_in: &SignIn,
    who: Option<CallerOf>,
    mut request: Request,
) -> Response {
    let Some(who) = who else {
        return refuse(StatusCode::UNAUTHORIZED, "unauthenticated", "");
    };
    let token = sign_in.admit(who);
    let headers = request.headers_mut();
    headers.remove(ORIGIN);
    if let Ok(token) = HeaderValue::from_str(&format!("Bearer {token}")) {
        headers.insert(AUTHORIZATION, token);
    }
    match routes.clone().oneshot(request).await {
        Ok(response) => response.into_response(),
        Err(never) => match never {},
    }
}

/// Keeps `run` running while the plugin may write, until `stop`. Whoever pauses the plugin waits
/// for its end, as for everything else that writes.
pub(crate) async fn keep(run: Run, gate: Gate, stop: CancellationToken) {
    let mut modes = gate.changes();
    while !stop.is_cancelled() {
        let mode = *modes.borrow_and_update();
        if mode == Mode::Paused {
            tokio::select! {
                () = stop.cancelled() => return,
                changed = modes.changed() => if changed.is_err() { return },
            }
            continue;
        }
        let Ok(busy) = gate.enter(Work::Care) else {
            continue;
        };
        let end = CancellationToken::new();
        let mut working = tokio::spawn(run(end.clone()));
        let ended = tokio::select! {
            () = stop.cancelled() => None,
            _ = modes.wait_for(|now| *now != mode) => None,
            ended = &mut working => Some(ended),
        };
        if let Some(ended) = ended {
            tracing::error!(
                failed = ended.is_err(),
                "the work behind the WebSockets ended; starting it again"
            );
            drop(busy);
            let _ = tokio::time::timeout(AGAIN, stop.cancelled()).await;
            continue;
        }
        end.cancel();
        let _ = working.await;
        drop(busy);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// Work that says how often it began and takes a while to save.
    fn slow(saved: &Arc<AtomicU32>, begun: &Arc<AtomicU32>) -> Run {
        let (saved, begun) = (saved.clone(), begun.clone());
        Arc::new(move |end| {
            let (saved, begun) = (saved.clone(), begun.clone());
            Box::pin(async move {
                begun.fetch_add(1, Ordering::SeqCst);
                end.cancelled().await;
                tokio::time::sleep(Duration::from_secs(2)).await;
                saved.fetch_add(1, Ordering::SeqCst);
            })
        })
    }

    async fn reaches(number: &AtomicU32, wanted: u32) {
        while number.load(Ordering::SeqCst) < wanted {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_is_over_when_the_open_documents_are_saved() {
        let (saved, begun) = (Arc::default(), Arc::default());
        let gate = Gate::new(Mode::Paused);
        let stop = CancellationToken::new();
        let kept = tokio::spawn(keep(slow(&saved, &begun), gate.clone(), stop.clone()));
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(begun.load(Ordering::SeqCst), 0, "a program starts paused");

        gate.set(Mode::Normal, Duration::ZERO).await;
        reaches(&begun, 1).await;
        let health = gate.set(Mode::Paused, Duration::from_secs(8)).await;
        assert_eq!((health.busy, saved.load(Ordering::SeqCst)), (0, 1));

        // While the plugin is off the work goes on for privacy; its sockets were closed.
        gate.set(Mode::Normal, Duration::ZERO).await;
        reaches(&begun, 2).await;
        gate.set(Mode::Maintenance, Duration::ZERO).await;
        reaches(&begun, 3).await;
        assert_eq!(saved.load(Ordering::SeqCst), 2);

        stop.cancel();
        kept.await.unwrap();
        assert_eq!(saved.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn work_that_ends_by_itself_begins_again() {
        let begun = Arc::new(AtomicU32::new(0));
        let run: Run = {
            let begun = begun.clone();
            Arc::new(move |_| {
                let begun = begun.clone();
                Box::pin(async move {
                    assert!(begun.fetch_add(1, Ordering::SeqCst) > 0, "the first fails");
                })
            })
        };
        let gate = Gate::new(Mode::Normal);
        let stop = CancellationToken::new();
        let kept = tokio::spawn(keep(run, gate.clone(), stop.clone()));
        reaches(&begun, 3).await;
        // It does not hold up a pause either.
        let health = gate.set(Mode::Paused, Duration::from_secs(8)).await;
        assert_eq!(health.busy, 0);
        stop.cancel();
        kept.await.unwrap();
    }
}
