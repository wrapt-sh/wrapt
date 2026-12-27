//! The lifecycle sweep (OS3c plan D6, T6): what S3 lifecycle rules do for the S3 store.
//!
//! Ages come from file modification times (a record's mtime is its commit time; an upload
//! directory's mtime moves with each part), compared with the clock value the caller passes.

use std::fs::Metadata;
use std::io;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::fs;
use wrapt_core::time::Clock;

use super::paths::validate_bucket;
use super::{LocalDiskStore, ObjectRecord, StoreResult, io_err};

const DAY: i64 = 86_400;
/// Temp files and orphaned bytes younger than this may belong to a write in flight.
const STALE_AFTER: i64 = DAY;
const SWEEP_EVERY: Duration = Duration::from_secs(3600);

/// What one sweep removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Objects removed by the staging or bucket expiry.
    pub objects_expired: u64,
    /// Multipart uploads aborted for being incomplete too long.
    pub uploads_aborted: u64,
    /// Stale files in `tmp/`.
    pub tmp_removed: u64,
    /// Byte files no record references.
    pub orphans_removed: u64,
}

impl SweepReport {
    fn add(&mut self, other: Self) {
        self.objects_expired += other.objects_expired;
        self.uploads_aborted += other.uploads_aborted;
        self.tmp_removed += other.tmp_removed;
        self.orphans_removed += other.orphans_removed;
    }
}

