//! Immutable gzip members and persisted protobuf metadata. Headers are pinned during eviction.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::{Compression, write::GzEncoder};
use prost::Message;
use sha2::{Digest, Sha256};
use wrapt_tunnel_api::proto::RecordingMeta;

use crate::Error;

/// An immutable chunk retained in the recording spool.
#[derive(Debug, Clone)]
pub struct SpoolChunk {
    /// Metadata sent with RECORDING Open, including the digest of the gzip member.
    pub meta: RecordingMeta,
    /// Path of the gzipped bytes in the daemon's tmpfs spool.
    pub path: PathBuf,
    /// Compressed payload size.
    pub bytes: usize,
    storage_bytes: usize,
    rejected: bool,
}

pub(super) struct Spool {
    dir: PathBuf,
    chunks: VecDeque<SpoolChunk>,
    bytes: usize,
}

impl Spool {
    pub fn open(dir: &Path) -> Result<Self, Error> {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let mut chunks = Vec::new();
        let rejected_dir = dir.join("rejected");
        for (directory, rejected) in [(dir, false), (rejected_dir.as_path(), true)] {
            let entries = match std::fs::read_dir(directory) {
                Ok(entries) => entries,
                Err(error) if rejected && error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            for entry in entries {
                let path = entry?.path();
                if path.extension().is_none_or(|e| e != "meta") {
                    continue;
                }
                let encoded = std::fs::read(&path)?;
                let meta = RecordingMeta::decode(encoded.as_slice()).map_err(|e| {
                    Error::Message(format!("invalid recording spool metadata: {e}"))
                })?;
                let path = path.with_extension("gz");
                match std::fs::metadata(&path) {
                    Ok(metadata) => {
                        let bytes = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
                        chunks.push(SpoolChunk {
                            meta,
                            path,
                            bytes,
                            storage_bytes: bytes.saturating_add(encoded.len()),
                            rejected,
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        // A crash between the two quarantine renames leaves metadata at the
                        // old location. Finish that move before scanning the rejected area.
                        if !rejected && let Some(name) = path.file_name() {
                            let retained = rejected_dir.join(name);
                            if retained.is_file() {
                                std::fs::rename(
                                    path.with_extension("meta"),
                                    retained.with_extension("meta"),
                                )?;
                                continue;
                            }
                        }
                        std::fs::remove_file(path.with_extension("meta"))?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        chunks.sort_by(|a, b| {
            (a.meta.ended_at_unix_ms, &a.meta.recording_id, a.meta.seq).cmp(&(
                b.meta.ended_at_unix_ms,
                &b.meta.recording_id,
                b.meta.seq,
            ))
        });
        let bytes = chunks.iter().map(|c| c.storage_bytes).sum();
        let rejected_ids: BTreeSet<_> = chunks
            .iter()
            .filter(|c| c.rejected)
            .map(|c| c.meta.recording_id.clone())
            .collect();
        let mut spool = Self {
            dir: dir.into(),
            chunks: chunks.into(),
            bytes,
        };
        // A rejected prefix also fences suffix chunks left in pending if shutdown
        // interrupted quarantine between chunks. Never retry a headerless recording.
        for id in rejected_ids {
            if let Some(seq) = spool
                .chunks
                .iter()
                .find(|c| !c.rejected && c.meta.recording_id == id)
                .map(|c| c.meta.seq)
            {
                spool.reject(&id, seq)?;
            }
        }
        Ok(spool)
    }

    pub fn push(&mut self, mut meta: RecordingMeta, plain: &[u8]) -> Result<(), Error> {
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(plain)?;
        let gzip = gzip.finish()?;
        meta.sha256 = Sha256::digest(&gzip).to_vec();
        // A rejected header makes the entire recording unpublishable. Retain subsequent
        // chunks alongside it, instead of ever uploading a headerless suffix.
        let rejected = self
            .chunks
            .iter()
            .any(|c| c.rejected && c.meta.recording_id == meta.recording_id);
        let directory = if rejected {
            self.dir.join("rejected")
        } else {
            self.dir.clone()
        };
        let path = directory.join(format!("{}.{:020}.cast.gz", meta.recording_id, meta.seq));
        let staging = path.with_extension("tmp");
        std::fs::write(&staging, &gzip)?;
        std::fs::rename(&staging, &path)?;
        let metadata = path.with_extension("meta");
        let staging = path.with_extension("meta.tmp");
        let encoded = meta.encode_to_vec();
        std::fs::write(&staging, &encoded)?;
        std::fs::rename(staging, metadata)?;
        let storage_bytes = gzip.len() + encoded.len();
        self.bytes += storage_bytes;
        self.chunks.push_back(SpoolChunk {
            meta,
            path,
            bytes: gzip.len(),
            storage_bytes,
            rejected,
        });
        Ok(())
    }

    pub fn chunks(&self) -> Vec<SpoolChunk> {
        // Wall time can move backwards. Preserve recording creation order, but sequence is
        // authoritative within a recording, including after a spool reload.
        let mut order = BTreeMap::new();
        for (index, chunk) in self.chunks.iter().enumerate() {
            order.entry(&chunk.meta.recording_id).or_insert(index);
        }
        let mut chunks: Vec<_> = self
            .chunks
            .iter()
            .filter(|c| !c.rejected)
            .cloned()
            .collect();
        chunks.sort_by_key(|c| (order[&c.meta.recording_id], c.meta.seq));
        chunks
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn acknowledge(&mut self, id: &str, seq: u64) -> Result<(), Error> {
        if let Some(index) = self
            .chunks
            .iter()
            .position(|c| !c.rejected && c.meta.recording_id == id && c.meta.seq == seq)
        {
            self.remove(index)?;
        }
        Ok(())
    }

    pub fn reject(&mut self, id: &str, seq: u64) -> Result<(), Error> {
        if !self
            .chunks
            .iter()
            .any(|c| !c.rejected && c.meta.recording_id == id && c.meta.seq == seq)
        {
            return Ok(());
        }
        let directory = self.dir.join("rejected");
        std::fs::create_dir_all(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        }
        for chunk in self
            .chunks
            .iter_mut()
            .filter(|c| !c.rejected && c.meta.recording_id == id)
        {
            let name = chunk
                .path
                .file_name()
                .ok_or_else(|| Error::Message("recording spool filename missing".into()))?;
            let retained = directory.join(name);
            // Payload first; open() repairs the metadata move if the daemon stops here.
            if !retained.exists() {
                std::fs::rename(&chunk.path, &retained)?;
            }
            std::fs::rename(
                chunk.path.with_extension("meta"),
                retained.with_extension("meta"),
            )?;
            chunk.path = retained;
            chunk.rejected = true;
        }
        tracing::warn!(
            recording_id = id,
            seq,
            reason = "permanent gateway rejection (retry=false)",
            "recording retained in rejected spool"
        );
        Ok(())
    }

    pub fn enforce(&mut self, limit: usize) -> Result<BTreeMap<String, usize>, Error> {
        let mut losses = BTreeMap::<String, usize>::new();
        while self.bytes > limit {
            // Discard the oldest later chunk and its suffix, retaining a valid prefix. With no
            // later chunks left, only whole recordings may be dropped (never a bare header).
            let index = self
                .chunks
                .iter()
                .position(|c| c.meta.seq >= 1)
                .unwrap_or(0);
            let Some(victim) = self.chunks.get(index) else {
                break;
            };
            let id = victim.meta.recording_id.clone();
            let pane = victim.meta.pane.clone();
            let seq = victim.meta.seq;
            tracing::warn!(recording_id = %id, %pane, seq, whole_recording = seq == 0, "recording spool overflow");
            let mut lost = 0;
            for index in (0..self.chunks.len()).rev() {
                if self.chunks[index].meta.recording_id == id && self.chunks[index].meta.seq >= seq
                {
                    lost += self.chunks[index].bytes;
                    self.remove(index)?;
                }
            }
            *losses.entry(pane).or_default() += lost;
        }
        Ok(losses)
    }

    fn remove(&mut self, index: usize) -> Result<(), Error> {
        let chunk = &self.chunks[index];
        for path in [&chunk.path, &chunk.path.with_extension("meta")] {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.bytes -= chunk.storage_bytes;
        self.chunks.remove(index);
        Ok(())
    }
}
