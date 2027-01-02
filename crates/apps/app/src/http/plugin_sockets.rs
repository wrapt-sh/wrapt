//! The WebSockets of plugins that are programs of their own.
//!
//! The server decides who comes in: the page must be Wrapt's own (`Origin`), the caller must have a
//! person's session, and the path must be one that an administrator approved with the plugin
//! (`process.websockets`). The plugin gets the handshake with a signed statement of who is calling,
//! no cookie and no token, and decides what that person may do there.
//!
//! After the handshake the server only passes bytes on, like for a terminal
//! ([`crate::terminal::socket`]): one fixed buffer in each direction, so neither a large message nor
//! a browser that stops reading costs it anything. How large a message may be is the plugin's
//! matter. The connection ends with the session it was opened with, when either side goes, when the
//! plugin stops its normal work, and when the browser was silent for [`SILENCE`]: a plugin pings
//! the browser more often than that, and a browser answers by itself.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{
    CONNECTION, RETRY_AFTER, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_PROTOCOL, UPGRADE,
};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse as _, Response};
use hyper_util::rt::TokioIo;
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::auth::Authenticator;
use wrapt_core::id::RequestId;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Clock;
use wrapt_http::{ApiError, RequestInfo};
use wrapt_plugin_link::Caller;
use wrapt_plugins::{PluginSocket, Programs};
use wrapt_realtime::RealtimeConfig;
use wrapt_realtime::handshake::{AuthEnd, AuthSession, RecheckBus, credentials};

use crate::terminal::socket::{SILENCE, pass, session_ended, wants_websocket};

/// The most connections one person may have with one plugin: as many as with `/api/v1/ws`.
const PER_PERSON: usize = 32;
/// The most connections of one plugin.
const PER_PLUGIN: usize = 500;

/// What the sockets need.
pub(crate) struct Sockets {
    pub authenticator: Arc<dyn Authenticator>,
    pub realtime: RealtimeConfig,
    pub recheck: RecheckBus,
    pub clock: Arc<dyn Clock>,
    pub places: Places,
}

impl Sockets {
    /// Answers the handshake `request` for a path of `plugin`, which is on.
    pub(crate) async fn open(
        &self,
        programs: &Programs,
        plugin: &str,
        request: Request,
    ) -> Response {
        match self.connect(programs, plugin, request).await {
            Ok(response) => response,
            Err(status) => {
                let code = match status {
                    StatusCode::BAD_REQUEST => ErrorCode::MalformedRequest,
                    StatusCode::UNAUTHORIZED => ErrorCode::Unauthenticated,
                    StatusCode::FORBIDDEN => ErrorCode::Forbidden,
                    StatusCode::NOT_FOUND => ErrorCode::NotFound,
                    StatusCode::TOO_MANY_REQUESTS => ErrorCode::RateLimited,
                    _ => ErrorCode::ServiceUnavailable,
                };
                let mut response = ApiError::from_code(code).into_response();
                if matches!(code, ErrorCode::RateLimited | ErrorCode::ServiceUnavailable) {
                    let soon = HeaderValue::from_static("5");
                    response.headers_mut().insert(RETRY_AFTER, soon);
                }
                response
            }
        }
    }

    async fn connect(
        &self,
        programs: &Programs,
        plugin: &str,
        mut request: Request,
    ) -> Result<Response, StatusCode> {
        let browser = hyper::upgrade::on(&mut request);
        let (parts, _) = request.into_parts();
        // The same check of the page's origin as `/api/v1/ws`, before anything else.
        let credentials = credentials(&parts, &self.realtime)?;
        if !wants_websocket(&parts.headers) {
            return Err(StatusCode::BAD_REQUEST);
        }
        // Subscribed first: a session that ends during the handshake is not missed.
        let recheck = self.recheck.subscribe();
        let session = AuthSession::start(
            Arc::clone(&self.authenticator),
            credentials,
            &self.realtime.timings,
        )
        .await
        .map_err(|end| match end {
            AuthEnd::Revoked => StatusCode::UNAUTHORIZED,
            AuthEnd::Expired => StatusCode::SERVICE_UNAVAILABLE,
        })?;
        let who = session.current();
        if who.principal.kind != PrincipalKind::Session || who.principal.onboarding_pending {
            return Err(StatusCode::FORBIDDEN);
        }
        let person = who.principal.user_id.as_uuid();
        let place = self.places.enter(plugin, person);
        let place = place.ok_or(StatusCode::TOO_MANY_REQUESTS)?;

        let request_id = parts
            .extensions
            .get::<RequestInfo>()
            .map_or_else(RequestId::new, |info| info.request_id);
        let caller = Caller::of_request(who, request_id, self.clock.now());
        let target = parts
            .uri
            .path_and_query()
            .map_or_else(|| parts.uri.path(), |t| t.as_str());
        let (answered, pipe, over) = match programs
            .open_websocket(plugin, &caller, target, &parts.headers)
            .await
        {
            Ok(PluginSocket::Open {
                headers,
                pipe,
                over,
            }) => (headers, pipe, over),
            Ok(PluginSocket::Refused(status)) => return Err(status),
            Err(error) => {
                tracing::warn!(plugin, %error, "a WebSocket of a plugin could not be opened");
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        };
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        let headers = response.headers_mut();
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        for name in [SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_PROTOCOL] {
            if let Some(value) = answered.get(&name) {
                headers.insert(name, value.clone());
            }
        }
        tokio::spawn(async move {
            let _place = place;
            let Ok(browser) = browser.await else {
                return;
            };
            let ended = async {
                tokio::select! {
                    () = session_ended(session, recheck, person) => {}
                    () = over => {}
                }
            };
            pass(TokioIo::new(browser), pipe, ended, SILENCE).await;
        });
        Ok(response)
    }
}

/// Who has how many connections with which plugin.
#[derive(Debug, Clone, Default)]
pub(crate) struct Places(Arc<Mutex<HashMap<(String, Uuid), usize>>>);

/// One connection; its place is free again when this is dropped.
#[derive(Debug)]
struct Place(Places, (String, Uuid));

impl Places {
    fn taken(&self) -> std::sync::MutexGuard<'_, HashMap<(String, Uuid), usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for one more connection, if there is one.
    fn enter(&self, plugin: &str, person: Uuid) -> Option<Place> {
        let mut taken = self.taken();
        let of_plugin: usize = taken
            .iter()
            .filter(|((id, _), _)| id == plugin)
            .map(|(_, n)| n)
            .sum();
        let key = (plugin.to_owned(), person);
        let own = taken.get(&key).copied().unwrap_or_default();
        if own >= PER_PERSON || of_plugin >= PER_PLUGIN {
            return None;
        }
        taken.insert(key.clone(), own + 1);
        Some(Place(self.clone(), key))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut taken = self.0.taken();
        if let Some(n) = taken.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                taken.remove(&self.1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nobody_takes_all_the_places() {
        let places = Places::default();
        let person = Uuid::from_u128(7);
        let mut own: Vec<Place> = (0..PER_PERSON)
            .map(|_| places.enter("counters", person).expect("a place"))
            .collect();
        assert!(places.enter("counters", person).is_none());
        assert!(places.enter("tallies", person).is_some(), "another plugin");
        own.pop();
        assert!(places.enter("counters", person).is_some());

        let others: Vec<Place> = (0..)
            .map_while(|n| places.enter("counters", Uuid::from_u128(1000 + n / 32)))
            .collect();
        assert_eq!(own.len() + others.len(), PER_PLUGIN);
        drop((own, others));
        assert!(places.taken().is_empty());
    }
}
