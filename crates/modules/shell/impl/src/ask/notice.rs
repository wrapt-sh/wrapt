//! Kind-only `user:me` notices (ADR-0129 decision 8, ADR-0005 as amended): each step and the end
//! of a turn tell the person's open screens `shell.ask.updated`, at most four a second per person.
//! An ask has no graph ref, so no id travels; the client refetches the ask it shows. A notice
//! that is coalesced away is followed by one trailing notice, so the last change always reaches
//! the screen (and the client also refetches on reconnect, on `resync` and on a timer).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use wrapt_core::id::UserId;
use wrapt_realtime::broadcast::BroadcastMessage;

use super::{ASK_UPDATED, AskDeps};

/// The shortest gap between two notices to one person (four a second).
pub(crate) const MIN_GAP: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
struct Slot {
    /// A sender task runs for the person.
    sending: bool,
    /// A notice was asked for while it ran.
    pending: bool,
}

/// Per-person coalescing of the notices this process sends.
#[derive(Debug, Default)]
pub(crate) struct Coalescer {
    users: Mutex<HashMap<UserId, Slot>>,
}

fn message(user: UserId) -> BroadcastMessage {
    BroadcastMessage::User {
        user_id: user,
        kind: ASK_UPDATED.to_owned(),
        reference: None,
        id: None,
        acl: None,
        entity_id: None,
    }
}

async fn publish(deps: &AskDeps, user: UserId) {
    if let Err(error) = deps
        .publisher
        .publish(&deps.shell.db, &[message(user)])
        .await
    {
        // The client refetches on reconnect and on a timer while a turn runs.
        tracing::debug!(%error, "ask: a notice was not sent");
    }
}

/// Tells `user`'s screens that one of their asks changed. One sender task per person publishes
/// at once and then waits [`MIN_GAP`] before it sends one more notice for everything asked for
/// meanwhile, so the published notices are at least [`MIN_GAP`] apart and the last change always
/// gets a notice after it.
pub(crate) fn ask_updated(deps: &AskDeps, user: UserId) {
    let start = {
        let mut users = deps
            .runtime
            .notices()
            .users
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let slot = users.entry(user).or_default();
        if slot.sending {
            slot.pending = true;
            false
        } else {
            slot.sending = true;
            true
        }
    };
    if !start {
        return;
    }
    let deps = deps.clone();
    tokio::spawn(async move {
        loop {
            publish(&deps, user).await;
            tokio::time::sleep(MIN_GAP).await;
            let again = {
                let mut users = deps
                    .runtime
                    .notices()
                    .users
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let slot = users.entry(user).or_default();
                if slot.pending {
                    slot.pending = false;
                    true
                } else {
                    slot.sending = false;
                    false
                }
            };
            if !again {
                break;
            }
        }
    });
}
