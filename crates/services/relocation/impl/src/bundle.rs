//! The move bundle `wrapt-move-bundle.v1` (plan D4): a plaintext stream cut into encrypted parts.
//!
//! **Plaintext.** The magic `WRAPTMV1\n`, then records. A record is a 10-byte header
//! `{type: u8, entry: u32 BE, len: u32 BE, last: u8}` and `len` bytes. One entry is a run of
//! records with the same `type` and `entry` ordinal, the last carrying `last = 1`; an entry may
//! span any number of records and parts, and neither side buffers a whole entry. Entries come in
//! order: `manifest` (JSON), `keys` (JSON), `db` (the `pg_dump` custom format), `object` records
//! and `plugin_file` records (each starts with a 4-byte length and a JSON header, then the
//! file's bytes), and `end` (a JSON summary). No compression, no tar.
//!
//! **Parts.** The stream is cut into parts of at most `part_bytes` ciphertext bytes; part *i* is
//! `AES-256-GCM(DK, nonce = 0u32 || i, aad = label || bundle_id || i || last)`. The writer holds
//! one part back, so the last part is known when it is sealed.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::crypto::{self, CryptoError, Key32, TAG_LEN};
pub use wrapt_relocation_api::{BucketEntry, KeyEntry, Manifest, MigrationEntry, StoreEntry};

/// The first bytes of the plaintext stream.
pub const MAGIC: &[u8] = b"WRAPTMV1\n";
/// The largest payload of one record.
pub const MAX_RECORD_BYTES: usize = 1 << 20;
/// The largest JSON header of an `object` or `plugin_file` entry.
pub const MAX_META_BYTES: usize = 64 * 1024;
/// The size of a record header.
const HEADER_LEN: usize = 10;

/// What a bundle stream can fail with. The reasons are fixed texts: they never carry bytes of
/// the bundle.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BundleError {
    /// A part did not authenticate, the stream is cut short, out of order or malformed.
    #[error("the bundle is corrupt: {0}")]
    Corrupt(&'static str),
    /// A part could not be stored or fetched.
    #[error("part storage failed: {0}")]
    Storage(String),
    /// The caller used the writer or reader wrongly.
    #[error("bundle misuse: {0}")]
    Misuse(&'static str),
}

impl From<CryptoError> for BundleError {
    fn from(e: CryptoError) -> Self {
        match e {
            CryptoError::Auth => BundleError::Corrupt("a part did not authenticate"),
            CryptoError::Rng => BundleError::Misuse("the random source failed"),
            CryptoError::Malformed(_) => BundleError::Corrupt("a part is malformed"),
        }
    }
}

type Result<T> = std::result::Result<T, BundleError>;

/// The kind of an entry (the `type` byte of its records).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// The manifest, JSON.
    Manifest,
    /// The keys, JSON `{name: value}`.
    Keys,
    /// The database dump.
    Db,
    /// One object of a bucket.
    Object,
    /// One file of the plugin store.
    PluginFile,
    /// The end summary, JSON.
    End,
    /// The package of a plugin that is a program of its own.
    Package,
    /// The database dump of such a plugin: its schema alone.
    PluginDb,
}

impl EntryKind {
    fn code(self) -> u8 {
        match self {
            EntryKind::Manifest => 1,
            EntryKind::Keys => 2,
            EntryKind::Db => 3,
            EntryKind::Object => 4,
            EntryKind::PluginFile => 5,
            EntryKind::End => 6,
            EntryKind::Package => 7,
            EntryKind::PluginDb => 8,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => EntryKind::Manifest,
            2 => EntryKind::Keys,
            3 => EntryKind::Db,
            4 => EntryKind::Object,
            5 => EntryKind::PluginFile,
            6 => EntryKind::End,
            7 => EntryKind::Package,
            8 => EntryKind::PluginDb,
            _ => return None,
        })
    }

    /// Whether the entry starts with a JSON header.
    fn has_meta(self) -> bool {
        matches!(
            self,
            EntryKind::Object | EntryKind::PluginFile | EntryKind::Package | EntryKind::PluginDb
        )
    }
}

/// The JSON header of an `object` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectMeta {
    /// The bucket's name.
    pub bucket: String,
    /// The object's key.
    pub key: String,
    /// Its content type.
    pub content_type: String,
}

/// The JSON header of a `plugin_file` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginFileMeta {
    /// The path relative to the plugin store.
    pub path: String,
}

/// The JSON header of a `package` and of a `plugin_db` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMeta {
    /// The plugin's id. It is one of the manifest's.
    pub id: String,
}

