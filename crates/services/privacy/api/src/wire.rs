//! A call to a privacy handler that runs in another program: the input of the four operations as
//! it travels to a plugin that is a program of its own.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::handler::LegalHolds;
use crate::report::{Cutoffs, EraseMode};
use crate::subject::SubjectIdentifiers;

/// The input of `privacy/find`, `privacy/export`, `privacy/erase` and `privacy/expire`. The caller
/// is the system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrivacyCall {
    /// The entities under legal hold at this moment.
    pub holds: LegalHolds,
    /// The privacy request being served; `None` for a sweep.
    pub request: Option<Uuid>,
    /// What to do.
    pub operation: Operation,
}

/// One of the four operations with its input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    /// Count what the plugin holds about the person.
    Find(SubjectIdentifiers),
    /// Everything the plugin holds about the person.
    Export(SubjectIdentifiers),
    /// Delete, pseudonymize or redact it.
    Erase(SubjectIdentifiers, EraseMode),
    /// Delete what is older than the cut-off dates.
    Expire(Cutoffs),
}

impl Operation {
    /// The path of the operation below the contract's base path.
    #[must_use]
    pub const fn path(&self) -> &'static str {
        match self {
            Self::Find(_) => "privacy/find",
            Self::Export(_) => "privacy/export",
            Self::Erase(..) => "privacy/erase",
            Self::Expire(_) => "privacy/expire",
        }
    }
}
