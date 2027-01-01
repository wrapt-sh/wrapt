//! Whether the copy of a move fits beside the files.
//!
//! A server that keeps its files in a folder has the copy there too, and often its database on
//! the same disk: a disk that runs full would stop more than the move. An object store does not
//! tell what it has free. Then the page says so, and the move goes on.

use std::path::PathBuf;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_files::{FilesBackend, FilesConfig};
use wrapt_relocation_api::protocol::TargetFactsV1;

use super::source::MoveError;
use crate::Platform;

/// What stays free beside the copy, at least.
const ROOM: u64 = 1_000_000_000;

/// The folder of the files, on a server that keeps them on its own disk.
#[must_use]
pub(super) fn files_folder(config: &FilesConfig) -> Option<PathBuf> {
    let local = config.local.as_ref()?;
    (config.backend() == Some(FilesBackend::Local)).then(|| PathBuf::from(&local.dir))
}

/// What a copy of `bytes` needs: a tenth more, and at least [`ROOM`].
fn needed(bytes: u64) -> u64 {
    bytes.saturating_add((bytes / 10).max(ROOM))
}

fn lacks(free: Option<u64>, needed: u64) -> Option<String> {
    let gigabytes = |bytes: u64| bytes as f64 / 1e9;
    free.filter(|free| *free < needed).map(|free| {
        format!(
            "{:.1} GB free where its files are, and the move needs {:.1} GB there",
            gigabytes(free),
            gigabytes(needed)
        )
    })
}

impl Platform {
    fn files_free(&self) -> Option<u64> {
        files_folder(&self.files.config).and_then(|dir| wrapt_plugins::free_space(&dir))
    }

    /// Whether one of the two servers does not tell how much room its files have.
    pub(super) fn space_is_unknown(&self, target: &TargetFactsV1) -> bool {
        let there = target.computer.as_ref().and_then(|c| c.files_free);
        self.files_free().is_none() || there.is_none()
    }

    /// Refuses the start of `attempt` when the copy does not fit on one of the two servers.
    pub(super) async fn copy_fits(&self, cx: &Ctx, attempt: Uuid) -> Result<(), MoveError> {
        let facts = self.move_attempts().facts(attempt).await?;
        let there = facts.and_then(|f| f.computer).and_then(|c| c.files_free);
        let here = self.files_free();
        if here.is_none() && there.is_none() {
            return Ok(());
        }
        let estimate = self.estimate(cx).await?;
        let refused = |detail: String| Err(MoveError::conflict("no_space", &detail));
        if let Some(lack) = lacks(here, needed(estimate.total_bytes)) {
            return refused(format!(
                "This server has {lack} for the copy. Make room, then move."
            ));
        }
        // The files are unpacked there, beside the copy.
        let files: u64 = estimate.buckets.iter().map(|b| b.bytes).sum();
        if let Some(lack) = lacks(there, needed(estimate.total_bytes.saturating_add(files))) {
            return refused(format!(
                "The new server has {lack} for the copy and the files. Make room there, then \
                 cancel this move and connect the server again."
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_needs_a_tenth_more_and_at_least_a_gigabyte() {
        assert_eq!(needed(100_000_000), 1_100_000_000);
        assert_eq!(needed(50_000_000_000), 55_000_000_000);
        assert_eq!(lacks(Some(1_100_000_000), needed(100_000_000)), None);
        assert_eq!(lacks(None, needed(u64::MAX)), None);
        assert_eq!(
            lacks(Some(700_000_000), needed(200_000_000)).as_deref(),
            Some("0.7 GB free where its files are, and the move needs 1.2 GB there")
        );
    }
}