/// The `end` entry: counts and byte totals, checked against what was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EndSummary {
    /// The number of entries before `end`.
    pub entries: u32,
    /// How many of them are `object` entries.
    pub objects: u64,
    /// How many are `plugin_file` entries.
    pub plugin_files: u64,
    /// The payload bytes of all of them.
    pub bytes: u64,
}

/// Where the writer puts sealed parts.
#[async_trait]
pub trait PartSink: Send {
    /// Stores part `index` (ciphertext with its tag). Parts arrive in order, from 0.
    async fn put(&mut self, index: u64, ciphertext: Vec<u8>) -> Result<()>;
}

/// Where the reader gets sealed parts.
#[async_trait]
pub trait PartSource: Send {
    /// Part `index`, or `None` when the bundle has no such part.
    async fn get(&mut self, index: u64) -> Result<Option<Vec<u8>>>;
}

/// Parts in memory (tests, and small bundles).
#[derive(Debug, Default, Clone)]
pub struct MemoryParts {
    /// The sealed parts, in order.
    pub parts: Vec<Vec<u8>>,
}

#[async_trait]
impl PartSink for MemoryParts {
    async fn put(&mut self, index: u64, ciphertext: Vec<u8>) -> Result<()> {
        if usize::try_from(index).ok() != Some(self.parts.len()) {
            return Err(BundleError::Misuse("parts must be put in order"));
        }
        self.parts.push(ciphertext);
        Ok(())
    }
}

#[async_trait]
impl PartSource for MemoryParts {
    async fn get(&mut self, index: u64) -> Result<Option<Vec<u8>>> {
        Ok(usize::try_from(index)
            .ok()
            .and_then(|i| self.parts.get(i))
            .cloned())
    }
}

/// What a finished writer produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleStats {
    /// The number of parts written.
    pub parts: u64,
    /// The plaintext bytes (the stream before encryption).
    pub plaintext_bytes: u64,
}

/// Writes a bundle as encrypted parts.
pub struct BundleWriter<S: PartSink> {
    sink: S,
    dk: Key32,
    bundle_id: String,
    chunk: usize,
    buf: Vec<u8>,
    next_part: u64,
    plaintext_bytes: u64,
    entry_seq: u32,
    open: Option<EntryKind>,
    summary: EndSummary,
}

impl<S: PartSink> std::fmt::Debug for BundleWriter<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BundleWriter")
            .field("bundle_id", &self.bundle_id)
            .field("next_part", &self.next_part)
            .finish_non_exhaustive()
    }
}

impl<S: PartSink> BundleWriter<S> {
    /// A writer that cuts parts of at most `part_bytes` ciphertext bytes.
    ///
    /// # Errors
    /// [`BundleError::Misuse`] when `part_bytes` leaves no room for data beside the tag.
    pub fn new(sink: S, dk: Key32, bundle_id: &str, part_bytes: usize) -> Result<Self> {
        if part_bytes <= TAG_LEN {
            return Err(BundleError::Misuse("part_bytes is too small"));
        }
        let mut writer = Self {
            sink,
            dk,
            bundle_id: bundle_id.to_owned(),
            chunk: part_bytes - TAG_LEN,
            buf: Vec::new(),
            next_part: 0,
            plaintext_bytes: 0,
            entry_seq: 0,
            open: None,
            summary: EndSummary::default(),
        };
        writer.buf.extend_from_slice(MAGIC);
        Ok(writer)
    }

    /// Starts an entry. `meta` is required for `object` and `plugin_file` and refused otherwise.
    ///
    /// # Errors
    /// [`BundleError::Misuse`] when an entry is open, `meta` does not fit the kind, or `kind` is
    /// `end` (written by [`BundleWriter::finish`]).
    pub async fn begin_entry(&mut self, kind: EntryKind, meta: Option<&Value>) -> Result<()> {
        if self.open.is_some() {
            return Err(BundleError::Misuse("an entry is already open"));
        }
        if kind == EntryKind::End {
            return Err(BundleError::Misuse("the end entry is written by finish"));
        }
        if kind.has_meta() != meta.is_some() {
            return Err(BundleError::Misuse("meta does not fit the entry kind"));
        }
        self.open = Some(kind);
        if let Some(meta) = meta {
            let json = serde_json::to_vec(meta)
                .map_err(|_| BundleError::Misuse("meta is not serialisable"))?;
            if json.len() > MAX_META_BYTES {
                return Err(BundleError::Misuse("meta is too large"));
            }
            let len =
                u32::try_from(json.len()).map_err(|_| BundleError::Misuse("meta is too large"))?;
            let mut head = len.to_be_bytes().to_vec();
            head.extend_from_slice(&json);
            self.write(&head).await?;
        }
        Ok(())
    }

