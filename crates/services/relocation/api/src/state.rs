//! The vocabulary of the move: modes, states, steps and failure reasons (plan D1, D14).

use std::fmt;

use serde::{Deserialize, Serialize};

macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The text stored in the database and sent over the wire.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }

            /// Parses the stored text.
            #[must_use]
            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some($name::$variant),)+ _ => None }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

text_enum! {
    /// What the instance does with traffic (`relocation.instance.mode`, plan D1).
    Mode {
        /// Serves normally (no attempt, a draft, or only cancelled attempts).
        Normal => "normal",
        /// Frozen for a move: reads and sign-in only.
        Moving => "moving",
        /// The move committed: the instance only says where it went.
        Moved => "moved",
        /// A target that accepted a claim: fenced, serves only the move.
        Receiving => "receiving",
    }
}

text_enum! {
    /// The state of a source attempt (`relocation.attempt.state`, plan D1).
    AttemptState {
        /// The target is connected; nothing is frozen.
        Draft => "draft",
        /// The mode is `moving` and the drain runs.
        Freezing => "freezing",
        /// The bundle is being written.
        Exporting => "exporting",
        /// The bundle is being sent.
        Uploading => "uploading",
        /// The target restores.
        Restoring => "restoring",
        /// The target holds a verified copy and waits for the switch.
        Ready => "ready",
        /// A step failed; Retry or Cancel.
        Failed => "failed",
        /// The cutover committed (terminal).
        Moved => "moved",
        /// The attempt was cancelled (terminal).
        Cancelled => "cancelled",
    }
}

text_enum! {
    /// The state of a target receive (`relocation.receive.state`, plan D1).
    ReceiveState {
        /// Fenced, waiting for a bundle.
        Claimed => "claimed",
        /// Parts arrive.
        Receiving => "receiving",
        /// The restore runs.
        Restoring => "restoring",
        /// Keys, tombstones and the rest are being verified.
        Verifying => "verifying",
        /// Verified; waits for the commit.
        Ready => "ready",
        /// The instance left its fence (terminal).
        Committed => "committed",
        /// A step failed; waits for a discard.
        Failed => "failed",
        /// Cancelled and released: a fresh instance again (terminal).
        Released => "released",
        /// The source reopened; a later commit is refused (terminal).
        Aborted => "aborted",
    }
}

text_enum! {
    /// The step a failure belongs to (plan D1 and the failure matrix).
    Step {
        /// The drain after the freeze began.
        Freezing => "freezing",
        /// Writing the bundle.
        Exporting => "exporting",
        /// Sending the bundle.
        Uploading => "uploading",
        /// The target restoring it.
        Restoring => "restoring",
        /// The target verifying keys and tombstones.
        Verifying => "verifying",
    }
}

text_enum! {
    /// The decision about an open host-runner thread (plan D13).
    ThreadDecision {
        /// End it at the freeze.
        End => "end",
        /// Leave it suspended on this computer.
        LeaveSuspended => "leave_suspended",
    }
}

impl AttemptState {
    /// Whether the attempt is over for good.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Moved | Self::Cancelled)
    }

    /// Whether a step of the move is running on the source (`freezing` to `restoring`).
    #[must_use]
    pub const fn is_running(self) -> bool {
        matches!(
            self,
            Self::Freezing | Self::Exporting | Self::Uploading | Self::Restoring
        )
    }
}

impl ReceiveState {
    /// Whether the receive is over for good.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Committed | Self::Released | Self::Aborted)
    }
}

/// Why a step failed: the stable reason codes of the failure matrix and the target's refusals.
/// The page shows the step and the reason; `detail` (free text, redacted) rides beside it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FailureReason(String);

