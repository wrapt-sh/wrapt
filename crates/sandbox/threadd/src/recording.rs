//! Output-only asciicast recordings, bounded on-disk spooling and tmux FIFO capture.

mod capture;
mod spool;
mod upload;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::time::Instant;
use wrapt_tunnel_api::asciicast::{EventWriter, Header};
use wrapt_tunnel_api::proto::{RecordingAck, RecordingMeta};
use wrapt_tunnel_api::timing::{
    RECORDING_CHUNK_BYTES, RECORDING_CHUNK_INTERVAL, RECORDING_SPOOL_BYTES,
};

use crate::{Error, Pane};
pub use capture::RecorderHandle;
pub(crate) use capture::Service;
use spool::Spool;
pub use spool::SpoolChunk;

/// Recording limits. Production uses the shared tunnel-api constants; tests can use smaller limits.
#[derive(Debug, Clone)]
pub struct Config {
    /// Runtime directory containing `rec/` FIFOs and the `spool/` tmpfs directory.
    pub run_dir: PathBuf,
    /// Maximum time an open chunk stays buffered.
    pub chunk_interval: Duration,
    /// Flush threshold in uncompressed asciicast bytes (events are never split).
    pub chunk_bytes: usize,
    /// Maximum total gzip and metadata bytes, including retained rejected evidence.
    pub spool_bytes: usize,
}

impl Config {
    /// The production limits for `settings`: its run directory and, when set, its spool cap
    /// (`--recording-spool-mib`).
    #[must_use]
    pub fn for_settings(settings: &crate::Settings) -> Self {
        let mut config = Self {
            run_dir: settings.run_dir.clone(),
            ..Self::default()
        };
        if let Some(mib) = settings.recording_spool_mib {
            config.spool_bytes = usize::try_from(mib)
                .unwrap_or(usize::MAX)
                .saturating_mul(1024 * 1024);
        }
        config
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            run_dir: "/run/wrapt/threadd".into(),
            chunk_interval: RECORDING_CHUNK_INTERVAL,
            chunk_bytes: RECORDING_CHUNK_BYTES,
            spool_bytes: RECORDING_SPOOL_BYTES,
        }
    }
}

struct Active {
    id: String,
    pane: Pane,
    writer: EventWriter<Vec<u8>>,
    began: Instant,
    chunk_at: Instant,
    chunk_unix_ms: i64,
    seq: u64,
}

impl Active {
    fn new(thread: &str, pane: Pane, gap: usize) -> Result<Self, Error> {
        let wall = crate::now();
        let id = uuid::Uuid::new_v7(uuid::Timestamp::from_unix(
            uuid::NoContext,
            u64::try_from(wall.as_second()).unwrap_or_default(),
            u32::try_from(wall.subsec_nanosecond()).unwrap_or_default(),
        ));
        let mut writer = EventWriter::new(
            Vec::new(),
            &Header {
                width: pane.cols,
                height: pane.rows,
                timestamp: wall.as_second(),
                env: BTreeMap::from([("TERM".into(), "xterm-256color".into())]),
                title: format!("{thread} {} {}", pane.window, pane.id),
            },
        )?;
        if gap > 0 {
            writer.marker(Duration::ZERO, &format!("recording gap: {gap} bytes lost"))?;
        }
        let now = Instant::now();
        Ok(Self {
            id: id.to_string(),
            pane,
            writer,
            began: now,
            chunk_at: now,
            chunk_unix_ms: wall.as_millisecond(),
            seq: 0,
        })
    }

    fn meta(&self, thread: &str) -> RecordingMeta {
        RecordingMeta {
            recording_id: self.id.clone(),
            thread_key: thread.into(),
            window: window_component(&self.pane.window),
            pane: self.pane.id.clone(),
            seq: self.seq,
            started_at_unix_ms: self.chunk_unix_ms,
            ended_at_unix_ms: crate::now().as_millisecond().max(self.chunk_unix_ms),
            sha256: Vec::new(),
            width: self.pane.cols,
            height: self.pane.rows,
        }
    }
}

// The core uses metadata.window verbatim in its immutable object key. Escape UTF-8 bytes
// (including '%' itself) so names such as feature/api and feature%2Fapi stay distinct.
// Keep the original name in the asciicast title. The reserved '~' prefix also separates
// empty/hashed names from every normally encoded name under the core's 200-byte limit.
fn window_component(name: &str) -> String {
    let encoded: String = name
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._ ".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    if encoded.is_empty() {
        "~empty".into()
    } else if matches!(encoded.as_str(), "." | "..") {
        encoded.replace('.', "%2E")
    } else if encoded.len() > 200 {
        format!("~sha256-{:x}", Sha256::digest(name.as_bytes()))
    } else {
        encoded
    }
}