    /// Appends bytes to the open entry, in records of at most [`MAX_RECORD_BYTES`].
    ///
    /// # Errors
    /// [`BundleError::Misuse`] without an open entry; [`BundleError::Storage`] from the sink.
    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        let kind = self.open.ok_or(BundleError::Misuse("no entry is open"))?;
        for piece in data.chunks(MAX_RECORD_BYTES) {
            self.record(kind, piece, false).await?;
        }
        self.summary.bytes += data.len() as u64;
        Ok(())
    }

    /// Ends the open entry.
    ///
    /// # Errors
    /// [`BundleError::Misuse`] without an open entry; [`BundleError::Storage`].
    pub async fn end_entry(&mut self) -> Result<()> {
        let kind = self
            .open
            .take()
            .ok_or(BundleError::Misuse("no entry is open"))?;
        self.record(kind, &[], true).await?;
        self.summary.entries += 1;
        match kind {
            EntryKind::Object => self.summary.objects += 1,
            EntryKind::PluginFile => self.summary.plugin_files += 1,
            _ => {}
        }
        self.entry_seq += 1;
        Ok(())
    }

    /// A whole small entry at once.
    ///
    /// # Errors
    /// As [`BundleWriter::begin_entry`], [`BundleWriter::write`] and [`BundleWriter::end_entry`].
    pub async fn write_entry(
        &mut self,
        kind: EntryKind,
        meta: Option<&Value>,
        data: &[u8],
    ) -> Result<()> {
        self.begin_entry(kind, meta).await?;
        self.write(data).await?;
        self.end_entry().await
    }

    async fn record(&mut self, kind: EntryKind, payload: &[u8], last: bool) -> Result<()> {
        let len =
            u32::try_from(payload.len()).map_err(|_| BundleError::Misuse("record too large"))?;
        self.buf.push(kind.code());
        self.buf.extend_from_slice(&self.entry_seq.to_be_bytes());
        self.buf.extend_from_slice(&len.to_be_bytes());
        self.buf.push(u8::from(last));
        self.buf.extend_from_slice(payload);
        self.flush_full().await
    }

    /// Seals every part that is certainly not the last one (more bytes follow it).
    async fn flush_full(&mut self) -> Result<()> {
        while self.buf.len() > self.chunk {
            let rest = self.buf.split_off(self.chunk);
            let part = std::mem::replace(&mut self.buf, rest);
            self.emit(&part, false).await?;
        }
        Ok(())
    }

    async fn emit(&mut self, plaintext: &[u8], last: bool) -> Result<()> {
        let sealed = crypto::seal_part(&self.dk, &self.bundle_id, self.next_part, last, plaintext)?;
        self.sink.put(self.next_part, sealed).await?;
        self.next_part += 1;
        self.plaintext_bytes += plaintext.len() as u64;
        Ok(())
    }

    /// Writes the `end` entry and the last part, and returns the sink.
    ///
    /// # Errors
    /// [`BundleError::Misuse`] while an entry is open; [`BundleError::Storage`].
    pub async fn finish(mut self) -> Result<(S, BundleStats, EndSummary)> {
        if self.open.is_some() {
            return Err(BundleError::Misuse("an entry is still open"));
        }
        let summary = self.summary;
        let json = serde_json::to_vec(&summary)
            .map_err(|_| BundleError::Misuse("summary is not serialisable"))?;
        self.open = Some(EntryKind::End);
        self.record(EntryKind::End, &json, false).await?;
        self.record(EntryKind::End, &[], true).await?;
        self.open = None;
        let rest = std::mem::take(&mut self.buf);
        self.emit(&rest, true).await?;
        let stats = BundleStats {
            parts: self.next_part,
            plaintext_bytes: self.plaintext_bytes,
        };
        Ok((self.sink, stats, summary))
    }
}

/// The header of an entry the reader found.
#[derive(Debug, Clone, PartialEq)]
pub struct EntryHeader {
    /// The kind.
    pub kind: EntryKind,
    /// The ordinal of the entry in the bundle, from 0.
    pub index: u32,
    /// The JSON header of an `object` or `plugin_file` entry.
    pub meta: Option<Value>,
}

struct Current {
    kind: EntryKind,
    index: u32,
    /// Payload bytes of the current record not yet read.
    record_left: usize,
    /// Whether the current record is the entry's last.
    record_last: bool,
    /// Whether the entry's last record has been fully read.
    done: bool,
}

