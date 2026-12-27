//! Acknowledged session archives, independent of the driver and console tunnel.
//! Session bytes and their encoded representation must never be logged.

mod files;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, broadcast, mpsc, oneshot, watch},
    time::Instant,
};
use uuid::Uuid;

use crate::{Error, agent, protocol::DeferredMessage};

/// Maximum base64 characters per archive/restore part, leaving room for the JSON envelope.
pub const PART_BYTES: usize = 768 * 1024;
/// Maximum gzip size in production. Uncompressed session files remain on the volume.
pub const MAX_COMPRESSED_BYTES: usize = 32 * 1024 * 1024;

/// Session identity persisted for driver restarts, including Codex's late thread.started id.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Session {
    /// `claude`, `codex` or `opencode`.
    pub agent: String,
    /// Agent-native session/thread id.
    pub session_id: String,
}

impl Session {
    pub(crate) fn new(agent: &str, session_id: &str) -> Result<Self, Error> {
        if !matches!(agent, "claude" | "codex" | "opencode")
            || session_id.is_empty()
            || session_id.len() > 256
            || !session_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::Message("invalid agent session identity".into()));
        }
        Ok(Self {
            agent: agent.into(),
            session_id: session_id.into(),
        })
    }
}

/// Evidence G5 uses before deciding whether to create or resume an agent session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreResult {
    /// A matching local file already exists; no relay request was needed.
    Present,
    /// The archive was verified and published atomically.
    Restored,
    /// The control plane confirmed that no stored archive exists.
    NotFound,
    /// No complete answer within the caller's budget; absence is unconfirmed.
    TimedOut,
    /// Invalid content/path, storage failure or an explicit control-plane failure.
    Failed,
}

/// G5's tracking, recovery and final-flush integration points.
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Event>,
    tracked: watch::Sender<Option<Session>>,
    restore: Arc<Mutex<()>>,
}

pub(crate) enum Event {
    Track(Session, oneshot::Sender<Result<(), Error>>),
    Binding(String, Option<String>, oneshot::Sender<()>),
    Check(oneshot::Sender<()>),
    Restore(Session, Instant, oneshot::Sender<RestoreResult>),
    Flush(Instant, oneshot::Sender<bool>),
    Reconnect,
}

pub(crate) fn channel(root: &std::path::Path) -> Result<(Handle, mpsc::Receiver<Event>), Error> {
    let initial = files::load(root)?;
    let (tx, rx) = mpsc::channel(32);
    let (tracked, _) = watch::channel(initial);
    Ok((
        Handle {
            tx,
            tracked,
            restore: Arc::new(Mutex::new(())),
        },
        rx,
    ))
}

impl Handle {
    /// Current binding/driver identity, reloaded from home/.wrapt/session.json at startup.
    #[must_use]
    pub fn tracked(&self) -> Option<Session> {
        self.tracked.borrow().clone()
    }

