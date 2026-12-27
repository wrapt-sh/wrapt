//! The leader's `LISTEN` connection (plan D9, D10): `notes_access` tells open sockets that who
//! may access notes changed, `notes_doc_request` wakes the request dispatcher.
//!
//! Notifications only make things faster. Every socket re-authorizes its notes every
//! re-authentication tick whatever arrives here, and the dispatcher polls. Whenever the
//! connection is (re)established or lost, [`AccessEvent::All`] tells every socket to
//! re-authorize at once, because notifications may have been missed meanwhile.

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

use super::access::AccessEvent;
use super::config::CollabHooks;

/// The channel Notes' access-changing writes notify.
pub(crate) const ACCESS_CHANNEL: &str = "notes_access";
/// The channel callers of `DocOps` notify.
pub(crate) const REQUEST_CHANNEL: &str = "notes_doc_request";

const RETRY: Duration = Duration::from_millis(500);

/// Listens until `token` is cancelled.
pub(crate) async fn run(
    pool: PgPool,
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
        if let Err(error) = listener.listen_all([ACCESS_CHANNEL, REQUEST_CHANNEL]).await {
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
                Ok(Some(notification)) => match notification.channel() {
                    ACCESS_CHANNEL => {
                        let suppressed =
                            hooks.as_ref().is_some_and(|h| h.suppress_access_notices());
                        if !suppressed {
                            let _ = access.send(AccessEvent::parse(notification.payload()));
                        }
                    }
                    _ => wake.notify_one(),
                },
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
