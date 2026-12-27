//! Checking a connection against its pairing and serving it (OV4c D2, D3, D6), for both
//! directions: the acceptor (runners dial) and the dialer (Wrapt dials) end in [`Hub::run_link`].

use std::sync::{Arc, Mutex};

use uuid::Uuid;
use wrapt_runner_link::{
    EndedState, LinkError, LinkIo, PairingCheck, PeerKey, Preface, Refusal as WireRefusal,
    UpdateSide, WraptLink, tls_accept, wrapt_start,
};

use super::store::{self, Row};
use super::writer::Refusal;
use super::{Entry, Hub, LinkPolicy, Origin};

/// Which end of the connection this is, and what the pairing must say about it.
#[derive(Clone)]
pub(super) enum Via {
    /// A runner dialed Wrapt: the pairing must be `runner_dials` with the proven key.
    Acceptor,
    /// Wrapt dialed `address` with the machine key `key`.
    Dialer { address: String, key: PeerKey },
}

/// What the check found.
pub(super) struct Judged {
    pub(super) check: PairingCheck,
    pub(super) row: Option<Row>,
    pub(super) preface: Preface,
}

/// The accepting side's verdict on the pairing the preface names (D2): it must exist,
/// carry the key the handshake proved and the link's direction (and, when Wrapt dialed, the
/// address it dialed).
async fn judge(hub: &Hub, preface: &Preface, peer: &PeerKey, via: &Via) -> Judged {
    let unknown = |preface: &Preface| Judged {
        check: PairingCheck::Unknown,
        row: None,
        preface: preface.clone(),
    };
    let Ok(id) = preface.pairing.parse::<Uuid>() else {
        return unknown(preface);
    };
    let row = match store::get(&hub.deps, id).await {
        Ok(Some(row)) => row,
        Ok(None) => return unknown(preface),
        Err(error) => {
            tracing::warn!(?error, "reading a pairing for the runner link failed");
            return unknown(preface);
        }
    };
    let key_matches = PeerKey::from_openssh(&row.public_key).is_ok_and(|key| &key == peer);
    let direction_matches = match via {
        Via::Acceptor => row.direction.as_deref() == Some("runner_dials"),
        Via::Dialer { address, key } => {
            row.direction.as_deref() == Some("wrapt_dials")
                && row.address.as_deref() == Some(address.as_str())
                && key == peer
        }
    };
    if !key_matches || !direction_matches {
        return unknown(preface);
    }
    let check = match row.state.as_str() {
        "pending" => PairingCheck::Pending,
        "confirmed" => PairingCheck::Confirmed,
        "cancelled" if store::tellable(&hub.deps, &row) => {
            PairingCheck::Ended(EndedState::Cancelled)
        }
        "replaced" if store::tellable(&hub.deps, &row) => PairingCheck::Ended(EndedState::Replaced),
        _ => PairingCheck::Unknown,
    };
    Judged {
        check,
        row: Some(row),
        preface: preface.clone(),
    }
}