    /// Record an agent-reported session before resuming/switching it. Publication is atomic,
    /// mode 0644, and owned by dev when running as root.
    ///
    /// # Errors
    /// Returns an error for an invalid identity, unavailable worker or failed record write.
    pub async fn track(&self, agent: &str, session_id: &str) -> Result<(), Error> {
        let session = Session::new(agent, session_id)?;
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Event::Track(session, tx))
            .await
            .map_err(|_| unavailable())?;
        rx.await.map_err(|_| unavailable())?
    }

    /// Find a local session, or request and verify its archive before G5 resumes the driver.
    /// Concurrent recoveries are serialized, and their entire wait uses the supplied budget.
    pub async fn restore_if_missing(
        &self,
        agent: &str,
        session_id: &str,
        timeout: Duration,
    ) -> RestoreResult {
        let Ok(session) = Session::new(agent, session_id) else {
            return RestoreResult::Failed;
        };
        // OpenCode keeps its sessions in its own database on this machine's volume and has no
        // archive (ADR-0118 OS5c-1): it is only the database that knows, so the driver tries the
        // session and starts a new one, saying so, when it is gone.
        if session.agent == "opencode" {
            return RestoreResult::Present;
        }
        let until = Instant::now() + timeout;
        let result = tokio::time::timeout_at(until, async {
            let _guard = self.restore.lock().await;
            let (tx, rx) = oneshot::channel();
            self.tx
                .send(Event::Restore(session, until, tx))
                .await
                .map_err(|_| ())?;
            rx.await.map_err(|_| ())
        })
        .await;
        match result {
            Ok(Ok(result)) => result,
            Ok(Err(())) => RestoreResult::Failed,
            Err(_) => RestoreResult::TimedOut,
        }
    }

    /// Recheck now, in addition to the periodic timer (useful at process boundaries).
    pub async fn check(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Event::Check(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// Recheck the stopped agent's final file and wait for storage until an absolute deadline.
    /// False means unconfirmed or oversized; callers must still scrub credentials.
    pub async fn flush_until(&self, until: Instant) -> bool {
        tokio::time::timeout_at(until, async {
            let (tx, rx) = oneshot::channel();
            self.tx.send(Event::Flush(until, tx)).await.ok()?;
            rx.await.ok()
        })
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
    }

    pub(crate) async fn binding(&self, agent: String, session_id: Option<String>) {
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(Event::Binding(agent, session_id, tx))
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
    }

    pub(crate) async fn reconnected(&self) {
        let _ = self.tx.send(Event::Reconnect).await;
    }
}

fn unavailable() -> Error {
    Error::Message("session archive service unavailable".into())
}

struct Pending {
    id: Uuid,
    session: Session,
    path: String,
    sha256: String,
    content: String,
    retry: bool,
}

struct Restore {
    session: Session,
    until: Instant,
    reply: oneshot::Sender<RestoreResult>,
    chunks: Option<Chunks>,
}

// No Debug: this structure holds session content received from the relay.
#[derive(Deserialize)]
struct Part {
    path: String,
    sha256: String,
    part: usize,
    parts: usize,
    content_b64: String,
}
struct Chunks {
    path: String,
    sha256: String,
    parts: usize,
    bytes: usize,
    content: BTreeMap<usize, String>,
}

impl Chunks {
    fn insert(&mut self, part: Part, max: usize) -> Result<(), ()> {
        if part.path != self.path || part.sha256 != self.sha256 || part.parts != self.parts {
            return Err(());
        }
        if let Some(old) = self.content.get(&part.part) {
            return if *old == part.content_b64 {
                Ok(())
            } else {
                Err(())
            };
        }
        self.bytes = self.bytes.saturating_add(part.content_b64.len());
        if self.bytes > max {
            return Err(());
        }
        self.content.insert(part.part, part.content_b64);
        Ok(())
    }
}

struct Worker {
    agent: agent::Handle,
    root: PathBuf,
    tracked: watch::Sender<Option<Session>>,
    acknowledged: HashMap<Session, String>,
    pending: Option<Pending>,
    warned: HashSet<String>,
    restore: Option<Restore>,
    flush: Vec<(Instant, oneshot::Sender<bool>)>,
    confirmed: bool,
    max: usize,
}

pub(crate) async fn run(
    agent: agent::Handle,
    root: PathBuf,
    config: agent::Config,
    mut rx: mpsc::Receiver<Event>,
    mut deferred: broadcast::Receiver<DeferredMessage>,
) {
    let tracked = agent.archive().tracked.clone();
    let mut w = Worker {
        agent,
        root,
        tracked,
        acknowledged: HashMap::new(),
        pending: None,
        warned: HashSet::new(),
        restore: None,
        flush: Vec::new(),
        confirmed: true,
        max: config.archive_max_bytes,
    };
    let mut tick = tokio::time::interval(config.archive_interval.max(Duration::from_millis(1)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let wake = w
            .restore
            .as_ref()
            .map(|r| r.until)
            .into_iter()
            .chain(w.flush.iter().map(|(until, _)| *until))
            .min()
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(86400));
        tokio::select! {
            biased;
            message = deferred.recv() => match message {
                Ok(message) => w.message(message.message).await,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if let Some(r) = &mut w.restore {
                        r.chunks = None;
                        let session = r.session.clone();
                        // Drop this incomplete burst before asking again, within its deadline.
                        deferred = deferred.resubscribe();
                        w.need_restore(&session);
                    }
                    if let Some(p) = &mut w.pending {p.retry = true;}
                },
                Err(broadcast::error::RecvError::Closed) => return,
            },
            event = rx.recv() => match event {
                Some(Event::Track(session, reply)) => {let _ = reply.send(w.track(session).await);},
                Some(Event::Binding(agent, session, done)) => {
                    if let Some(id) = session {
                        if let Ok(session) = Session::new(&agent, &id)
                            && w.track(session).await.is_err() {tracing::warn!("session record could not be written");}
                    } else if w.tracked.borrow().as_ref().is_some_and(|s| s.agent != agent) {
                        w.tracked.send_replace(None); w.pending = None;
                    }
                    let _ = done.send(());
                },
                Some(Event::Check(done)) => {w.check().await; let _ = done.send(());},
                Some(Event::Restore(session, until, reply)) => w.begin_restore(session, until, reply).await,
                Some(Event::Flush(until, reply)) => {
                    let ready = tokio::time::timeout_at(until, w.check()).await.unwrap_or(false);
                    if ready || w.pending.is_none() {let _ = reply.send(ready);}
                    else if until > Instant::now() {
                        w.flush.push((until, reply));
                    }
                },
                Some(Event::Reconnect) => {
                    w.send_pending();
                    if let Some(r) = &w.restore {w.need_restore(&r.session);}
                },
                None => return,
            },
            _ = tick.tick() => {w.check().await;},
            () = tokio::time::sleep_until(wake) => {},
        }
        if w.restore
            .as_ref()
            .is_some_and(|r| r.until <= Instant::now() || r.reply.is_closed())
        {
            w.finish_restore(RestoreResult::TimedOut);
        }
        let settled = w.pending.is_none();
        let mut waiting = Vec::new();
        for (until, reply) in w.flush.drain(..) {
            if settled || until <= Instant::now() {
                let _ = reply.send(settled && w.confirmed);
            } else {
                waiting.push((until, reply));
            }
        }
        w.flush = waiting;
    }
}

