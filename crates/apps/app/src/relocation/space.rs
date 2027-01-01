//! Whether what a move brings fits on the disks of both servers.
//!
//! A server that keeps its files in a folder has the copy there too until the move is over. The
//! new server unpacks the files, the database and the packages of plugins beside it. What lies on
//! one disk is added up, because a disk that runs full would stop more than the move. An object
//! store does not tell what it has free, and a database that Wrapt does not run itself may be
//! anywhere. Then the page says so, and the move goes on.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_files::{FilesBackend, FilesConfig};
use wrapt_relocation_api::protocol::{ComputerV1, DiskV1, TargetFactsV1};

use super::source::MoveError;
use crate::Platform;

/// What stays free, at least, on a disk that Wrapt or its database works on.
const ROOM: u64 = 1_000_000_000;

/// The folder of the files, on a server that keeps them on its own disk.
#[must_use]
pub(super) fn files_folder(config: &FilesConfig) -> Option<PathBuf> {
    let local = config.local.as_ref()?;
    (config.backend() == Some(FilesBackend::Local)).then(|| PathBuf::from(&local.dir))
}

/// The disk where `folder` is or will be.
#[must_use]
pub(super) fn disk(folder: &Path) -> Option<DiskV1> {
    let folder = std::path::absolute(folder).ok()?;
    let there = folder.ancestors().find(|path| path.is_dir())?;
    let space = rustix::fs::statvfs(there).ok()?;
    Some(DiskV1 {
        id: there.metadata().ok()?.dev(),
        free: space.f_bavail.saturating_mul(space.f_frsize),
    })
}

/// A part of what a move brings, and where a server keeps it.
#[derive(Clone, Copy)]
pub(super) struct Part {
    what: &'static str,
    place: &'static str,
    /// `None`: nobody can tell.
    disk: Option<DiskV1>,
    bytes: u64,
    /// What stays free there, at least.
    room: u64,
}

impl Part {
    const fn copy(disk: Option<DiskV1>, bytes: u64) -> Self {
        Self {
            what: "the copy",
            place: "its files are",
            disk,
            bytes,
            room: ROOM,
        }
    }

    const fn files(disk: Option<DiskV1>, bytes: u64) -> Self {
        Self {
            what: "the files",
            ..Self::copy(disk, bytes)
        }
    }

    const fn database(disk: Option<DiskV1>, bytes: u64) -> Self {
        Self {
            what: "the database",
            place: "its database is",
            ..Self::copy(disk, bytes)
        }
    }

    pub(super) const fn plugins(disk: Option<DiskV1>, bytes: u64) -> Self {
        Self {
            what: "the plugins",
            place: "its plugins are",
            disk,
            bytes,
            room: 0,
        }
    }
}

/// What is missing on the first disk that is too small for all that comes to it, as the end of a
/// sentence. A tenth more than that has to be free.
pub(super) fn lacks(parts: &[Part]) -> Option<String> {
    parts.iter().find_map(|first| {
        let disk = first.disk?;
        let here: Vec<&Part> = parts
            .iter()
            .filter(|p| p.bytes > 0 && p.disk.is_some_and(|d| d.id == disk.id))
            .collect();
        let bytes = here
            .iter()
            .fold(0_u64, |sum, p| sum.saturating_add(p.bytes));
        let room = here.iter().map(|p| p.room).max()?;
        let needed = bytes.saturating_add((bytes / 10).max(room));
        let names: Vec<&str> = here.iter().map(|p| p.what).collect();
        let names = match names.split_last() {
            Some((last, [])) => (*last).to_owned(),
            Some((last, others)) => format!("{} and {last}", others.join(", ")),
            None => return None,
        };
        (disk.free < needed).then(|| {
            format!(
                "{} free where {}, and the move needs {} there for {names}",
                size(disk.free, |a, b| a / b),
                first.place,
                size(needed, u64::div_ceil),
            )
        })
    })
}

fn size(bytes: u64, round: fn(u64, u64) -> u64) -> String {
    if bytes < 1_000_000_000 {
        format!("{} MB", round(bytes, 1_000_000))
    } else {
        format!("{:.1} GB", bytes as f64 / 1e9)
    }
}

