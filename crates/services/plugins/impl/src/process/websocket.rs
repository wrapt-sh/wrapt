//! The WebSockets that plugins speak with the browsers of people.
//!
//! Wrapt asks the program to change a signed call to another protocol, and hands over the
//! connection that results. What the two sides say to each other is theirs: nothing here reads it.

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use futures_core::future::BoxFuture;
use wrapt_plugin_link::{Call, Caller, Mode, Opened, Pipe};

use super::calls::PATIENCE;
use super::keeper::Status;
use super::{CallError, Programs, program};

/// The headers of the handshake. A plugin gets no other: no cookie, no token and no address.
const HANDSHAKE: [header::HeaderName; 3] = [
    header::SEC_WEBSOCKET_KEY,
    header::SEC_WEBSOCKET_VERSION,
    header::SEC_WEBSOCKET_PROTOCOL,
];

/// A path at which an installed plugin speaks WebSocket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSocketPath {
    /// The plugin's id.
    pub plugin: String,
    /// Whether the plugin is on.
    pub enabled: bool,
}

/// What a program said to the wish to open a WebSocket.
pub enum PluginSocket {
    /// It agreed.
    Open {
        /// The headers of its answer.
        headers: HeaderMap,
        /// The connection.
        pipe: Pipe,
        /// Ends when the program no longer does the plugin's normal work, because the plugin is
        /// paused, updated or switched off, and had the time to say goodbye.
        over: BoxFuture<'static, ()>,
    },
    /// It did not.
    Refused(StatusCode),
}

impl std::fmt::Debug for PluginSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open { .. } => f.write_str("Open"),
            Self::Refused(status) => write!(f, "Refused({status})"),
        }
    }
}

impl Programs {
    /// The plugin that speaks WebSocket at `path`, as its approved manifest says.
    #[must_use]
    pub fn websocket_at(&self, path: &str) -> Option<WebSocketPath> {
        self.offers()
            .iter()
            .find(|offer| {
                let process = offer.manifest.process.as_ref();
                process.is_some_and(|p| p.websockets.iter().any(|own| own == path))
            })
            .map(|offer| WebSocketPath {
                plugin: offer.id.clone(),
                enabled: offer.enabled,
            })
    }

    /// Opens a WebSocket at `plugin` for `caller`. `target` is the path with its query, and `from`
    /// are the headers of the browser's handshake. The sign-in, the origin and the plugin's state
    /// are checked already.
    ///
    /// # Errors
    /// The program gives no answer.
    pub async fn open_websocket(
        &self,
        plugin: &str,
        caller: &Caller,
        target: &str,
        from: &HeaderMap,
    ) -> Result<PluginSocket, CallError> {
        let live = self.live(plugin, PATIENCE).await;
        let live = live.ok_or(CallError::NotRunning)?;
        let sealed = live.sealer.seal(caller, self.0.deps.clock.now());
        let mut call = Call::new(Method::GET, target).caller(Some(&sealed));
        for (name, value) in [
            (header::CONNECTION, "upgrade"),
            (header::UPGRADE, "websocket"),
        ] {
            call.headers.insert(name, HeaderValue::from_static(value));
        }
        for name in HANDSHAKE {
            if let Some(value) = from.get(&name) {
                call.headers.insert(name, value.clone());
            }
        }
        Ok(match live.link.open(call).await? {
            Opened::Agreed { headers, pipe } => PluginSocket::Open {
                headers,
                pipe,
                over: self.work_over(plugin),
            },
            Opened::Answered(answer) => PluginSocket::Refused(answer.status),
        })
    }

    fn work_over(&self, plugin: &str) -> BoxFuture<'static, ()> {
        let status = self.known(plugin).map(|slot| slot.status.subscribe());
        Box::pin(async move {
            if let Some(mut status) = status {
                let working =
                    |s: &Status| matches!(s, Status::Running(live) if live.mode == Mode::Normal);
                let _ = status.wait_for(|s| !working(s)).await;
            }
            tokio::time::sleep(program::PAUSE).await;
        })
    }
}