impl Worker {
    async fn track(&mut self, session: Session) -> Result<(), Error> {
        let root = self.root.clone();
        let next = session.clone();
        tokio::task::spawn_blocking(move || files::record(&root, &next)).await??;
        if self.tracked.borrow().as_ref() != Some(&session) {
            self.pending = None;
        }
        self.tracked.send_replace(Some(session));
        Ok(())
    }

    // Returns true only when there is nothing new to store. Disk/gzip work never blocks Tokio.
    async fn check(&mut self) -> bool {
        let ready = self.inspect().await;
        // A pending archive survives disappearance or an unreadable volume copy, too.
        if self.pending.as_ref().is_some_and(|p| p.retry) {
            self.send_pending();
        }
        self.confirmed = ready;
        ready
    }

    async fn inspect(&mut self) -> bool {
        let Some(session) = self.tracked.borrow().clone() else {
            return true;
        };
        let root = self.root.clone();
        let next = session.clone();
        let max = self.max;
        let redactor = self.agent.redactor.clone();
        let snapshot =
            tokio::task::spawn_blocking(move || files::snapshot(&root, &next, max, &redactor))
                .await;
        let snapshot = match snapshot {
            Ok(Ok(Some(snapshot))) => snapshot,
            Ok(Ok(None)) => return self.pending.is_none(),
            _ => {
                tracing::warn!("session archive could not be read");
                return false;
            }
        };
        if self.acknowledged.get(&session) == Some(&snapshot.sha256) {
            self.pending = None;
            return true;
        }
        if snapshot.bytes > self.max {
            self.pending = None;
            if self.warned.insert(snapshot.sha256) {
                let _ = self.agent.outbox.push(json!({"event_id":Uuid::new_v4(),"at":crate::now().to_string(),"origin":"system","kind":"system",
                    "data":{"code":"archive.too_large","session_id":session.session_id,"bytes":snapshot.bytes}}));
            }
            return false;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.session == session && p.sha256 == snapshot.sha256)
        {
            return false;
        }
        self.pending = Some(Pending {
            id: Uuid::new_v4(),
            session,
            path: snapshot.path,
            sha256: snapshot.sha256,
            content: STANDARD.encode(snapshot.gzip),
            retry: false,
        });
        self.send_pending();
        false
    }