impl FailureReason {
    /// Jobs, processes or erasures were still active at the freeze timeout.
    pub const NOT_QUIET: &'static str = "not_quiet";
    /// A step was interrupted by a restart.
    pub const INTERRUPTED: &'static str = "interrupted";
    /// The server was told to delete the copy, and it is not empty yet.
    pub const EMPTYING: &'static str = "emptying";
    /// A part or the bundle did not decrypt or parse.
    pub const BUNDLE_CORRUPT: &'static str = "bundle_corrupt";
    /// The bundle's format is unknown.
    pub const BUNDLE_FORMAT_UNKNOWN: &'static str = "bundle_format_unknown";
    /// The bundle has a migration the target does not embed.
    pub const BUNDLE_NEWER: &'static str = "bundle_newer";
    /// A migration's checksum differs between the bundle and the target.
    pub const BUNDLE_INCOMPATIBLE: &'static str = "bundle_incompatible";
    /// The bundle holds a schema the target does not know.
    pub const UNKNOWN_SCHEMA: &'static str = "unknown_schema";
    /// A schema the target does not own is in the way of the restore.
    pub const FOREIGN_SCHEMA: &'static str = "foreign_schema";
    /// A role the restore needs does not exist and cannot be created.
    pub const MISSING_ROLE: &'static str = "missing_role";
    /// A key's check value or probe did not match.
    pub const KEY_MISMATCH: &'static str = "key_mismatch";
    /// Erasures were not fully replayed on the target.
    pub const ERASURE_UNFINISHED: &'static str = "erasure_unfinished";
    /// A plugin that is a program of its own cannot move, or does not run on the target. The
    /// detail names it and says what to do.
    pub const PLUGINS: &'static str = "plugins";
    /// The database dump or restore tool failed.
    pub const PG_TOOL_FAILED: &'static str = "pg_tool_failed";
    /// A Postgres tool is not installed.
    pub const PG_TOOL_MISSING: &'static str = "pg_tool_missing";

    /// A reason from its code.
    #[must_use]
    pub fn new(code: impl Into<String>) -> Self {
        Self(code.into())
    }

    /// The code.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FailureReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What one key's probe found (plan D5); defined in `wrapt-core` so platform crates can return it.
pub use wrapt_core::KeyProbe;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn check<T>(all: &[T], name: fn(T) -> &'static str, parse: fn(&str) -> Option<T>)
    where
        T: Copy + PartialEq + std::fmt::Debug + Serialize + for<'de> Deserialize<'de>,
    {
        for v in all {
            let text = name(*v);
            assert_eq!(parse(text), Some(*v), "{text}");
            // The wire form is the stored text.
            assert_eq!(serde_json::to_string(v).unwrap(), format!("\"{text}\""));
            assert_eq!(
                serde_json::from_str::<T>(&format!("\"{text}\"")).unwrap(),
                *v
            );
        }
        assert_eq!(parse("nonsense"), None);
    }

    #[test]
    fn every_vocabulary_value_round_trips_through_its_text_and_serde() {
        check(Mode::ALL, Mode::as_str, Mode::parse);
        check(AttemptState::ALL, AttemptState::as_str, AttemptState::parse);
        check(ReceiveState::ALL, ReceiveState::as_str, ReceiveState::parse);
        check(Step::ALL, Step::as_str, Step::parse);
        check(
            ThreadDecision::ALL,
            ThreadDecision::as_str,
            ThreadDecision::parse,
        );
        assert_eq!(AttemptState::ALL.len(), 9);
        assert_eq!(ReceiveState::ALL.len(), 9);
    }

    #[test]
    fn a_key_probe_serialises_with_its_result_and_reason() {
        assert_eq!(serde_json::to_value(KeyProbe::Ok).unwrap()["result"], "ok");
        let failed = serde_json::to_value(KeyProbe::Failed("privacy.replay".into())).unwrap();
        assert_eq!(failed["result"], "failed");
        assert_eq!(failed["reason"], "privacy.replay");
        assert_eq!(
            serde_json::from_value::<KeyProbe>(serde_json::json!({"result": "empty"})).unwrap(),
            KeyProbe::Empty
        );
    }
}
