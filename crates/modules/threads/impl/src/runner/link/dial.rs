//! The dialer (OV4c D6): one task per database dials the machines of `wrapt_dials`
//! pairings. Only the holder of the advisory lock `runner_link_dialer` dials; it checks its lock
//! session every few seconds and, on a lost lock or a dead session, closes every dialed link,
//! stops dialing and dials again only after it has acquired the lock again.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::net::TcpStream;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use uuid::Uuid;
use wrapt_db::lease::{AdvisoryKey, CompatLock};
use wrapt_runner_link::{
    Backoff, BackoffPreset, HANDSHAKE_TIMEOUT, LinkError, PeerKey, Refusal as WireRefusal,
    client_config, tls_connect,
};

use super::Hub;
use super::accept::Via;
use super::join::{self, Joins};
use super::store::{self, Row};
use super::writer::Refusal;

/// The default port of a machine's link (the pairing port of OV4b).
pub(super) const DEFAULT_PORT: u16 = 8097;
/// TCP connect timeout of a dial.
pub(super) const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// The advisory lock key of the dialer: `WRLK`, 1.
const LOCK_KEY: AdvisoryKey = AdvisoryKey::Two(0x5752_4c4b, 1);

/// One connection: a machine's address and its key.
#[derive(Clone, PartialEq, Eq, Hash)]
struct GroupKey {
    address: String,
    key: String,
}

struct Shared {
    rows: Mutex<Vec<Row>>,
    named: Mutex<Option<Uuid>>,
    kick: Notify,
}

struct Group {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `host[:port]` as a connect target, with the default port when none is typed.
pub(super) fn dial_target(address: &str) -> String {
    if address.parse::<SocketAddr>().is_ok() {
        return address.to_owned();
    }
    if let Ok(ip) = address.trim_matches(['[', ']']).parse::<IpAddr>() {
        return SocketAddr::new(ip, DEFAULT_PORT).to_string();
    }
    match address.rsplit_once(':') {
        Some((_, port)) if port.parse::<u16>().is_ok() => address.to_owned(),
        _ => format!("{address}:{DEFAULT_PORT}"),
    }
}

/// Takes the lock, dials while it is held, and tries for it again after losing it. Returns when
/// the hub is stopped.
pub(super) async fn run(hub: Arc<Hub>) {
    let mut stop = hub.stop.subscribe();
    loop {
        if *stop.borrow() {
            return;
        }
        match CompatLock::try_acquire(&hub.deps.db, LOCK_KEY).await {
            Ok(Some(lock)) => {
                if hold(&hub, lock, &mut stop).await {
                    return;
                }
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "taking the runner link dialer lock failed"),
        }
        tokio::select! {
            () = sleep(hub.timing.lock_retry) => {}
            _ = stop.changed() => {}
        }
    }
}

/// Dials while `lock` is granted to this process. Returns whether the hub was stopped (the lock
/// is then released) rather than the lock lost.
async fn hold(hub: &Arc<Hub>, mut lock: CompatLock, stop: &mut watch::Receiver<bool>) -> bool {
    hub.holder.store(true, Ordering::SeqCst);
    let mut groups: HashMap<GroupKey, Group> = HashMap::new();
    // OV4d2: the joiner runs with the lock too, so one process per database joins.
    let mut joins = Joins::default();
    let mut wake = hub.wake.subscribe();
    let mut check = interval(hub.timing.lock_check);
    check.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut tick = interval(hub.timing.refresh);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    reconcile(hub, &mut groups, false).await;
    join::reconcile(hub, &mut joins, false).await;
    let mut stopped = false;
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !matches!(lock.check().await, Ok(true)) {
                    break;
                }
            }
            _ = tick.tick() => {
                reconcile(hub, &mut groups, false).await;
                join::reconcile(hub, &mut joins, false).await;
            }
            changed = wake.changed() => {
                if changed.is_err() {
                    break;
                }
                reconcile(hub, &mut groups, true).await;
                join::reconcile(hub, &mut joins, true).await;
            }
            _ = stop.changed() => {
                stopped = true;
                break;
            }
        }
    }
    // The lock is lost (or the session is dead, or the hub stops): stop at once.
    hub.holder.store(false, Ordering::SeqCst);
    for (_, group) in groups.drain() {
        group.task.abort();
    }
    joins.abort_all(hub);
    hub.groups.store(0, Ordering::SeqCst);
    hub.dialed.close_all();
    if stopped {
        lock.release().await;
    } else {
        tracing::warn!("the runner link dialer lost its lock and stopped dialing");
    }
    stopped
}

