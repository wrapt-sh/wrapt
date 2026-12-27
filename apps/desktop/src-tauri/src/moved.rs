//! An address that answers "moved" (OV4g, D9): what the server's `410` problem says and which
//! part of it the app trusts. The moved server answers `GET /auth/options` (like every other
//! request except the version and health reads) with `410`, the problem `code: "moved"`, and the
//! extensions `moved_to` and `fallback_delete_at`.

use serde::Serialize;

use crate::join::{self, Target};
use crate::origin::Origin;

/// Where Wrapt moved to, as a moved server says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedFacts {
    /// A bare `https` origin, or a loopback `http` one (the rules of a Join address).
    pub moved_to: Origin,
    /// When the copy kept at the old address is deleted (RFC 3339), if the server said.
    pub delete_at: Option<String>,
}

/// What the picker shows for an entry that moved. Nothing re-points on its own: the person's
/// click on "Use the new address" (or "Open the new address" for the local server) does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MovedView {
    pub moved_to: String,
    pub delete_at: Option<String>,
    /// The entry is the Wrapt this app runs on this computer.
    pub local: bool,
}

/// The longest `fallback_delete_at` kept (a timestamp is far shorter).
const MAX_DATE_LEN: usize = 40;

/// Reads a response: `Some` only for a `410` problem with `code: "moved"` and a `moved_to` that
/// is a bare address a person may join. Anything else (a missing, malformed, `http` on another
/// host or path-carrying address) is ignored, so the entry looks like any other.
#[must_use]
pub fn from_problem(status: u16, body: &[u8]) -> Option<MovedFacts> {
    if status != 410 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    if value.get("code")?.as_str()? != "moved" {
        return None;
    }
    let to = value.get("moved_to")?.as_str()?;
    let Ok(Target::Bare(moved_to)) = join::parse(to, None) else {
        return None;
    };
    let delete_at = value
        .get("fallback_delete_at")
        .and_then(serde_json::Value::as_str)
        .filter(|s| s.len() <= MAX_DATE_LEN)
        .map(str::to_owned);
    Some(MovedFacts {
        moved_to,
        delete_at,
    })
}