/// Reads a bundle from its parts in order, decrypting each as it is needed.
pub struct BundleReader<S: PartSource> {
    source: S,
    dk: Key32,
    bundle_id: String,
    next_part: u64,
    buf: Vec<u8>,
    pos: usize,
    saw_last: bool,
    started: bool,
    ended: bool,
    next_entry: u32,
    current: Option<Current>,
    payload_bytes: u64,
}

impl<S: PartSource> std::fmt::Debug for BundleReader<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BundleReader")
            .field("bundle_id", &self.bundle_id)
            .field("next_part", &self.next_part)
            .finish_non_exhaustive()
    }
}

impl<S: PartSource> BundleReader<S> {
    /// A reader over `source`, which holds the parts of bundle `bundle_id` sealed under `dk`.
    #[must_use]
    pub fn new(source: S, dk: Key32, bundle_id: &str) -> Self {
        Self {
            source,
            dk,
            bundle_id: bundle_id.to_owned(),
            next_part: 0,
            buf: Vec::new(),
            pos: 0,
            saw_last: false,
            started: false,
            ended: false,
            next_entry: 0,
            current: None,
            payload_bytes: 0,
        }
    }

    /// The payload bytes of entries read so far (meta headers included).
    #[must_use]
    pub fn payload_bytes(&self) -> u64 {
        self.payload_bytes
    }

