//! The leader's `LISTEN` connection (plan D9, D10): the authority's access channel tells open
//! sockets that who may access documents changed, the store's request channel wakes the request
//! dispatcher.
//!
//! Notifications only make things faster. Every socket re-authorizes its documents every
//! re-authentication tick whatever arrives here, and the dispatcher polls. Whenever the
//! connection is (re)established or lost, [`AccessEvent::All`] tells every socket to
//! re-authorize at once, because notifications may have been missed meanwhile.

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

use crate::authority::{AccessEvent, CollabAuthority};
use crate::hooks::CollabHooks;

const RETRY: Duration = Duration::from_millis(500);

/// What to listen on and how to read it.
pub(crate) struct ListenSpec {
    /// The authority's access channel (Notes: `notes_access`).
    pub(crate) access_channel: String,
    /// The store's request channel (Notes: `notes_doc_request`).
    pub(crate) request_channel: String,
    /// Reads the access notices.
    pub(crate) authority: Arc<dyn CollabAuthority>,
}

/// Listens until `token` is cancelled.
pub(crate) async fn run(
    pool: PgPool,
    spec: ListenSpec,
    access: broadcast::Sender<AccessEvent>,
    wake: Arc<Notify>,
    hooks: Option<Arc<dyn CollabHooks>>,
    token: CancellationToken,
) {
    loop {
        let mut listener = match PgListener::connect_with(&pool).await {
            Ok(listener) => listener,
            Err(error) => {
                tracing::warn!(%error, "the collaboration listener cannot connect");
                if pause(&token).await {
                    return;
                }
                continue;
            }
        };
        if let Err(error) = listener
            .listen_all([spec.access_channel.as_str(), spec.request_channel.as_str()])
            .await
        {
            tracing::warn!(%error, "the collaboration listener cannot listen");
            if pause(&token).await {
                return;
            }
            continue;
        }
        // Connected: whatever changed while it was not, sockets re-authorize now.
        let _ = access.send(AccessEvent::All);
        wake.notify_one();
        loop {
            let received = tokio::select! {
                () = token.cancelled() => return,
                received = listener.try_recv() => received,
            };
            match received {
                Ok(Some(notification)) => {
                    if notification.channel() == spec.access_channel {
                        let suppressed =
                            hooks.as_ref().is_some_and(|h| h.suppress_access_notices());
                        if !suppressed {
                            let _ =
                                access.send(spec.authority.parse_notice(notification.payload()));
                        }
                    } else {
                        wake.notify_one();
                    }
                }
                Ok(None) => {
                    tracing::warn!("the collaboration listener lost its connection");
                    break;
                }
                Err(error) => {
                    tracing::warn!(%error, "the collaboration listener failed");
                    break;
                }
            }
        }
        // Reconnect: the next round announces `All` once it listens again.
        if pause(&token).await {
            return;
        }
    }
}

/// Waits a moment; true when the token was cancelled meanwhile.
async fn pause(token: &CancellationToken) -> bool {
    tokio::select! {
        () = token.cancelled() => true,
        () = tokio::time::sleep(RETRY) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::dead_db;

    #[tokio::test]
    async fn a_listener_that_cannot_connect_stops_when_cancelled() {
        let token = CancellationToken::new();
        let (access, _rx) = broadcast::channel(4);
        let deps = crate::testing::null_deps();
        let task = tokio::spawn(run(
            dead_db().pool().clone(),
            ListenSpec {
                access_channel: "a".to_owned(),
                request_channel: "r".to_owned(),
                authority: deps.authority,
            },
            access,
            Arc::new(Notify::new()),
            None,
            token.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(50)).await;
        token.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the listener stops")
            .unwrap();
    }
}