/// Deterministic recorder engine, also usable with an in-process capture source or test sink.
/// Keep one engine for a daemon's lifetime: writers retain elapsed times and incomplete UTF-8
/// across gzip members. Successful storage acknowledgements remove chunks; permanent
/// rejections quarantine the recording as retained evidence under the same size limit.
pub struct Recorder {
    config: Config,
    thread: String,
    active: BTreeMap<String, Active>,
    activity: BTreeMap<String, Instant>,
    gaps: BTreeMap<String, usize>,
    spool: Spool,
}

impl Recorder {
    /// Opens a recorder and reloads unacknowledged chunks from its runtime directory.
    ///
    /// # Errors
    /// Returns invalid limits, filesystem errors or corrupt spool metadata.
    pub fn new(thread_key: &str, config: Config) -> Result<Self, Error> {
        if config.chunk_interval.is_zero() || config.chunk_bytes == 0 || config.spool_bytes == 0 {
            return Err(Error::Message("recording limits must be positive".into()));
        }
        let spool = Spool::open(&config.run_dir.join("spool"))?;
        let mut recorder = Self {
            config,
            thread: thread_key.into(),
            active: BTreeMap::new(),
            activity: BTreeMap::new(),
            gaps: BTreeMap::new(),
            spool,
        };
        recorder.enforce_limit()?;
        Ok(recorder)
    }

    /// Begins a new recording for a previously unseen pane. Existing panes are updated.
    ///
    /// # Errors
    /// Returns an asciicast or spool write error.
    pub fn add_pane(&mut self, pane: Pane) -> Result<(), Error> {
        if self.active.contains_key(&pane.id) {
            return self.update_pane(pane);
        }
        let gap = self.gaps.remove(&pane.id).unwrap_or_default();
        self.active
            .insert(pane.id.clone(), Active::new(&self.thread, pane, gap)?);
        Ok(())
    }

    /// Appends only bytes read from a pane's output FIFO, never viewer input.
    ///
    /// # Errors
    /// Returns an error for a missing pane or a spool write failure.
    pub fn output(&mut self, pane: &str, bytes: &[u8]) -> Result<(), Error> {
        self.get(pane)?;
        if !bytes.is_empty() {
            self.activity.insert(pane.into(), Instant::now());
        }
        // Bound each event even for a large caller buffer; EventWriter carries split UTF-8.
        let step = (self.config.chunk_bytes / 8).clamp(1, 16 * 1024);
        for bytes in bytes.chunks(step) {
            let active = self.get(pane)?;
            active.writer.output(active.began.elapsed(), bytes)?;
            self.flush_large(pane)?;
        }
        Ok(())
    }

    /// Records size changes from the control-mode pane snapshot. Renames update metadata.
    ///
    /// # Errors
    /// Returns an error for an unknown pane or a spool write failure.
    pub fn update_pane(&mut self, pane: Pane) -> Result<(), Error> {
        // D11 binds a recording's window on first registration. A rename gets a fresh header
        // rather than sending later chunks with a conflicting binding to the gateway.
        if self.get(&pane.id)?.pane.window != pane.window {
            self.remove_pane(&pane.id)?;
            return self.add_pane(pane);
        }
        let active = self.get(&pane.id)?;
        if active.pane.cols != pane.cols || active.pane.rows != pane.rows {
            active
                .writer
                .resize(active.began.elapsed(), pane.cols, pane.rows)?;
        }
        let id = pane.id.clone();
        active.pane = pane;
        self.flush_large(&id)
    }

    /// Adds an audit marker to one pane (`Some`) or every live pane (`None`), for AG6c.
    ///
    /// # Errors
    /// Returns an error for an unknown explicit pane or a spool write failure.
    pub fn mark(&mut self, pane: Option<&str>, label: &str) -> Result<(), Error> {
        let targets = pane.map_or_else(
            || self.active.keys().cloned().collect(),
            |id| vec![id.into()],
        );
        for id in targets {
            let active = self.get(&id)?;
            active.writer.marker(active.began.elapsed(), label)?;
            self.flush_large(&id)?;
        }
        Ok(())
    }