    fn send_pending(&mut self) {
        let Some(p) = &mut self.pending else {
            return;
        };
        let parts = p.content.len().div_ceil(PART_BYTES);
        p.retry = false;
        for (part, slice) in p.content.as_bytes().chunks(PART_BYTES).enumerate() {
            // Standard base64 is ASCII, and slicing never splits a UTF-8 code point.
            let content = std::str::from_utf8(slice).unwrap_or_default();
            let message = json!({"t":"archive","id":p.id,"agent":p.session.agent,"session_id":p.session.session_id,
                "path":p.path,"sha256":p.sha256,"part":part,"parts":parts,"content_b64":content});
            if self.agent.send_relay(message).is_err() {
                p.retry = true;
                break;
            }
        }
    }

    async fn begin_restore(
        &mut self,
        session: Session,
        until: Instant,
        reply: oneshot::Sender<RestoreResult>,
    ) {
        if reply.is_closed() || until <= Instant::now() {
            return;
        }
        let root = self.root.clone();
        let next = session.clone();
        match tokio::task::spawn_blocking(move || files::discover(&root, &next)).await {
            Ok(Ok(Some(_))) => {
                let _ = reply.send(RestoreResult::Present);
            }
            Ok(Ok(None)) => {
                self.finish_restore(RestoreResult::Failed);
                self.need_restore(&session);
                self.restore = Some(Restore {
                    session,
                    until,
                    reply,
                    chunks: None,
                });
            }
            _ => {
                let _ = reply.send(RestoreResult::Failed);
            }
        }
    }

    fn need_restore(&self, session: &Session) {
        let _ = self.agent.send_relay(
            json!({"t":"need_restore","agent":session.agent,"session_id":session.session_id}),
        );
    }

    fn finish_restore(&mut self, result: RestoreResult) {
        if let Some(r) = self.restore.take() {
            let _ = r.reply.send(result);
        }
    }

    async fn message(&mut self, message: Value) {
        if message["t"] == "archive_ack" {
            if self.pending.as_ref().is_some_and(|p| {
                message["id"]
                    .as_str()
                    .is_some_and(|id| Uuid::parse_str(id).ok() == Some(p.id))
            }) {
                if message["result"] == "stored" {
                    if let Some(p) = self.pending.take() {
                        self.acknowledged.insert(p.session, p.sha256);
                        self.confirmed = true;
                    }
                } else if message["result"] == "failed"
                    && let Some(p) = &mut self.pending
                {
                    p.retry = true;
                }
            }
            return;
        }
        let Some(r) = &mut self.restore else {
            return;
        };
        if r.until <= Instant::now() || r.reply.is_closed() {
            self.finish_restore(RestoreResult::TimedOut);
            return;
        }
        if message["agent"] != r.session.agent || message["session_id"] != r.session.session_id {
            return;
        }
        if message["t"] == "restore_unavailable" {
            let result = if message["reason"] == "none" {
                RestoreResult::NotFound
            } else {
                RestoreResult::Failed
            };
            self.finish_restore(result);
            return;
        }
        let Ok(part) = serde_json::from_value::<Part>(message) else {
            self.finish_restore(RestoreResult::Failed);
            return;
        };
        let max_encoded = self.max.div_ceil(3).saturating_mul(4);
        if part.parts == 0
            || part.parts > max_encoded
            || part.part >= part.parts
            || part.content_b64.is_empty()
            || part.content_b64.len() > PART_BYTES
            || part.sha256.len() != 64
            || !part
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !files::valid_path(&r.session, &part.path)
        {
            self.finish_restore(RestoreResult::Failed);
            return;
        }
        let chunks = r.chunks.get_or_insert_with(|| Chunks {
            path: part.path.clone(),
            sha256: part.sha256.clone(),
            parts: part.parts,
            bytes: 0,
            content: BTreeMap::new(),
        });
        if chunks.insert(part, max_encoded).is_err() {
            self.finish_restore(RestoreResult::Failed);
            return;
        }
        if chunks.content.len() != chunks.parts {
            return;
        }
        let Some(r) = self.restore.take() else {
            return;
        };
        let Some(chunks) = r.chunks else {
            return;
        };
        let root = self.root.clone();
        let session = r.session.clone();
        let hash = chunks.sha256.clone();
        let max = self.max;
        let result =
            tokio::task::spawn_blocking(move || files::restore(&root, &session, chunks, max)).await;
        let result = if matches!(result, Ok(Ok(()))) {
            if self
                .pending
                .as_ref()
                .is_some_and(|p| p.session == r.session)
            {
                self.pending = None;
            }
            self.acknowledged.insert(r.session, hash);
            RestoreResult::Restored
        } else {
            RestoreResult::Failed
        };
        let _ = r.reply.send(result);
    }
}