fn versions_text(versions: &[u16]) -> String {
    versions
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

impl Hub {
    /// Reads the preface, checks the pairing, answers, and when accepted installs the link for
    /// its pairing and records `connected`. A connection that fails any step never touches the
    /// live link (D3). An ended pairing's machine, once answered, is marked told.
    pub(super) async fn run_link<IO>(
        self: &Arc<Self>,
        io: IO,
        peer: PeerKey,
        via: Via,
    ) -> Result<WraptLink, LinkError>
    where
        IO: LinkIo + 'static,
    {
        let origin = match via {
            Via::Acceptor => Origin::Accepted,
            Via::Dialer { .. } => Origin::Dialed,
        };
        let policy = LinkPolicy::new(&self.targets, self.agents.clone(), self.deps.clone());
        let seen: Arc<Mutex<Option<Judged>>> = Arc::new(Mutex::new(None));
        let check = {
            let (hub, seen, policy, via) = (self.clone(), seen.clone(), policy.clone(), via);
            move |preface: Preface, peer: PeerKey| async move {
                let judged = judge(&hub, &preface, &peer, &via).await;
                let verdict = judged.check;
                policy.set_check(verdict);
                // The version this link will negotiate, known before any stream is allowed.
                if let (Some(row), Ok(version)) = (
                    judged.row.as_ref(),
                    wrapt_runner_link::negotiate(&preface.versions, &hub.supported),
                ) {
                    policy.set_link(row.id, version);
                }
                *seen
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(judged);
                verdict
            }
        };
        let result = wrapt_start(io, peer, &self.supported, check, policy.clone()).await;
        let judged = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        match &result {
            Ok(link) => {
                if let Some(Judged {
                    row: Some(row),
                    preface,
                    ..
                }) = judged
                {
                    self.install(origin, &row, link.clone(), policy);
                    self.set_state(
                        &row,
                        "connected",
                        Some(versions_text(&preface.versions)),
                        None,
                    )
                    .await;
                }
            }
            Err(LinkError::Refused(WireRefusal::VersionUnsupported { update, .. })) => {
                if let Some(Judged {
                    row: Some(row),
                    preface,
                    ..
                }) = judged
                {
                    let side = match update {
                        UpdateSide::Runner => "runner",
                        UpdateSide::Wrapt => "wrapt",
                    };
                    self.set_state(
                        &row,
                        "version_refused",
                        Some(side.to_owned()),
                        Some(Refusal {
                            offered: Some(preface.versions),
                            update: Some(side),
                        }),
                    )
                    .await;
                }
            }
            Err(LinkError::Refused(WireRefusal::PairingEnded { .. })) => {
                if let Some(Judged { row: Some(row), .. }) = judged
                    && let Err(error) = store::mark_told(&self.deps, &[row.id]).await
                {
                    tracing::warn!(?error, "marking an ended pairing as told failed");
                }
            }
            Err(_) => {}
        }
        result
    }

    /// Keeps `link` as the live link of the pairing `row`, closing an older one, and watches
    /// for its end.
    fn install(
        self: &Arc<Self>,
        origin: Origin,
        row: &Row,
        link: WraptLink,
        policy: Arc<LinkPolicy>,
    ) {
        // The link first, then its bookkeeping: a refresh in between sees a link without an
        // entry (nothing to update yet), never an entry without a link (which it would drop).
        self.slots(origin).install(row.id, link.clone());
        self.lock_entries().insert(
            row.id,
            Entry {
                policy,
                account: row.account_id,
            },
        );
        let (hub, row) = (self.clone(), row.clone());
        tokio::spawn(async move {
            link.closed().await;
            // A replaced or ended link is not a loss. A dropped link of a runner that dials is
            // `waiting` for it to come back; Wrapt's own dialer records the next attempt's
            // outcome instead.
            let still_listed = hub.lock_entries().contains_key(&row.id);
            if origin == Origin::Accepted && still_listed && !hub.has_live_link(row.id) {
                hub.set_state(&row, "waiting", None, None).await;
            }
        });
        // A transition may have happened between the check and the install.
        self.wake();
    }
}

/// Serves a runner that dialed Wrapt over the upgraded connection `io` (D6): TLS with Wrapt's
/// link key, the key must belong to some `runner_dials` pairing (else the connection is closed
/// with no answer), then the preface.
pub(super) async fn serve<IO>(hub: &Arc<Hub>, io: IO)
where
    IO: LinkIo + 'static,
{
    let Some(config) = hub.server.clone() else {
        return;
    };
    let Ok((tls, peer)) = tls_accept(io, config).await else {
        return;
    };
    match store::any_runner_dials(&hub.deps, &peer.to_openssh()).await {
        Ok(true) => {}
        // No pairing of this key dials Wrapt (or the database failed): nothing is written.
        _ => return,
    }
    let _ = hub.run_link(tls, peer, Via::Acceptor).await;
}