fn group_key(row: &Row) -> Option<GroupKey> {
    Some(GroupKey {
        address: row.address.clone()?,
        key: row.public_key.clone(),
    })
}

/// Reads the pairings to dial and keeps one task per (address, key).
async fn reconcile(hub: &Arc<Hub>, groups: &mut HashMap<GroupKey, Group>, kick: bool) {
    let rows = match store::dial_rows(&hub.deps).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(?error, "reading the pairings to dial failed");
            return;
        }
    };
    let mut wanted: HashMap<GroupKey, Vec<Row>> = HashMap::new();
    for row in rows {
        if let Some(key) = group_key(&row) {
            wanted.entry(key).or_default().push(row);
        }
    }
    let gone: Vec<GroupKey> = groups
        .keys()
        .filter(|key| !wanted.contains_key(*key))
        .cloned()
        .collect();
    for key in gone {
        if let Some(group) = groups.remove(&key) {
            group.task.abort();
            // A pairing that is no longer dialed anywhere loses its link; one that moved to
            // another (address, key) keeps the link that group made.
            for row in lock(&group.shared.rows).iter() {
                if !wanted.values().flatten().any(|r| r.id == row.id) {
                    hub.end_link(row.id);
                }
            }
        }
    }
    for (key, rows) in wanted {
        if let Some(group) = groups.get(&key) {
            *lock(&group.shared.rows) = rows.clone();
            if kick {
                group.shared.kick.notify_one();
            }
            let named = *lock(&group.shared.named);
            sync_group(hub, &rows, named).await;
        } else {
            let shared = Arc::new(Shared {
                rows: Mutex::new(rows),
                named: Mutex::new(None),
                kick: Notify::new(),
            });
            let task = tokio::spawn(group_task(hub.clone(), key.clone(), shared.clone()));
            groups.insert(key, Group { shared, task });
        }
    }
    hub.groups.store(groups.len(), Ordering::SeqCst);
}

/// What a machine that named `named` tells about the other pairings of its address and key:
/// an ended one is told (it is no longer held); a live one is not named any more.
async fn sync_group(hub: &Arc<Hub>, rows: &[Row], named: Option<Uuid>) {
    let Some(named) = named else {
        return;
    };
    let ended: Vec<Uuid> = rows
        .iter()
        .filter(|r| r.is_ended() && r.end_told_at.is_none() && r.id != named)
        .map(|r| r.id)
        .collect();
    if let Err(error) = store::mark_told(&hub.deps, &ended).await {
        tracing::warn!(?error, "marking ended pairings as told failed");
    }
    for row in rows.iter().filter(|r| r.is_live() && r.id != named) {
        hub.set_state(row, "unknown_to_machine", None, None).await;
    }
}

fn backoff_for(hub: &Hub, rows: &[Row]) -> Backoff {
    if let Some((base, cap)) = hub.timing.backoff_millis {
        return Backoff::with_millis(base, cap, 60_000);
    }
    if rows.iter().any(Row::is_live) {
        Backoff::new(BackoffPreset::Live)
    } else {
        Backoff::new(BackoffPreset::Ended)
    }
}

/// One machine: dial, serve, and dial again with backoff until the group goes away.
async fn group_task(hub: Arc<Hub>, key: GroupKey, shared: Arc<Shared>) {
    let mut backoff = backoff_for(&hub, &lock(&shared.rows));
    loop {
        let started = Instant::now();
        let linked = attempt(&hub, &key, &shared).await;
        if linked {
            backoff.after_link(started.elapsed());
        }
        let delay = backoff.next_delay(&mut rand::thread_rng());
        tokio::select! {
            () = sleep(delay) => {}
            () = shared.kick.notified() => {}
        }
    }
}

