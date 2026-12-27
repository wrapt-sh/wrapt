//! The machine's side of a `moved` answer (OV4g D5): rewrite the two state files durably before
//! the acknowledgement goes out, so a crash or a full disk leaves the old configuration whole and
//! Wrapt tries again. The whole read-stage-rename runs under the state lock (`Paths::lock_state`),
//! so the agent task, which re-reads under the same lock before it writes, never overwrites it.

use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use wrapt_runner_link::{MovedDirection, MovedNotice};
use wrapt_runner_pairing::{LinkDirection, LinkInfo};

use super::state::{self, MovedRecord, PairingFile, Paths, RunnerFile};

fn tmp_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".moved.tmp");
    PathBuf::from(name)
}

/// Writes `bytes` to a same-directory temporary file and fsyncs it; the caller renames.
fn stage(path: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let tmp = tmp_of(path);
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(tmp)
}

fn direction_of(direction: MovedDirection) -> LinkDirection {
    match direction {
        MovedDirection::RunnerDials => LinkDirection::RunnerDials,
        MovedDirection::WraptDials => LinkDirection::WraptDials,
    }
}

/// What the previous configuration said about where Wrapt was.
fn previous_address(pairing: &PairingFile, runner: Option<&RunnerFile>) -> String {
    let link = runner
        .and_then(|r| r.link.as_ref())
        .or(pairing.link.as_ref());
    let core_url = runner
        .map(|r| r.core_url.as_str())
        .filter(|u| !u.is_empty())
        .unwrap_or(pairing.core_url.as_str());
    match link.map(|l| l.direction) {
        Some(LinkDirection::WraptDials) | None if core_url.is_empty() => {
            "Wrapt dialed this machine".to_owned()
        }
        _ => core_url.to_owned(),
    }
}

fn rewritten_link(link: Option<&LinkInfo>, direction: LinkDirection) -> Option<LinkInfo> {
    link.map(|l| LinkInfo {
        direction,
        wrapt_key: l.wrapt_key.clone(),
    })
}

/// Persists the move: both files are staged and fsynced first, then renamed (`runner.json`
/// before `pairing.json`, the confirmed state's authority first) and the directory is fsynced.
/// Nothing changes when anything fails.
///
/// # Errors
/// The I/O error of the first step that failed.
pub(super) fn persist(
    paths: &Paths,
    notice: &MovedNotice,
    now: i64,
) -> std::io::Result<MovedRecord> {
    // Held until the function returns (it is sync), so before the acknowledgement is awaited.
    let _state = paths.lock_state();
    let pairing: PairingFile = state::read_json(&paths.pairing())
        .ok_or_else(|| std::io::Error::other("there is no pairing to move"))?;
    let runner = if paths.core_token().exists() {
        state::read_json::<RunnerFile>(&paths.runner())
    } else {
        None
    };
    let direction = direction_of(notice.direction);
    let core_url = match notice.direction {
        MovedDirection::RunnerDials => notice.to.trim_end_matches('/').to_owned(),
        MovedDirection::WraptDials => String::new(),
    };
    let record = MovedRecord {
        from: previous_address(&pairing, runner.as_ref()),
        at: now,
        local_certificate: notice.local_certificate,
    };
    let new_pairing = PairingFile {
        core_url: core_url.clone(),
        link: rewritten_link(pairing.link.as_ref(), direction),
        moved: Some(record.clone()),
        ..pairing
    };
    let new_runner = runner.map(|r| RunnerFile {
        core_url,
        link: rewritten_link(r.link.as_ref(), direction),
        moved: Some(record.clone()),
        ..r
    });
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let result = (|| {
        if let Some(runner) = &new_runner {
            let bytes = serde_json::to_vec(runner).map_err(std::io::Error::other)?;
            staged.push((stage(&paths.runner(), &bytes)?, paths.runner()));
        }
        let bytes = serde_json::to_vec(&new_pairing).map_err(std::io::Error::other)?;
        staged.push((stage(&paths.pairing(), &bytes)?, paths.pairing()));
        for (tmp, target) in &staged {
            std::fs::rename(tmp, target)?;
        }
        std::fs::File::open(&paths.state)?.sync_all()
    })();
    if result.is_err() {
        for (tmp, _) in &staged {
            let _ = std::fs::remove_file(tmp);
        }
        // A staging failure may have left the half-written file of its own step too.
        let _ = std::fs::remove_file(tmp_of(&paths.runner()));
        let _ = std::fs::remove_file(tmp_of(&paths.pairing()));
    }
    result.map(|()| record)
}
