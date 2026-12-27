//! What the machine knows about its confirmed pairing, read (never written) from the runner
//! agent's state directory: the pinned Wrapt key, the pairing id and its own fingerprint.

use std::path::Path;

use wrapt_runner_link::PeerKey;
use wrapt_runner_pairing::PublicKey;

use crate::runner_agent::state::{self, PairingFile, Paths, RunnerFile};

/// The pairing's facts a grant is verified against (plan D2).
#[derive(Debug, Clone)]
pub struct MachineIdentity {
    /// The pairing id.
    pub pairing: String,
    /// The pinned Wrapt link key.
    pub wrapt_key: PeerKey,
    /// This machine's `SHA256:…` fingerprint.
    pub fingerprint: String,
}

/// Reads the identity of a **confirmed** pairing (its account token exists); `None` when the
/// machine is unpaired, unconfirmed or has no link key.
#[must_use]
pub fn load_identity(state_dir: &Path) -> Option<MachineIdentity> {
    let paths = Paths::new(state_dir, state_dir);
    if !paths.core_token().exists() {
        return None;
    }
    let pairing: PairingFile = state::read_json(&paths.pairing())?;
    let runner: Option<RunnerFile> = state::read_json(&paths.runner());
    let link = runner.and_then(|r| r.link).or(pairing.link)?;
    let wrapt_key = PeerKey::from_openssh(&link.wrapt_key).ok()?;
    let fingerprint = PublicKey::parse(
        std::fs::read_to_string(paths.machine_key_pub())
            .ok()?
            .trim(),
    )
    .ok()?
    .fingerprint();
    Some(MachineIdentity {
        pairing: pairing.pairing_id,
        wrapt_key,
        fingerprint,
    })
}