    /// Last observed output, using monotonic time for AG6c's idle detection.
    #[must_use]
    pub fn last_activity(&self, pane: &str) -> Option<Instant> {
        self.activity.get(pane).copied()
    }

    /// Closes chunks that reached their configured age; empty post-header chunks are omitted.
    ///
    /// # Errors
    /// Returns a spool write error.
    pub fn tick(&mut self) -> Result<(), Error> {
        let due: Vec<_> = self
            .active
            .iter()
            .filter(|(_, a)| a.chunk_at.elapsed() >= self.config.chunk_interval)
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            self.flush_pane(&id)?;
        }
        Ok(())
    }

    /// Flushes each open chunk while retaining its writer's UTF-8 and elapsed-time state.
    ///
    /// # Errors
    /// Returns a spool write error.
    pub fn flush(&mut self) -> Result<(), Error> {
        for id in self.active.keys().cloned().collect::<Vec<_>>() {
            self.flush_pane(&id)?;
        }
        Ok(())
    }

    /// Ends a disappeared pane, replacing a final incomplete UTF-8 character before flushing.
    ///
    /// # Errors
    /// Returns a spool write error.
    pub fn remove_pane(&mut self, pane: &str) -> Result<(), Error> {
        if let Some(active) = self.active.remove(pane) {
            let meta = active.meta(&self.thread);
            let bytes = active.writer.finish()?;
            if !bytes.is_empty() {
                self.spool.push(meta, &bytes)?;
            }
            self.enforce_limit()?;
        }
        Ok(())
    }

    /// Final flush for shutdown, suspend or finish. No new panes are created.
    ///
    /// # Errors
    /// Returns a spool write error.
    pub fn finish(&mut self) -> Result<(), Error> {
        for id in self.active.keys().cloned().collect::<Vec<_>>() {
            self.remove_pane(&id)?;
        }
        Ok(())
    }

    /// Complete pending spool snapshot, ordered by creation and by sequence within a recording.
    #[must_use]
    pub fn pending(&self) -> Vec<SpoolChunk> {
        self.spool.chunks()
    }

    /// Total gzip and metadata bytes, including retained rejected evidence.
    #[must_use]
    pub fn spool_bytes(&self) -> usize {
        self.spool.bytes()
    }

    /// Deletes acknowledged chunks, or quarantines permanently rejected recordings.
    ///
    /// # Errors
    /// Returns a spool I/O error. Retry and unknown acknowledgements are harmless.
    pub fn acknowledge(&mut self, ack: &RecordingAck) -> Result<(), Error> {
        if ack.ok {
            self.spool.acknowledge(&ack.recording_id, ack.seq)?;
        } else if !ack.retry {
            self.spool.reject(&ack.recording_id, ack.seq)?;
        }
        Ok(())
    }

    fn get(&mut self, pane: &str) -> Result<&mut Active, Error> {
        self.active
            .get_mut(pane)
            .ok_or_else(|| Error::Message(format!("pane {pane} is not recording")))
    }

    fn flush_large(&mut self, pane: &str) -> Result<(), Error> {
        if self.get(pane)?.writer.get_ref().len() >= self.config.chunk_bytes {
            self.flush_pane(pane)?;
        }
        Ok(())
    }

    fn flush_pane(&mut self, pane: &str) -> Result<(), Error> {
        let thread = self.thread.clone();
        let active = self.get(pane)?;
        if active.writer.get_ref().is_empty() {
            return Ok(());
        }
        let meta = active.meta(&thread);
        // Keep the writer buffer until the gzip and its metadata are safely in the spool.
        self.spool.push(
            meta,
            self.active
                .get(pane)
                .map_or(&[], |a| a.writer.get_ref().as_slice()),
        )?;
        let active = self.get(pane)?;
        active.writer.get_mut().clear();
        active.seq += 1;
        active.chunk_at = Instant::now();
        active.chunk_unix_ms = crate::now().as_millisecond();
        self.enforce_limit()
    }

    fn enforce_limit(&mut self) -> Result<(), Error> {
        let losses = self.spool.enforce(self.config.spool_bytes)?;
        for (pane, lost) in losses {
            if let Some(active) = self.active.remove(&pane) {
                let lost = lost.saturating_add(active.writer.get_ref().len());
                self.active
                    .insert(pane, Active::new(&self.thread, active.pane, lost)?);
            } else {
                *self.gaps.entry(pane).or_default() += lost;
            }
        }
        Ok(())
    }
}