/// Records `state` on every live pairing of the group.
async fn record_all(
    hub: &Arc<Hub>,
    shared: &Shared,
    state: &'static str,
    detail: Option<&str>,
    audited: bool,
) {
    let rows: Vec<Row> = lock(&shared.rows).clone();
    for row in rows.iter().filter(|r| r.is_live()) {
        let refusal = audited.then_some(Refusal {
            offered: None,
            update: None,
        });
        hub.set_state(row, state, detail.map(str::to_owned), refusal)
            .await;
    }
}

/// One dial. Returns whether a link was served (and has ended).
async fn attempt(hub: &Arc<Hub>, key: &GroupKey, shared: &Arc<Shared>) -> bool {
    let Ok(peer) = PeerKey::from_openssh(&key.key) else {
        record_all(hub, shared, "key_refused", Some("key"), false).await;
        return false;
    };
    let Ok(config) = client_config(hub.key.key(), peer.clone()) else {
        return false;
    };
    hub.dials.fetch_add(1, Ordering::SeqCst);
    let target = dial_target(&key.address);
    let tcp = match timeout(CONNECT_TIMEOUT, TcpStream::connect(&target)).await {
        Ok(Ok(tcp)) => tcp,
        Ok(Err(_)) => {
            record_all(hub, shared, "unreachable", Some("connect"), false).await;
            return false;
        }
        Err(_) => {
            record_all(hub, shared, "unreachable", Some("timeout"), false).await;
            return false;
        }
    };
    let _ = tcp.set_nodelay(true);
    let tls = match tls_connect(tcp, config, HANDSHAKE_TIMEOUT).await {
        Ok(tls) => tls,
        Err(error) => {
            failed(hub, shared, &error).await;
            return false;
        }
    };
    let via = Via::Dialer {
        address: key.address.clone(),
        key: peer.clone(),
    };
    match hub.run_link(tls, peer, via).await {
        Ok(link) => {
            let id = link.preface().pairing.parse::<Uuid>().ok();
            *lock(&shared.named) = id;
            let rows: Vec<Row> = lock(&shared.rows).clone();
            sync_group(hub, &rows, id).await;
            link.closed().await;
            *lock(&shared.named) = None;
            true
        }
        Err(LinkError::Refused(WireRefusal::PairingEnded { .. })) => {
            // Told: every ended pairing of this address and key is no longer held by the machine.
            let rows: Vec<Row> = lock(&shared.rows).clone();
            let ended: Vec<Uuid> = rows
                .iter()
                .filter(|r| r.is_ended() && r.end_told_at.is_none())
                .map(|r| r.id)
                .collect();
            if let Err(error) = store::mark_told(&hub.deps, &ended).await {
                tracing::warn!(?error, "marking ended pairings as told failed");
            }
            hub.wake();
            false
        }
        Err(LinkError::Refused(WireRefusal::PairingUnknown)) => {
            record_all(hub, shared, "unknown_to_machine", None, false).await;
            false
        }
        // `version_refused` was recorded with the pairing it names.
        Err(LinkError::Refused(WireRefusal::VersionUnsupported { .. })) => false,
        Err(error) => {
            failed(hub, shared, &error).await;
            false
        }
    }
}

/// Records a failed dial by what failed.
async fn failed(hub: &Arc<Hub>, shared: &Shared, error: &LinkError) {
    match error {
        LinkError::KeyRefused => record_all(hub, shared, "key_refused", Some("key"), true).await,
        LinkError::Tls(_) | LinkError::Alpn => {
            record_all(hub, shared, "key_refused", Some("tls"), true).await;
        }
        LinkError::Timeout => record_all(hub, shared, "unreachable", Some("timeout"), false).await,
        LinkError::Io(_) | LinkError::Closed => {
            record_all(hub, shared, "unreachable", Some("connect"), false).await;
        }
        _ => record_all(hub, shared, "unreachable", Some("protocol"), false).await,
    }
}