impl Platform {
    fn files_disk(&self) -> Option<DiskV1> {
        files_folder(&self.files.config).and_then(|dir| disk(&dir))
    }

    /// Whether one of the two servers does not tell how much room its files have.
    pub(super) fn space_is_unknown(&self, target: &TargetFactsV1) -> bool {
        let there = target.computer.as_ref().and_then(|c| c.files);
        self.files_disk().is_none() || there.is_none()
    }

    /// Refuses the start of `attempt` when what it brings does not fit on one of the two servers.
    /// The packages of plugins for the new server take `packages` bytes there. Here they have been
    /// fetched already.
    pub(super) async fn move_fits(
        &self,
        cx: &Ctx,
        attempt: Uuid,
        packages: u64,
    ) -> Result<(), MoveError> {
        let facts = self.move_attempts().facts(attempt).await?;
        let there = facts.and_then(|f| f.computer);
        let there = |of: fn(&ComputerV1) -> Option<DiskV1>| there.as_ref().and_then(of);
        let estimate = self.estimate(cx).await?;
        let refused = |detail: String| Err(MoveError::conflict("no_space", &detail));
        if let Some(lack) = lacks(&[Part::copy(self.files_disk(), estimate.total_bytes)]) {
            return refused(format!("This server has {lack}. Make room, then move."));
        }
        let files: u64 = estimate.buckets.iter().map(|b| b.bytes).sum();
        let lack = lacks(&[
            Part::copy(there(|c| c.files), estimate.total_bytes),
            Part::files(there(|c| c.files), files),
            Part::database(there(|c| c.database), estimate.database_bytes),
            Part::plugins(there(|c| c.plugins), packages),
        ]);
        lack.map_or(Ok(()), |lack| {
            refused(format!(
                "The new server has {lack}. Make room there, then cancel this move and connect \
                 the server again."
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1_000_000;

    /// A disk with so much free.
    fn on(id: u64, megabytes: u64) -> Option<DiskV1> {
        let free = megabytes * MB;
        Some(DiskV1 { id, free })
    }

    #[test]
    fn a_disk_needs_a_tenth_more_and_at_least_a_gigabyte() {
        let copy = |free, bytes| lacks(&[Part::copy(on(1, free), bytes * MB)]);
        assert_eq!(copy(1_100, 100), None);
        assert!(copy(1_099, 100).is_some());
        assert_eq!(copy(55_000, 50_000), None);
        assert!(copy(54_999, 50_000).is_some());
        assert_eq!(
            copy(700, 200).as_deref(),
            Some("700 MB free where its files are, and the move needs 1.2 GB there for the copy")
        );
    }

    #[test]
    fn what_is_on_one_disk_is_added_up() {
        // Each of them fits alone.
        let parts = |files, database, plugins| {
            [
                Part::copy(files, 4_000 * MB),
                Part::files(files, 1_000 * MB),
                Part::database(database, 3_000 * MB),
                Part::plugins(plugins, 500 * MB),
            ]
        };
        let (a, b, c) = (on(1, 6_000), on(2, 6_000), on(3, 600));
        assert_eq!(lacks(&parts(a, b, c)), None);
        assert_eq!(
            lacks(&parts(a, a, a)).as_deref(),
            Some(
                "6.0 GB free where its files are, and the move needs 9.5 GB there for the copy, \
                 the files, the database and the plugins"
            )
        );
        assert_eq!(
            lacks(&parts(a, on(1, 6_000), c)).as_deref(),
            Some(
                "6.0 GB free where its files are, and the move needs 9.0 GB there for the copy, \
                 the files and the database"
            )
        );
        // Plugins on a disk of their own need no room for anything else.
        assert_eq!(
            lacks(&parts(a, b, on(3, 549))).as_deref(),
            Some(
                "549 MB free where its plugins are, and the move needs 550 MB there for the plugins"
            )
        );
        // What nobody can tell does not count.
        assert_eq!(lacks(&parts(None, None, None)), None);
    }
}