fn age(meta: &Metadata, now: i64) -> i64 {
    let modified = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(now, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    now.saturating_sub(modified)
}

fn days(d: u32) -> i64 {
    i64::from(d).saturating_mul(DAY)
}

/// Whether `dir` is a real directory. A symbolic link (or anything else) is skipped with a
/// warning, so the sweep never reaches into an external target; a missing one is silent.
async fn real_dir(dir: &Path) -> bool {
    match fs::symlink_metadata(dir).await {
        Ok(m) if m.is_dir() => true,
        Ok(m) => {
            tracing::warn!(
                dir = %dir.display(),
                symlink = m.file_type().is_symlink(),
                "local store sweep: skipping a directory that is not a plain directory"
            );
            false
        }
        Err(_) => false,
    }
}

async fn entries(dir: &Path) -> Vec<fs::DirEntry> {
    let Ok(mut rd) = fs::read_dir(dir).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    while let Ok(Some(e)) = rd.next_entry().await {
        out.push(e);
    }
    out
}

impl LocalDiskStore {
    /// Removes what has expired as of `now` (see the module docs) in every bucket. Errors on one
    /// entry are skipped, so one damaged file never stops the sweep.
    ///
    /// # Errors
    /// The root directory cannot be read.
    pub async fn sweep(&self, now: wrapt_core::Timestamp) -> StoreResult<SweepReport> {
        let now = now.as_jiff().as_second();
        let mut rd = fs::read_dir(&self.root).await.map_err(|e| io_err(&e))?;
        let mut report = SweepReport::default();
        while let Some(entry) = rd.next_entry().await.map_err(|e| io_err(&e))? {
            let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
                continue;
            };
            if validate_bucket(&name).is_err()
                || !fs::symlink_metadata(entry.path())
                    .await
                    .is_ok_and(|m| m.is_dir())
            {
                continue;
            }
            report.add(self.sweep_bucket(&name, now).await);
        }
        Ok(report)
    }

    async fn sweep_bucket(&self, bucket: &str, now: i64) -> SweepReport {
        let mut report = SweepReport::default();
        let bdir = self.root.join(bucket);
        let meta = self
            .bucket_meta(bucket)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();

        // Stale temp files.
        let tmp_dir = bdir.join("tmp");
        let tmp_entries = if real_dir(&tmp_dir).await {
            entries(&tmp_dir).await
        } else {
            Vec::new()
        };
        for e in tmp_entries {
            if let Ok(m) = fs::symlink_metadata(e.path()).await
                && m.is_file()
                && age(&m, now) > STALE_AFTER
                && fs::remove_file(e.path()).await.is_ok()
            {
                report.tmp_removed += 1;
            }
        }

        // Incomplete multipart uploads.
        let uploads_dir = bdir.join("uploads");
        if let Some(d) = meta.abort_incomplete_after_days
            && real_dir(&uploads_dir).await
        {
            for e in entries(&uploads_dir).await {
                if let Ok(m) = fs::symlink_metadata(e.path()).await
                    && m.is_dir()
                    && age(&m, now) > days(d)
                    && fs::remove_dir_all(e.path()).await.is_ok()
                {
                    report.uploads_aborted += 1;
                }
            }
        }

        // Records (expiry) and their byte files (orphans).
        let objects_dir = bdir.join("objects");
        if !real_dir(&objects_dir).await {
            return report;
        }
        for h2 in entries(&objects_dir).await {
            if !real_dir(&h2.path()).await {
                continue;
            }
            report.add(Self::sweep_dir(&h2.path(), &meta, now).await);
        }
        report
    }

    async fn sweep_dir(dir: &Path, meta: &super::BucketMeta, now: i64) -> SweepReport {
        let mut report = SweepReport::default();
        let files = entries(dir).await;
        // Expiry first, so the bytes of an expired record are not left as orphans.
        for e in &files {
            let name = e.file_name();
            let Some(name) = name.to_str().filter(|n| n.ends_with(".json")) else {
                continue;
            };
            let path = dir.join(name);
            let Ok(m) = fs::symlink_metadata(&path).await else {
                continue;
            };
            if !m.is_file() {
                continue;
            }
            let Read::Found(record) = read_json::<ObjectRecord>(&path).await else {
                continue;
            };
            let limit = if record.key.starts_with("incoming/") {
                meta.staging_expire_after_days
            } else {
                None
            }
            .into_iter()
            .chain(meta.expire_after_days)
            .min();
            if limit.is_some_and(|d| age(&m, now) > days(d)) && fs::remove_file(&path).await.is_ok()
            {
                let stem = name.trim_end_matches(".json");
                let _ =
                    fs::remove_file(dir.join(format!("{stem}.{}.bin", record.generation))).await;
                report.objects_expired += 1;
            }
        }
        // Pending deletions (`<h>.deleting`): finish them, bytes first, then the marker.
        for e in &files {
            let name = e.file_name();
            let Some(name) = name.to_str().filter(|n| n.ends_with(".deleting")) else {
                continue;
            };
            let path = dir.join(name);
            let Ok(m) = fs::symlink_metadata(&path).await else {
                continue;
            };
            if !m.is_file() || age(&m, now) <= STALE_AFTER {
                continue;
            }
            let Read::Found(pending) = read_json::<ObjectRecord>(&path).await else {
                continue;
            };
            let h = name.trim_end_matches(".deleting");
            let bin = dir.join(format!("{h}.{}.bin", pending.generation));
            let gone = match fs::remove_file(&bin).await {
                Ok(()) => true,
                Err(e) => e.kind() == io::ErrorKind::NotFound,
            };
            if gone && fs::remove_file(&path).await.is_ok() {
                report.orphans_removed += 1;
            }
        }
        for e in &files {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(stem) = name.strip_suffix(".bin") else {
                continue;
            };
            let Some((h, generation)) = stem.split_once('.') else {
                continue;
            };
            let Ok(m) = fs::symlink_metadata(dir.join(name)).await else {
                continue;
            };
            if !m.is_file() || age(&m, now) <= STALE_AFTER {
                continue;
            }
            // Only positive evidence (the record is absent, or names another generation, and so
            // does any pending-deletion marker) makes bytes an orphan; an unreadable or
            // malformed record keeps them.
            let mut referenced = false;
            let mut unknown = false;
            for ext in ["json", "deleting"] {
                let path = dir.join(format!("{h}.{ext}"));
                match read_json::<ObjectRecord>(&path).await {
                    Read::Found(r) => referenced |= r.generation == generation,
                    Read::Missing => {}
                    Read::Unusable => {
                        tracing::warn!(
                            path = %path.display(),
                            "local store sweep: keeping bytes whose record cannot be read"
                        );
                        unknown = true;
                    }
                }
            }
            if !referenced && !unknown && fs::remove_file(dir.join(name)).await.is_ok() {
                report.orphans_removed += 1;
            }
        }
        report
    }
}

/// The outcome of reading a record file.
enum Read<T> {
    Found(T),
    /// The file does not exist: positive evidence that no such record exists.
    Missing,
    /// Unreadable or malformed: no evidence either way.
    Unusable,
}

async fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Read<T> {
    match fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).map_or(Read::Unusable, Read::Found),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Read::Missing,
        Err(_) => Read::Unusable,
    }
}

/// Runs [`LocalDiskStore::sweep`] once now and then hourly from a task that holds only a
/// `Weak` reference, so it ends (at its next wake-up) when the store is dropped.
pub fn spawn_sweeper(store: &Arc<LocalDiskStore>, clock: Arc<dyn Clock>) {
    let weak: Weak<LocalDiskStore> = Arc::downgrade(store);
    tokio::spawn(async move {
        while let Some(store) = weak.upgrade() {
            match store.sweep(clock.now()).await {
                Ok(r) if r != SweepReport::default() => {
                    tracing::info!(?r, "local store sweep removed expired data");
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "local store sweep failed"),
            }
            drop(store);
            tokio::time::sleep(SWEEP_EVERY).await;
        }
    });
}
