//! The exit-code table of ADR-0012 and the error type every command returns.

use std::process::ExitCode;
use std::str::FromStr;

use serde_json::{Value, json};
use wrapt_core::ErrorCode;

/// The exit code for a problem or tool-error `code`. Unknown strings exit 1.
///
/// The match over [`ErrorCode`] is exhaustive on purpose: a new code must be placed in the
/// table here.
#[must_use]
pub fn exit_for_code(code: &str) -> u8 {
    let Ok(code) = ErrorCode::from_str(code) else {
        return 1;
    };
    match code {
        ErrorCode::MalformedRequest
        | ErrorCode::UnknownField
        | ErrorCode::InvalidQuery
        | ErrorCode::ValidationFailed => 2,
        ErrorCode::Unauthenticated | ErrorCode::StepUpRequired => 3,
        ErrorCode::NotFound => 4,
        ErrorCode::Forbidden | ErrorCode::OnboardingRequired => 5,
        ErrorCode::Conflict
        | ErrorCode::VersionConflict
        | ErrorCode::IdempotencyInProgress
        | ErrorCode::ProposalStale
        | ErrorCode::RevertConflict
        | ErrorCode::SuggestionEdited
        | ErrorCode::AskRunning
        | ErrorCode::AskClosed
        | ErrorCode::AskAccessChanged
        | ErrorCode::IdempotencyKeyReused
        | ErrorCode::OnboardingIncomplete
        | ErrorCode::FirstInviteChecklistIncomplete
        | ErrorCode::AccountRequired
        | ErrorCode::ProjectArchived
        | ErrorCode::ProjectsIsolationOff
        | ErrorCode::ProjectsCurrencyGuardsMissing
        | ErrorCode::ProjectCurrencyHasAmounts
        | ErrorCode::ProjectsIsolationGuarded
        | ErrorCode::MeetingsShareModuleOff
        | ErrorCode::MeetingsShareRestricted
        | ErrorCode::MeetingsShareHome
        | ErrorCode::PushKeyChanged
        | ErrorCode::MailSetInConfig
        | ErrorCode::VaultUnavailable
        | ErrorCode::Moved => 6,
        ErrorCode::ProjectModuleDisabled => 4,
        ErrorCode::ProjectRequired | ErrorCode::ProjectModuleNotSwitchable => 2,
        ErrorCode::RateLimited => 7,
        ErrorCode::CursorMismatch
        | ErrorCode::MethodNotAllowed
        | ErrorCode::PayloadTooLarge
        | ErrorCode::UnsupportedMediaType
        | ErrorCode::PreconditionRequired
        | ErrorCode::Internal
        | ErrorCode::ServiceUnavailable => 1,
    }
}

/// A failed command: the exit code and the JSON that goes to stderr.
#[derive(Debug, Clone, PartialEq)]
pub struct CliError {
    /// The process exit code.
    pub exit: u8,
    /// The document written to stderr: a problem, a tool error or the CLI's own
    /// `{code, message, retryable, hint}`.
    pub body: Value,
}

impl CliError {
    /// A CLI-side error with the exit code of `code`.
    #[must_use]
    pub fn new(
        code: &str,
        message: impl Into<String>,
        retryable: bool,
        hint: Option<&str>,
    ) -> Self {
        Self {
            exit: exit_for_code(code),
            body: json!({
                "code": code,
                "message": message.into(),
                "retryable": retryable,
                "hint": hint,
            }),
        }
    }

    /// An error with an explicit exit code.
    #[must_use]
    pub fn with_exit(exit: u8, code: &str, message: impl Into<String>, hint: Option<&str>) -> Self {
        let mut e = Self::new(code, message, false, hint);
        e.exit = exit;
        e
    }

    /// A transport or other failure that exits 1.
    #[must_use]
    pub fn failure(message: impl Into<String>) -> Self {
        Self::with_exit(1, "cli_error", message, None)
    }

    /// A network failure (exit 1, retryable).
    #[must_use]
    pub fn network(message: impl Into<String>) -> Self {
        let mut e = Self::failure(message);
        e.body["code"] = Value::from("network_error");
        e.body["retryable"] = Value::from(true);
        e.body["hint"] = Value::from("Check the server address with --server or WRAPT_URL.");
        e
    }

    /// A bad argument that clap could not catch (exit 2).
    #[must_use]
    pub fn usage(message: impl Into<String>) -> Self {
        Self::with_exit(2, "malformed_request", message, None)
    }

    /// A server document that carries a machine `code`: exits by the table and is written as is.
    #[must_use]
    pub fn from_document(document: Value) -> Option<Self> {
        let code = document.get("code")?.as_str()?;
        Some(Self {
            exit: exit_for_code(code),
            body: document,
        })
    }

    /// The exit code as a process exit code.
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        ExitCode::from(self.exit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_matches_adr_0012() {
        let expect = [
            ("malformed_request", 2),
            ("unknown_field", 2),
            ("invalid_query", 2),
            ("validation_failed", 2),
            ("unauthenticated", 3),
            ("step_up_required", 3),
            ("not_found", 4),
            ("forbidden", 5),
            ("conflict", 6),
            ("version_conflict", 6),
            ("idempotency_in_progress", 6),
            ("proposal_stale", 6),
            ("revert_conflict", 6),
            ("suggestion_edited", 6),
            ("idempotency_key_reused", 6),
            ("project.required", 2),
            ("project.module_not_switchable", 2),
            ("project.module_disabled", 4),
            ("project.archived", 6),
            ("projects.isolation_off", 6),
            ("projects.currency_guards_missing", 6),
            ("project.currency_has_amounts", 6),
            ("projects.isolation_guarded", 6),
            ("meetings.share_module_off", 6),
            ("meetings.share_restricted", 6),
            ("meetings.share_home", 6),
            ("rate_limited", 7),
            ("internal", 1),
            ("service_unavailable", 1),
            ("something_new", 1),
        ];
        for (code, exit) in expect {
            assert_eq!(exit_for_code(code), exit, "{code}");
        }
    }

    #[test]
    fn every_code_has_an_exit() {
        for code in ErrorCode::ALL {
            assert!((1..=7).contains(&exit_for_code(code.as_str())));
        }
    }
}
