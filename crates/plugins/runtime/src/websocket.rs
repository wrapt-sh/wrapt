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
use crate::gate::{Busy, Gate, Work};

/// How long the work behind the sockets waits when it ended without being asked.
const AGAIN: Duration = Duration::from_secs(1);

/// The work behind the sockets: it runs until the token is cancelled, then saves and ends. `Ok` is
/// a promise: everything it was given is saved, and nothing of it writes any more.
pub type Run =
    Arc<dyn Fn(CancellationToken) -> BoxFuture<'static, Result<(), NotSaved>> + Send + Sync>;

/// The work behind the sockets could not save something, or something of it may still write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotSaved;

/// What a plugin answers at the path of a WebSocket.
pub struct WebSockets {
    /// Answers the handshake at that path, and speaks.
    pub routes: Router,
    /// The work behind it, such as the documents that are open. It runs whenever the plugin may
    /// change its data: also while the plugin is off and only takes care of what it holds about
    /// people, when nobody can connect. When the token is cancelled it has about six seconds to
    /// save, to close its sockets and to end. A pause waits for it: without its `Ok` the pause
    /// fails, and Wrapt makes no copy of the data and begins no update or move.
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
/// for its end, as for everything else that writes. After an end that is not clean something may
/// still write: then it counts as busy, and every pause fails, until the next one is clean.
pub(crate) async fn keep(run: Run, gate: Gate, stop: CancellationToken) {
    let mut modes = gate.changes();
    let mut unclean: Option<Busy> = None;
    while !stop.is_cancelled() {
        let mode = *modes.borrow_and_update();
        if mode == Mode::Paused {
            tokio::select! {
                () = stop.cancelled() => return,
                changed = modes.changed() => if changed.is_err() { return },
            }
            continue;
        }
        let Some(busy) = unclean.take().or_else(|| gate.enter(Work::Care).ok()) else {
            continue;
        };
        let end = CancellationToken::new();
        let mut working = tokio::spawn(run(end.clone()));
        let by_itself = tokio::select! {
            () = stop.cancelled() => None,
            () = must_end(&gate, mode) => None,
            ended = &mut working => Some(ended),
        };
        // Also for what it began itself and did not end.
        end.cancel();
        let asked = by_itself.is_none();
        let ended = match by_itself {
            Some(ended) => ended,
            None => working.await,
        };
        match ended {
            Ok(Ok(())) => drop(busy),
            Ok(Err(NotSaved)) => {
                tracing::error!("the work behind the WebSockets could not save everything");
                unclean = Some(busy);
            }
            Err(_) => {
                tracing::error!("the work behind the WebSockets failed");
                unclean = Some(busy);
            }
        }
        if !asked {
            tracing::error!("the work behind the WebSockets ended by itself; it begins again");
            let _ = tokio::time::timeout(AGAIN, stop.cancelled()).await;
        }
    }
}

/// Returns when the work that began in `mode` must end. For a pause that is when nothing else
/// writes: a request under way may need the open documents, and a pause that is given up before
/// leaves them open.
async fn must_end(gate: &Gate, mode: Mode) {
    let mut modes = gate.changes();
    while let Ok(Mode::Paused) = modes.wait_for(|now| *now != mode).await.map(|now| *now) {
        tokio::select! {
            () = gate.only_one() => return,
            _ = modes.wait_for(|now| *now != Mode::Paused) => {}
        }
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
                Ok(())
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
    async fn the_documents_stay_open_while_other_work_needs_them() {
        let (saved, begun) = (Arc::default(), Arc::default());
        let gate = Gate::new(Mode::Normal);
        let stop = CancellationToken::new();
        let kept = tokio::spawn(keep(slow(&saved, &begun), gate.clone(), stop.clone()));
        reaches(&begun, 1).await;
        // A request that takes too long: the pause is given up, and nobody lost a socket.
        let request = gate.enter(Work::Write).unwrap();
        let health = gate.set(Mode::Paused, Duration::from_secs(8)).await;
        assert_eq!(health.busy, 2);
        gate.set(Mode::Normal, Duration::ZERO).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(
            (begun.load(Ordering::SeqCst), saved.load(Ordering::SeqCst)),
            (1, 0)
        );
        // One that ends soon.
        let paused = tokio::spawn({
            let gate = gate.clone();
            async move { gate.set(Mode::Paused, Duration::from_secs(8)).await }
        });
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(saved.load(Ordering::SeqCst), 0);
        drop(request);
        assert_eq!(paused.await.unwrap().busy, 0);
        assert_eq!(saved.load(Ordering::SeqCst), 1);
        stop.cancel();
        kept.await.unwrap();
    }

    /// Work whose first time `how` decides; every later one is clean.
    fn at_first(begun: &Arc<AtomicU32>, how: fn(bool) -> Result<(), NotSaved>) -> Run {
        let begun = begun.clone();
        Arc::new(move |end| {
            let begun = begun.clone();
            Box::pin(async move {
                let first = begun.fetch_add(1, Ordering::SeqCst) == 0;
                if first {
                    // Fails at once or when it is told to end.
                    how(true)?;
                }
                end.cancelled().await;
                if first { how(false) } else { Ok(()) }
            })
        })
    }

    /// A pause after the first time fails, and the next one is good.
    async fn only_the_second_pause_succeeds(how: fn(bool) -> Result<(), NotSaved>) {
        let begun = Arc::default();
        let gate = Gate::new(Mode::Normal);
        let stop = CancellationToken::new();
        let kept = tokio::spawn(keep(at_first(&begun, how), gate.clone(), stop.clone()));
        reaches(&begun, 1).await;
        let health = gate.set(Mode::Paused, Duration::from_secs(8)).await;
        assert_eq!(health.busy, 1, "Wrapt makes no copy");
        // Wrapt lets the plugin work again.
        gate.set(Mode::Normal, Duration::ZERO).await;
        reaches(&begun, 2).await;
        let health = gate.set(Mode::Paused, Duration::from_secs(8)).await;
        assert_eq!(health.busy, 0);
        stop.cancel();
        kept.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_fails_when_something_is_not_saved() {
        only_the_second_pause_succeeds(|begins| if begins { Ok(()) } else { Err(NotSaved) }).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_fails_while_broken_work_may_still_write() {
        only_the_second_pause_succeeds(|_| panic!("the engine breaks")).await;
    }
}