    fn available(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Decrypts the next part. A part is opened as "not last" first, then as "last": the flag is
    /// part of the authenticated data, so only the right reading opens.
    async fn pull_part(&mut self) -> Result<()> {
        if self.saw_last {
            return Err(BundleError::Corrupt("the bundle ends inside a record"));
        }
        let ciphertext = self
            .source
            .get(self.next_part)
            .await?
            .ok_or(BundleError::Corrupt(
                "a part is missing or the bundle is cut short",
            ))?;
        let (plain, last) = match crypto::open_part(
            &self.dk,
            &self.bundle_id,
            self.next_part,
            false,
            &ciphertext,
        ) {
            Ok(p) => (p, false),
            Err(_) => (
                crypto::open_part(&self.dk, &self.bundle_id, self.next_part, true, &ciphertext)
                    .map_err(|_| BundleError::Corrupt("a part did not authenticate"))?,
                true,
            ),
        };
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos > MAX_RECORD_BYTES {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(&plain);
        self.saw_last = last;
        self.next_part += 1;
        Ok(())
    }

    async fn need(&mut self, n: usize) -> Result<()> {
        while self.available() < n {
            self.pull_part().await?;
        }
        Ok(())
    }

    async fn take(&mut self, n: usize) -> Result<Vec<u8>> {
        self.need(n).await?;
        let out = self.buf[self.pos..self.pos + n].to_vec();
        self.pos += n;
        Ok(out)
    }

    async fn read_record_header(
        &mut self,
        kind: Option<EntryKind>,
        index: u32,
    ) -> Result<(EntryKind, usize, bool)> {
        let head = self.take(HEADER_LEN).await?;
        let found =
            EntryKind::from_code(head[0]).ok_or(BundleError::Corrupt("unknown record type"))?;
        let entry = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
        let len = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) as usize;
        let last = match head[9] {
            0 => false,
            1 => true,
            _ => return Err(BundleError::Corrupt("bad last flag")),
        };
        if entry != index || kind.is_some_and(|k| k != found) {
            return Err(BundleError::Corrupt("records out of order"));
        }
        if len > MAX_RECORD_BYTES {
            return Err(BundleError::Corrupt("record too large"));
        }
        Ok((found, len, last))
    }

    /// Moves to the next entry, skipping what is left of the current one, and returns its
    /// header; `None` after the `end` entry once the stream is fully and cleanly consumed.
    ///
    /// # Errors
    /// [`BundleError::Corrupt`] for anything that is not a well-formed bundle.
    pub async fn next_entry(&mut self) -> Result<Option<EntryHeader>> {
        if !self.started {
            let magic = self.take(MAGIC.len()).await?;
            if magic != MAGIC {
                return Err(BundleError::Corrupt("bad magic"));
            }
            self.started = true;
        }
        while self.current.as_ref().is_some_and(|c| !c.done) {
            if self.read_chunk(MAX_RECORD_BYTES).await?.is_none() {
                break;
            }
        }
        if let Some(done) = self.current.take()
            && done.kind == EntryKind::End
        {
            self.ended = true;
        }
        if self.ended {
            return self.check_clean_end().await.map(|()| None);
        }
        let index = self.next_entry;
        let (kind, len, last) = self.read_record_header(None, index).await?;
        self.current = Some(Current {
            kind,
            index,
            record_left: len,
            record_last: last,
            done: false,
        });
        self.next_entry += 1;
        let meta = if kind.has_meta() {
            let len_bytes = self.read_exact_entry(4).await?;
            let meta_len =
                u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]])
                    as usize;
            if meta_len > MAX_META_BYTES {
                return Err(BundleError::Corrupt("entry header too large"));
            }
            let json = self.read_exact_entry(meta_len).await?;
            Some(
                serde_json::from_slice(&json)
                    .map_err(|_| BundleError::Corrupt("bad entry header"))?,
            )
        } else {
            None
        };
        Ok(Some(EntryHeader { kind, index, meta }))
    }

    async fn read_exact_entry(&mut self, n: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            match self.read_chunk(n - out.len()).await? {
                Some(chunk) => out.extend_from_slice(&chunk),
                None => return Err(BundleError::Corrupt("an entry ends inside its header")),
            }
        }
        Ok(out)
    }

    /// The next bytes of the current entry (at most `max`), or `None` at its end. Memory use is
    /// bounded by one part and one record, whatever the entry's size.
    ///
    /// # Errors
    /// [`BundleError::Misuse`] without a current entry; [`BundleError::Corrupt`].
    pub async fn read_chunk(&mut self, max: usize) -> Result<Option<Vec<u8>>> {
        loop {
            let Some(cur) = self.current.as_mut() else {
                return Err(BundleError::Misuse("no entry is current"));
            };
            if cur.done {
                return Ok(None);
            }
            if cur.record_left == 0 {
                if cur.record_last {
                    cur.done = true;
                    return Ok(None);
                }
                let (kind, index) = (cur.kind, cur.index);
                let (_, len, last) = self.read_record_header(Some(kind), index).await?;
                if let Some(cur) = self.current.as_mut() {
                    cur.record_left = len;
                    cur.record_last = last;
                }
                continue;
            }
            let want = cur.record_left.min(max.max(1));
            self.need(1).await?;
            let n = want.min(self.available());
            let chunk = self.buf[self.pos..self.pos + n].to_vec();
            self.pos += n;
            if let Some(cur) = self.current.as_mut() {
                cur.record_left -= n;
            }
            self.payload_bytes += n as u64;
            return Ok(Some(chunk));
        }
    }

    /// Reads the rest of the current entry into memory, refusing more than `limit` bytes.
    ///
    /// # Errors
    /// [`BundleError::Corrupt`] when the entry is longer than `limit`, or as
    /// [`BundleReader::read_chunk`].
    pub async fn read_to_end(&mut self, limit: usize) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(chunk) = self.read_chunk(MAX_RECORD_BYTES).await? {
            if out.len() + chunk.len() > limit {
                return Err(BundleError::Corrupt("an entry is larger than its limit"));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// The `end` summary, once [`BundleReader::next_entry`] has returned it and the caller read
    /// its bytes with [`BundleReader::read_to_end`]. Parses `json` as the summary.
    ///
    /// # Errors
    /// [`BundleError::Corrupt`] for malformed JSON.
    pub fn parse_end(json: &[u8]) -> Result<EndSummary> {
        serde_json::from_slice(json).map_err(|_| BundleError::Corrupt("bad end entry"))
    }

    /// After the `end` entry: nothing may follow, and no further part may exist.
    async fn check_clean_end(&mut self) -> Result<()> {
        while !self.saw_last {
            self.pull_part().await?;
        }
        if self.available() != 0 {
            return Err(BundleError::Corrupt("data after the end entry"));
        }
        if self.source.get(self.next_part).await?.is_some() {
            return Err(BundleError::Corrupt("a part after the last part"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const ID: &str = "0193f1c2-0000-7000-8000-000000000001";

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| {
                u8::try_from(i % 256)
                    .unwrap()
                    .wrapping_mul(31)
                    .wrapping_add(seed)
            })
            .collect()
    }

    /// A bundle with a manifest, keys, a big db entry, two objects, a plugin file and `end`.
    async fn sample(part_bytes: usize) -> (MemoryParts, Key32, Vec<u8>) {
        let dk = Key32::random().unwrap();
        let mut w = BundleWriter::new(MemoryParts::default(), dk.clone(), ID, part_bytes).unwrap();
        w.write_entry(EntryKind::Manifest, None, b"{\"format\":\"x\"}")
            .await
            .unwrap();
        w.write_entry(EntryKind::Keys, None, b"{}").await.unwrap();
        let db = pattern(5_000, 1);
        w.begin_entry(EntryKind::Db, None).await.unwrap();
        // Written in uneven pieces: the entry spans several records and many parts.
        for piece in db.chunks(777) {
            w.write(piece).await.unwrap();
        }
        w.end_entry().await.unwrap();
        let meta = serde_json::to_value(ObjectMeta {
            bucket: "workplace-files".into(),
            key: "a/b".into(),
            content_type: "text/plain".into(),
        })
        .unwrap();
        w.write_entry(EntryKind::Object, Some(&meta), b"hello")
            .await
            .unwrap();
        w.write_entry(EntryKind::Object, Some(&meta), b"")
            .await
            .unwrap();
        let pf = serde_json::to_value(PluginFileMeta {
            path: "p/x.wasm".into(),
        })
        .unwrap();
        w.write_entry(EntryKind::PluginFile, Some(&pf), &pattern(300, 9))
            .await
            .unwrap();
        let plugin = serde_json::to_value(PluginMeta {
            id: "counters".into(),
        })
        .unwrap();
        for kind in [EntryKind::Package, EntryKind::PluginDb] {
            w.write_entry(kind, Some(&plugin), b"its part")
                .await
                .unwrap();
        }
        let (sink, stats, summary) = w.finish().await.unwrap();
        assert!(stats.parts > 20, "{} parts", stats.parts);
        assert_eq!(summary.entries, 8);
        assert_eq!(summary.objects, 2);
        assert_eq!(summary.plugin_files, 1);
        assert!(sink.parts.iter().all(|p| p.len() <= part_bytes));
        (sink, dk, db)
    }

    async fn read_all(parts: MemoryParts, dk: Key32) -> Result<Vec<(EntryHeader, Vec<u8>)>> {
        let mut r = BundleReader::new(parts, dk, ID);
        let mut out = Vec::new();
        while let Some(h) = r.next_entry().await? {
            let data = r.read_to_end(1 << 20).await?;
            out.push((h, data));
        }
        Ok(out)
    }

    #[tokio::test]
    async fn a_bundle_round_trips_with_an_entry_spanning_many_parts() {
        let (parts, dk, db) = sample(200).await;
        let entries = read_all(parts, dk).await.unwrap();
        let kinds: Vec<_> = entries.iter().map(|(h, _)| h.kind).collect();
        assert_eq!(
            kinds,
            [
                EntryKind::Manifest,
                EntryKind::Keys,
                EntryKind::Db,
                EntryKind::Object,
                EntryKind::Object,
                EntryKind::PluginFile,
                EntryKind::Package,
                EntryKind::PluginDb,
                EntryKind::End
            ]
        );
        assert_eq!(entries[0].1, b"{\"format\":\"x\"}");
        assert_eq!(entries[2].1, db);
        assert_eq!(
            entries[3].0.meta.as_ref().unwrap()["bucket"],
            "workplace-files"
        );
        assert_eq!(entries[3].1, b"hello");
        assert_eq!(entries[4].1, b"");
        assert_eq!(entries[5].1, pattern(300, 9));
        for part in &entries[6..8] {
            assert_eq!(part.0.meta.as_ref().unwrap()["id"], "counters");
            assert_eq!(part.1, b"its part");
        }
        let end = BundleReader::<MemoryParts>::parse_end(&entries[8].1).unwrap();
        assert_eq!(end.entries, 8);
        // Payload bytes include the JSON headers of objects and plugin files.
        assert!(end.bytes >= 14 + 2 + 5_000 + 5 + 300);
        assert_eq!(
            entries.iter().map(|(h, _)| h.index).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[tokio::test]
    async fn the_reader_streams_an_entry_in_chunks_without_holding_it() {
        let (parts, dk, db) = sample(200).await;
        let mut r = BundleReader::new(parts, dk, ID);
        r.next_entry().await.unwrap();
        r.next_entry().await.unwrap();
        let h = r.next_entry().await.unwrap().unwrap();
        assert_eq!(h.kind, EntryKind::Db);
        let mut got = Vec::new();
        let mut chunks = 0;
        while let Some(c) = r.read_chunk(100).await.unwrap() {
            assert!(c.len() <= 100);
            got.extend(c);
            chunks += 1;
        }
        assert_eq!(got, db);
        assert!(chunks >= 50);
        // The reader may skip an entry it does not read.
        let skipped = r.next_entry().await.unwrap().unwrap();
        assert_eq!(skipped.kind, EntryKind::Object);
        let after = r.next_entry().await.unwrap().unwrap();
        assert_eq!(after.index, 4);
    }

    #[tokio::test]
    async fn a_bundle_of_one_part_works() {
        let dk = Key32::random().unwrap();
        let mut w = BundleWriter::new(MemoryParts::default(), dk.clone(), ID, 1 << 20).unwrap();
        w.write_entry(EntryKind::Manifest, None, b"{}")
            .await
            .unwrap();
        let (parts, stats, _) = w.finish().await.unwrap();
        assert_eq!(stats.parts, 1);
        assert_eq!(read_all(parts, dk).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn reordered_parts_fail() {
        let (mut parts, dk, _) = sample(200).await;
        parts.parts.swap(1, 2);
        assert!(matches!(
            read_all(parts, dk).await,
            Err(BundleError::Corrupt(_))
        ));
    }

    #[tokio::test]
    async fn a_missing_last_part_fails() {
        let (mut parts, dk, _) = sample(200).await;
        parts.parts.pop();
        let err = read_all(parts, dk).await.unwrap_err();
        assert!(matches!(err, BundleError::Corrupt(_)), "{err}");
    }

    #[tokio::test]
    async fn a_dropped_middle_part_fails() {
        let (mut parts, dk, _) = sample(200).await;
        parts.parts.remove(3);
        assert!(read_all(parts, dk).await.is_err());
    }

    #[tokio::test]
    async fn a_substituted_part_fails() {
        let (mut parts, dk, _) = sample(200).await;
        let (other, _, _) = sample(200).await; // another bundle under another key
        parts.parts[2] = other.parts[2].clone();
        assert!(read_all(parts, dk).await.is_err());
    }

    #[tokio::test]
    async fn a_flipped_byte_and_a_wrong_key_fail() {
        let (mut parts, dk, _) = sample(200).await;
        let good = parts.clone();
        parts.parts[4][10] ^= 0x01;
        assert!(read_all(parts, dk.clone()).await.is_err());
        assert!(read_all(good, Key32::random().unwrap()).await.is_err());
    }

    #[tokio::test]
    async fn a_part_appended_after_the_last_fails() {
        let (mut parts, dk, _) = sample(200).await;
        let extra = parts.parts[0].clone();
        parts.parts.push(extra);
        let err = read_all(parts, dk).await.unwrap_err();
        assert_eq!(err, BundleError::Corrupt("a part after the last part"));
    }

    #[tokio::test]
    async fn the_framing_is_the_documented_one() {
        // One manifest entry, read back as plaintext through a part opened by hand.
        let dk = Key32::random().unwrap();
        let mut w = BundleWriter::new(MemoryParts::default(), dk.clone(), ID, 1 << 20).unwrap();
        w.write_entry(EntryKind::Manifest, None, b"abc")
            .await
            .unwrap();
        let (parts, stats, _) = w.finish().await.unwrap();
        assert_eq!(stats.parts, 1);
        let plain = crypto::open_part(&dk, ID, 0, true, &parts.parts[0]).unwrap();
        assert_eq!(&plain[..9], b"WRAPTMV1\n");
        // Record: type 1, entry 0, len 3, last 0, "abc"; then the closing record: len 0, last 1.
        assert_eq!(&plain[9..19], &[1, 0, 0, 0, 0, 0, 0, 0, 3, 0]);
        assert_eq!(&plain[19..22], b"abc");
        assert_eq!(&plain[22..32], &[1, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        // Then the end entry (type 6, entry ordinal 1).
        assert_eq!(plain[32], 6);
        assert_eq!(&plain[33..37], &[0, 0, 0, 1]);
    }

    #[tokio::test]
    async fn the_writer_refuses_misuse() {
        let dk = Key32::random().unwrap();
        assert!(BundleWriter::new(MemoryParts::default(), dk.clone(), ID, 16).is_err());
        let mut w = BundleWriter::new(MemoryParts::default(), dk, ID, 100).unwrap();
        assert!(w.write(b"x").await.is_err());
        assert!(w.end_entry().await.is_err());
        assert!(w.begin_entry(EntryKind::Object, None).await.is_err());
        assert!(w.begin_entry(EntryKind::End, None).await.is_err());
        w.begin_entry(EntryKind::Db, None).await.unwrap();
        assert!(w.begin_entry(EntryKind::Keys, None).await.is_err());
        assert!(
            w.begin_entry(EntryKind::Db, Some(&Value::Null))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_stream_that_is_not_a_bundle_is_refused() {
        let dk = Key32::random().unwrap();
        let mut parts = MemoryParts::default();
        parts
            .parts
            .push(crypto::seal_part(&dk, ID, 0, true, b"NOTABUNDLE...").unwrap());
        let err = read_all(parts, dk).await.unwrap_err();
        assert_eq!(err, BundleError::Corrupt("bad magic"));
    }

    #[test]
    fn the_manifest_round_trips_through_json_with_the_documented_fields() {
        let manifest = Manifest {
            format: wrapt_relocation_api::BUNDLE_FORMAT.into(),
            source_release: "1.2.3".into(),
            source_origin: "https://old.example".into(),
            created_at: "2026-12-02T10:00:00Z".into(),
            migrations: [(
                "identity".to_owned(),
                vec![MigrationEntry {
                    version: 20_261_027_055_509,
                    checksum: "ab12".into(),
                }],
            )]
            .into(),
            buckets: vec![BucketEntry {
                name: "workplace-files".into(),
                objects: 3,
                bytes: 99,
            }],
            queues_paused_by_move: vec!["mail".into()],
            keys: vec![KeyEntry {
                name: "privacy_pepper".into(),
                configured: true,
                check: "00112233445566778899aabbccddeeff".into(),
            }],
            stores: vec![StoreEntry {
                name: "privacy.replay".into(),
                key: "privacy_pepper".into(),
                has_rows: true,
            }],
            one_time_link_users: vec!["0193f1c2-0000-7000-8000-000000000009".into()],
            origin_inventory: None,
            left_homes: None,
            plugins: Vec::new(),
        };
        let json = serde_json::to_string(&manifest).unwrap();
        assert_eq!(serde_json::from_str::<Manifest>(&json).unwrap(), manifest);
        let value: Value = serde_json::from_str(&json).unwrap();
        for field in [
            "format",
            "source_release",
            "source_origin",
            "created_at",
            "migrations",
            "buckets",
            "queues_paused_by_move",
            "keys",
            "stores",
            "one_time_link_users",
        ] {
            assert!(value.get(field).is_some(), "{field}");
        }
        assert_eq!(
            value["migrations"]["identity"][0]["version"],
            20_261_027_055_509_i64
        );
        assert_eq!(value["keys"][0]["configured"], true);
        assert_eq!(value["stores"][0]["has_rows"], true);
    }

    #[test]
    fn an_older_manifest_without_the_origin_inventory_still_parses_and_the_field_round_trips() {
        let older = serde_json::json!({
            "format": wrapt_relocation_api::BUNDLE_FORMAT, "source_release": "1.0.0",
            "source_origin": "https://old.example", "created_at": "2026-12-02T10:00:00Z",
            "migrations": {}, "buckets": [], "queues_paused_by_move": [], "keys": [],
            "stores": [], "one_time_link_users": [],
        });
        let manifest: Manifest = serde_json::from_value(older).unwrap();
        assert_eq!(manifest.origin_inventory, None);
        // Absent stays absent when written again.
        assert!(
            serde_json::to_value(&manifest)
                .unwrap()
                .get("origin_inventory")
                .is_none()
        );

        let mut with = manifest;
        with.origin_inventory = Some(wrapt_relocation_api::OriginInventoryV1 {
            sign_in: vec![wrapt_relocation_api::InventorySignIn {
                id: "0193f1c2-0000-7000-8000-000000000001".into(),
                kind: "oidc".into(),
                slug: "acme".into(),
                name: "Acme".into(),
                callback_path: "/auth/oidc/acme/callback".into(),
                configured: true,
                tested_at_new_origin: false,
            }],
            integrations: vec![],
        });
        let json = serde_json::to_string(&with).unwrap();
        assert_eq!(serde_json::from_str::<Manifest>(&json).unwrap(), with);
    }

    #[test]
    fn the_left_homes_round_trip_and_a_manifest_without_them_reads_as_none() {
        let older = serde_json::json!({
            "format": wrapt_relocation_api::BUNDLE_FORMAT, "source_release": "1.0.0",
            "source_origin": "https://old.example", "created_at": "2026-12-02T10:00:00Z",
            "migrations": {}, "buckets": [], "queues_paused_by_move": [], "keys": [],
            "stores": [], "one_time_link_users": [],
        });
        let manifest: Manifest = serde_json::from_value(older).unwrap();
        assert_eq!(manifest.left_homes, None);
        assert!(
            serde_json::to_value(&manifest)
                .unwrap()
                .get("left_homes")
                .is_none(),
            "absent stays absent"
        );
        let home = wrapt_relocation_api::LeftHomeV1 {
            pairing: uuid::Uuid::now_v7(),
            server: uuid::Uuid::now_v7(),
        };
        for homes in [vec![home.clone()], vec![]] {
            let mut with = manifest.clone();
            with.left_homes = Some(homes.clone());
            let json = serde_json::to_string(&with).unwrap();
            let back: Manifest = serde_json::from_str(&json).unwrap();
            assert_eq!(back.left_homes, Some(homes));
            assert_eq!(back, with);
        }
    }
}