/// Locate the native session file with the archive's validated path rules.
pub(crate) async fn session_file(
    root: std::path::PathBuf,
    agent: &str,
    id: &str,
) -> Result<Option<std::path::PathBuf>, Error> {
    let session = Session::new(agent, id)?;
    tokio::task::spawn_blocking(move || files::discover(&root, &session))
        .await?
        .map_err(Error::from)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::{io::Write, os::unix::fs::MetadataExt};

    #[tokio::test]
    async fn lagged_restore_discards_partial_chunks_and_requests_again() {
        let dir = tempfile::Builder::new()
            .prefix("arl")
            .tempdir_in("/tmp")
            .unwrap();
        let settings = crate::Settings {
            run_dir: dir.path().join("run"),
            data_root: dir.path().join("data"),
            credentials_file: dir.path().join("credentials.env"),
            codex_auth_path: dir.path().join("auth.json"),
            mcp_listen: "127.0.0.1:0".parse().unwrap(),
            socket_group: std::fs::metadata(dir.path()).unwrap().gid().to_string(),
            ..crate::Settings::default()
        };
        let service = agent::Service::start(settings.clone(), crate::State::default())
            .await
            .unwrap();
        let stream = tokio::net::UnixStream::connect(settings.run_dir.join("control.sock"))
            .await
            .unwrap();
        let mut lines = crate::socket::LineReader::new(tokio::io::BufReader::new(stream));
        async fn need_restore(
            lines: &mut crate::socket::LineReader<tokio::io::BufReader<tokio::net::UnixStream>>,
        ) {
            loop {
                let bytes = lines.next_line().await.unwrap().unwrap();
                let v: Value = serde_json::from_slice(&bytes).unwrap();
                if v["t"] == "need_restore" {
                    return;
                }
            }
        }
        // A separate worker with a deliberately tiny ring makes lag deterministic on every OS.
        let (handle, events) = channel(&settings.data_root).unwrap();
        let (deferred, incoming) = broadcast::channel(2);
        let worker = tokio::spawn(run(
            service.handle.clone(),
            settings.data_root.clone(),
            agent::Config::default(),
            events,
            incoming,
        ));
        let restore = handle.clone();
        let mut result = tokio::spawn(async move {
            restore
                .restore_if_missing("claude", "original-session", Duration::from_secs(5))
                .await
        });
        need_restore(&mut lines).await;
        let content = b"fictional original conversation\n";
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(content).unwrap();
        let encoded = STANDARD.encode(gz.finish().unwrap());
        let path = "projects/-workspace/original-session.jsonl";
        let part = |part, text: &str| DeferredMessage {
            message: json!({"t":"restore_session","agent":"claude","session_id":"original-session","path":path,"sha256":format!("{:x}",sha2::Sha256::digest(content)),"part":part,"parts":2,"content_b64":text}),
        };
        use sha2::Digest;
        let middle = encoded.len() / 2;
        // Poison the partial assembly. A retry must clear it, even for the same metadata.
        assert!(deferred.send(part(0, "AAAA")).is_ok());
        handle.check().await;
        // No await: the worker cannot run until the broadcast receiver has definitely lagged.
        for _ in 0..8 {
            assert!(
                deferred
                    .send(DeferredMessage {
                        message: json!({"t":"archive_ack","id":Uuid::new_v4(),"result":"stored"})
                    })
                    .is_ok()
            );
        }
        tokio::select! {
            ()=need_restore(&mut lines)=>{},
            got=&mut result=>panic!("lag must re-request the restore, got {:?}",got.unwrap()),
        }
        assert!(deferred.send(part(0, &encoded[..middle])).is_ok());
        assert!(deferred.send(part(1, &encoded[middle..])).is_ok());
        assert_eq!(result.await.unwrap(), RestoreResult::Restored);
        assert_eq!(
            std::fs::read(settings.data_root.join("home/.claude").join(path)).unwrap(),
            content
        );
        worker.abort();
        let _ = worker.await;
        service.shutdown().await;
    }
}
