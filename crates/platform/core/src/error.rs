//! Error codes and RFC 9457 problem details (ADR-0004).
//!
//! [`ErrorCode`] is the single mapping from a machine code to its string and HTTP status; every
//! crate's error enum implements [`HasErrorCode`]. The enum is exhaustive on purpose: a new code
//! breaks every `match` at compile time inside the workspace (ADR-0001). `proposed` (202) is an
//! outcome, not an error, and is not a code here.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::id::RequestId;

/// Declares [`ErrorCode`] and everything derived from it (`ALL`, `as_str`, `status`, `title`)
/// from one table, so a variant cannot be missing from any of them.
macro_rules! error_codes {
    ($($(#[$doc:meta])* $variant:ident = ($wire:literal, $status:literal, $title:literal),)+) => {
        /// A stable machine-readable error code (ADR-0004). Agents branch on these.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
        #[serde(rename_all = "snake_case")]
        pub enum ErrorCode {
            $($(#[$doc])* $variant,)+
        }

        impl ErrorCode {
            /// Every code, in table order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The wire string, e.g. `version_conflict`.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire,)+ }
            }

            /// The HTTP status of this code.
            #[must_use]
            pub const fn status(self) -> u16 {
                match self { $(Self::$variant => $status,)+ }
            }

            /// A short human-readable title for the problem document.
            #[must_use]
            pub const fn title(self) -> &'static str {
                match self { $(Self::$variant => $title,)+ }
            }
        }
    };
}

// A dotted wire name (`project.required`) cannot come from `rename_all = "snake_case"`: its
// variant carries an explicit `#[serde(rename = ...)]` beside the table literal (utoipa needs the
// literal in the attribute itself), and the `code_table` test keeps the two equal.
error_codes! {
    /// 400: the request body or parameters could not be parsed.
    MalformedRequest = ("malformed_request", 400, "Malformed request"),
    /// 400: the body has a field the endpoint does not know.
    UnknownField = ("unknown_field", 400, "Unknown field"),
    /// 400: the query is invalid (unknown field, bad operator, over a limit).
    InvalidQuery = ("invalid_query", 400, "Invalid query"),
    /// 400: a cursor was reused with a different query.
    CursorMismatch = ("cursor_mismatch", 400, "Cursor mismatch"),
    /// 401: missing or expired credentials.
    Unauthenticated = ("unauthenticated", 401, "Unauthenticated"),
    /// 403: the caller can see the resource but may not perform the action.
    Forbidden = ("forbidden", 403, "Forbidden"),
    /// 403: a sensitive action needs a recent authentication.
    StepUpRequired = ("step_up_required", 403, "Step-up required"),
    /// 403: the person has not finished the first-run checklist (ADR-0109).
    OnboardingRequired = ("onboarding_required", 403, "Onboarding required"),
    /// 404: missing or not visible to the caller.
    NotFound = ("not_found", 404, "Not found"),
    /// 405: the route exists but not for this method.
    MethodNotAllowed = ("method_not_allowed", 405, "Method not allowed"),
    /// 409: unique violation.
    Conflict = ("conflict", 409, "Conflict"),
    /// 409: the instance is in local mode (one person, no credential), so no person may be added
    /// until the owner creates their account (OV1b).
    AccountRequired = ("account_required", 409, "Account required"),
    /// 409: the first-run checklist still has required steps open (ADR-0109).
    OnboardingIncomplete = ("onboarding_incomplete", 409, "Onboarding incomplete"),
    /// 409: the instance's first invite needs the first-invite checklist green first (OV5d,
    /// ADR-0125); the problem lists the blocking items.
    FirstInviteChecklistIncomplete = (
        "first_invite_checklist_incomplete",
        409,
        "First invite checklist incomplete"
    ),
    /// 409: the same idempotency key is still running.
    IdempotencyInProgress = ("idempotency_in_progress", 409, "Idempotency key in progress"),
    /// 409: a proposal's base version no longer matches the entity.
    ProposalStale = ("proposal_stale", 409, "Proposal is stale"),
    /// 409: the target changed since a proposal was applied.
    RevertConflict = ("revert_conflict", 409, "Revert conflict"),
    /// 409: a producer tried to change a suggested task that a person has already edited (ADR-0030).
    SuggestionEdited = ("suggestion_edited", 409, "Suggestion edited"),
    /// 409: one of the person's Ask turns is still running (ADR-0129).
    AskRunning = ("ask_running", 409, "An answer is still running"),
    /// 409: the ask takes no follow-up: closed, withheld, expired or at six turns (ADR-0129).
    AskClosed = ("ask_closed", 409, "Ask closed"),
    /// 409: an Ask answer is withheld because the asker's access changed since it was written; the
    /// `error.code` of a turn or a read, never the status of a whole response (ADR-0129).
    AskAccessChanged = ("ask_access_changed", 409, "Access changed"),
    /// 412: `If-Match` mismatch.
    VersionConflict = ("version_conflict", 412, "Version conflict"),
    /// 413: the request body is over the size limit.
    PayloadTooLarge = ("payload_too_large", 413, "Payload too large"),
    /// 415: the request body is not JSON.
    UnsupportedMediaType = ("unsupported_media_type", 415, "Unsupported media type"),
    /// 422: semantic validation failed.
    ValidationFailed = ("validation_failed", 422, "Validation failed"),
    /// 422: the idempotency key was reused with a different body.
    IdempotencyKeyReused = ("idempotency_key_reused", 422, "Idempotency key reused"),
    /// 428: an agent update came without `If-Match` or `expected_version`.
    PreconditionRequired = ("precondition_required", 428, "Precondition required"),
    /// 422: the request needs a project and carries none (ADR-0112).
    #[serde(rename = "project.required")]
    ProjectRequired = ("project.required", 422, "Project required"),
    /// 404: the module is switched off in the project (ADR-0112).
    #[serde(rename = "project.module_disabled")]
    ProjectModuleDisabled = ("project.module_disabled", 404, "Module disabled in project"),
    /// 409: the project is archived and read-only (ADR-0112).
    #[serde(rename = "project.archived")]
    ProjectArchived = ("project.archived", 409, "Project archived"),
    /// 409: project isolation is off, so a second project, members beyond the first project and
    /// module switches are not allowed yet (ADR-0112).
    #[serde(rename = "projects.isolation_off")]
    ProjectsIsolationOff = ("projects.isolation_off", 409, "Project isolation is off"),
    /// 409: a registered module that stores amounts has no currency guard (ADR-0112).
    #[serde(rename = "projects.currency_guards_missing")]
    ProjectsCurrencyGuardsMissing = (
        "projects.currency_guards_missing",
        409,
        "Currency guards missing"
    ),
    /// 409: the project's currency cannot change while a module holds amounts (ADR-0112).
    #[serde(rename = "project.currency_has_amounts")]
    ProjectCurrencyHasAmounts = ("project.currency_has_amounts", 409, "Project holds amounts"),
    /// 422: the module is part of the platform, not a switchable module (ADR-0112).
    #[serde(rename = "project.module_not_switchable")]
    ProjectModuleNotSwitchable = (
        "project.module_not_switchable",
        422,
        "Module cannot be switched"
    ),
    /// 409: `projects.isolation` is written only by `:activateIsolation` (ADR-0112).
    #[serde(rename = "projects.isolation_guarded")]
    ProjectsIsolationGuarded = ("projects.isolation_guarded", 409, "Isolation setting is guarded"),
    /// 409: the target project has Meetings switched off, so a meeting cannot be shared into it
    /// (ADR-0112, PJ4S).
    #[serde(rename = "meetings.share_module_off")]
    MeetingsShareModuleOff = (
        "meetings.share_module_off",
        409,
        "Meetings is off in the target project"
    ),
    /// 409: a restricted (private) meeting cannot be shared with a project (ADR-0112, PJ4S).
    #[serde(rename = "meetings.share_restricted")]
    MeetingsShareRestricted = (
        "meetings.share_restricted",
        409,
        "A restricted meeting cannot be shared"
    ),
    /// 409: the target project is the meeting's own project (ADR-0112, PJ4S).
    #[serde(rename = "meetings.share_home")]
    MeetingsShareHome = (
        "meetings.share_home",
        409,
        "The meeting already belongs to that project"
    ),
    /// 409: the browser subscribed with a push key that is no longer the active one; fetch
    /// `GET /me/push-config` and subscribe again (ADR-0116).
    #[serde(rename = "push.key_changed")]
    PushKeyChanged = ("push.key_changed", 409, "Push key changed"),
    /// 409: the instance mail is set in the server configuration, so the settings cannot change
    /// it (OS6j).
    #[serde(rename = "mail_set_in_config")]
    MailSetInConfig = ("mail_set_in_config", 409, "Mail is set in the server configuration"),
    /// 409: the server has no encryption key, so a secret cannot be stored (OS6j).
    #[serde(rename = "vault_unavailable")]
    VaultUnavailable = ("vault_unavailable", 409, "No encryption key is configured"),
    /// 410: the instance moved to another server; the problem's `moved_to` names the new origin
    /// (OV4f, ADR-0125 section 5).
    Moved = ("moved", 410, "Wrapt moved"),
    /// 429: rate limit exceeded.
    RateLimited = ("rate_limited", 429, "Rate limited"),
    /// 500: an unexpected server error.
    Internal = ("internal", 500, "Internal error"),
    /// 503: a dependency is unavailable.
    ServiceUnavailable = ("service_unavailable", 503, "Service unavailable"),
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not an [`ErrorCode`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown error code {0:?}")]
pub struct UnknownErrorCode(pub String);

impl FromStr for ErrorCode {
    type Err = UnknownErrorCode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|c| c.as_str() == s)
            .ok_or_else(|| UnknownErrorCode(s.to_owned()))
    }
}

impl HasErrorCode for UnknownErrorCode {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::MalformedRequest
    }
}

/// Implemented by every crate's error type so each variant maps to a code (ADR-0001).
pub trait HasErrorCode {
    /// The code of this error.
    fn error_code(&self) -> ErrorCode;

    /// A problem document for this error with no detail; the HTTP layer adds detail and instance.
    fn problem(&self) -> Problem {
        Problem::new(self.error_code())
    }
}

impl HasErrorCode for ErrorCode {
    fn error_code(&self) -> ErrorCode {
        *self
    }
}

/// One field-level problem in `errors`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct FieldError {
    /// JSON pointer to the offending field, e.g. `/title`.
    pub pointer: String,
    /// A field-level code such as `too_long`.
    pub code: String,
    /// A human-readable message.
    pub message: String,
}

impl FieldError {
    /// Builds a field error.
    #[must_use]
    pub fn new(
        pointer: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            pointer: pointer.into(),
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Member names the typed fields own; extensions may not reuse them.
const RESERVED: [&str; 8] = [
    "type",
    "title",
    "status",
    "code",
    "detail",
    "instance",
    "request_id",
    "errors",
];

/// An RFC 9457 `application/problem+json` document.
///
/// Problems are exchanged, not just produced, so unknown members on input are kept in
/// [`Problem::extensions`] and written back flattened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    /// `/problems/<code>`.
    #[serde(rename = "type")]
    pub type_: String,
    /// Short summary.
    pub title: String,
    /// HTTP status.
    pub status: u16,
    /// Machine code.
    pub code: ErrorCode,
    /// Explanation specific to this occurrence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The request path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// The request id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    /// Field-level problems.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldError>,
    #[serde(flatten)]
    extensions: Map<String, Value>,
}

impl Problem {
    /// A problem for `code`; type, title and status derive from it.
    #[must_use]
    pub fn new(code: ErrorCode) -> Self {
        Self {
            type_: format!("/problems/{code}"),
            title: code.title().to_owned(),
            status: code.status(),
            code,
            detail: None,
            instance: None,
            request_id: None,
            errors: Vec::new(),
            extensions: Map::new(),
        }
    }

    /// Sets `detail`.
    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Sets `instance`.
    #[must_use]
    pub fn instance(mut self, instance: impl Into<String>) -> Self {
        self.instance = Some(instance.into());
        self
    }

    /// Sets `request_id`.
    #[must_use]
    pub const fn request_id(mut self, id: RequestId) -> Self {
        self.request_id = Some(id);
        self
    }

    /// Appends a field error.
    #[must_use]
    pub fn field_error(mut self, error: FieldError) -> Self {
        self.errors.push(error);
        self
    }

    /// Replaces the field errors.
    #[must_use]
    pub fn errors(mut self, errors: Vec<FieldError>) -> Self {
        self.errors = errors;
        self
    }

    /// Adds an extension member such as `current_version`. A name that a standard member owns
    /// (`status`, `code`, ...) is ignored so a problem can never contain a duplicate key.
    #[must_use]
    pub fn extension(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        let name = name.into();
        if !RESERVED.contains(&name.as_str()) {
            self.extensions.insert(name, value.into());
        }
        self
    }

    /// The extension members.
    #[must_use]
    pub const fn extensions(&self) -> &Map<String, Value> {
        &self.extensions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestion_edited_is_a_registered_conflict() {
        let code = "suggestion_edited".parse::<ErrorCode>().unwrap();
        assert_eq!(code.as_str(), "suggestion_edited");
        assert_eq!(code.status(), 409);
        assert_eq!(code.title(), "Suggestion edited");
        assert_eq!(
            serde_json::to_value(code).unwrap(),
            json!("suggestion_edited")
        );
    }
    use crate::id::RequestId;
    use rstest::rstest;
    use serde_json::json;

    #[rstest]
    #[case(ErrorCode::MalformedRequest, "malformed_request", 400)]
    #[case(ErrorCode::UnknownField, "unknown_field", 400)]
    #[case(ErrorCode::InvalidQuery, "invalid_query", 400)]
    #[case(ErrorCode::CursorMismatch, "cursor_mismatch", 400)]
    #[case(ErrorCode::Unauthenticated, "unauthenticated", 401)]
    #[case(ErrorCode::Forbidden, "forbidden", 403)]
    #[case(ErrorCode::StepUpRequired, "step_up_required", 403)]
    #[case(ErrorCode::OnboardingRequired, "onboarding_required", 403)]
    #[case(ErrorCode::AccountRequired, "account_required", 409)]
    #[case(ErrorCode::OnboardingIncomplete, "onboarding_incomplete", 409)]
    #[case(
        ErrorCode::FirstInviteChecklistIncomplete,
        "first_invite_checklist_incomplete",
        409
    )]
    #[case(ErrorCode::NotFound, "not_found", 404)]
    #[case(ErrorCode::MethodNotAllowed, "method_not_allowed", 405)]
    #[case(ErrorCode::Conflict, "conflict", 409)]
    #[case(ErrorCode::IdempotencyInProgress, "idempotency_in_progress", 409)]
    #[case(ErrorCode::ProposalStale, "proposal_stale", 409)]
    #[case(ErrorCode::RevertConflict, "revert_conflict", 409)]
    #[case(ErrorCode::SuggestionEdited, "suggestion_edited", 409)]
    #[case(ErrorCode::AskRunning, "ask_running", 409)]
    #[case(ErrorCode::AskClosed, "ask_closed", 409)]
    #[case(ErrorCode::AskAccessChanged, "ask_access_changed", 409)]
    #[case(ErrorCode::VersionConflict, "version_conflict", 412)]
    #[case(ErrorCode::PayloadTooLarge, "payload_too_large", 413)]
    #[case(ErrorCode::UnsupportedMediaType, "unsupported_media_type", 415)]
    #[case(ErrorCode::ValidationFailed, "validation_failed", 422)]
    #[case(ErrorCode::IdempotencyKeyReused, "idempotency_key_reused", 422)]
    #[case(ErrorCode::PreconditionRequired, "precondition_required", 428)]
    #[case(ErrorCode::Moved, "moved", 410)]
    #[case(ErrorCode::RateLimited, "rate_limited", 429)]
    #[case(ErrorCode::Internal, "internal", 500)]
    #[case(ErrorCode::ServiceUnavailable, "service_unavailable", 503)]
    #[case(ErrorCode::ProjectRequired, "project.required", 422)]
    #[case(ErrorCode::ProjectModuleDisabled, "project.module_disabled", 404)]
    #[case(ErrorCode::ProjectArchived, "project.archived", 409)]
    #[case(ErrorCode::ProjectsIsolationOff, "projects.isolation_off", 409)]
    #[case(
        ErrorCode::ProjectsCurrencyGuardsMissing,
        "projects.currency_guards_missing",
        409
    )]
    #[case(
        ErrorCode::ProjectCurrencyHasAmounts,
        "project.currency_has_amounts",
        409
    )]
    #[case(
        ErrorCode::ProjectModuleNotSwitchable,
        "project.module_not_switchable",
        422
    )]
    #[case(ErrorCode::ProjectsIsolationGuarded, "projects.isolation_guarded", 409)]
    #[case(ErrorCode::MeetingsShareModuleOff, "meetings.share_module_off", 409)]
    #[case(ErrorCode::MeetingsShareRestricted, "meetings.share_restricted", 409)]
    #[case(ErrorCode::MeetingsShareHome, "meetings.share_home", 409)]
    #[case(ErrorCode::PushKeyChanged, "push.key_changed", 409)]
    #[case(ErrorCode::MailSetInConfig, "mail_set_in_config", 409)]
    #[case(ErrorCode::VaultUnavailable, "vault_unavailable", 409)]
    fn code_table(#[case] code: ErrorCode, #[case] text: &str, #[case] status: u16) {
        assert_eq!(code.as_str(), text);
        assert_eq!(code.status(), status);
        assert_eq!(code.to_string(), text);
        assert_eq!(text.parse::<ErrorCode>().unwrap(), code);
        assert_eq!(serde_json::to_value(code).unwrap(), json!(text));
        assert_eq!(
            serde_json::from_value::<ErrorCode>(json!(text)).unwrap(),
            code
        );
        assert!(ErrorCode::ALL.contains(&code));
    }

    #[test]
    fn all_lists_every_code_once_and_has_no_proposed() {
        let mut names: Vec<_> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total);
        assert!(!names.contains(&"proposed"));
        assert!("proposed".parse::<ErrorCode>().is_err());
        assert!(serde_json::from_value::<ErrorCode>(json!("proposed")).is_err());
    }

    /// A new variant breaks this `match` (no wildcard), forcing it to be added here, and the
    /// loop then proves it is in `ALL` exactly once and round-trips through `FromStr`.
    #[test]
    fn every_variant_is_in_all_and_parses_back() {
        let mut seen = 0;
        for &c in ErrorCode::ALL {
            match c {
                ErrorCode::MalformedRequest
                | ErrorCode::UnknownField
                | ErrorCode::InvalidQuery
                | ErrorCode::CursorMismatch
                | ErrorCode::Unauthenticated
                | ErrorCode::Forbidden
                | ErrorCode::StepUpRequired
                | ErrorCode::OnboardingRequired
                | ErrorCode::AccountRequired
                | ErrorCode::OnboardingIncomplete
                | ErrorCode::FirstInviteChecklistIncomplete
                | ErrorCode::NotFound
                | ErrorCode::MethodNotAllowed
                | ErrorCode::Conflict
                | ErrorCode::IdempotencyInProgress
                | ErrorCode::ProposalStale
                | ErrorCode::RevertConflict
                | ErrorCode::SuggestionEdited
                | ErrorCode::AskRunning
                | ErrorCode::AskClosed
                | ErrorCode::AskAccessChanged
                | ErrorCode::VersionConflict
                | ErrorCode::PayloadTooLarge
                | ErrorCode::UnsupportedMediaType
                | ErrorCode::ValidationFailed
                | ErrorCode::IdempotencyKeyReused
                | ErrorCode::PreconditionRequired
                | ErrorCode::Moved
                | ErrorCode::RateLimited
                | ErrorCode::Internal
                | ErrorCode::ServiceUnavailable
                | ErrorCode::ProjectRequired
                | ErrorCode::ProjectModuleDisabled
                | ErrorCode::ProjectArchived
                | ErrorCode::ProjectsIsolationOff
                | ErrorCode::ProjectsCurrencyGuardsMissing
                | ErrorCode::ProjectCurrencyHasAmounts
                | ErrorCode::ProjectModuleNotSwitchable
                | ErrorCode::ProjectsIsolationGuarded
                | ErrorCode::MeetingsShareModuleOff
                | ErrorCode::MeetingsShareRestricted
                | ErrorCode::MeetingsShareHome
                | ErrorCode::PushKeyChanged
                | ErrorCode::MailSetInConfig
                | ErrorCode::VaultUnavailable => seen += 1,
            }
            assert_eq!(ErrorCode::ALL.iter().filter(|x| **x == c).count(), 1);
            assert_eq!(c.as_str().parse::<ErrorCode>(), Ok(c));
            assert!(!c.title().is_empty());
        }
        assert_eq!(seen, ErrorCode::ALL.len());
    }

    #[test]
    fn project_codes_are_problem_documents_with_dotted_types() {
        let p = Problem::new(ErrorCode::ProjectModuleDisabled);
        assert_eq!(p.type_, "/problems/project.module_disabled");
        assert_eq!(p.status, 404);
        assert_eq!(
            serde_json::to_value(&p).unwrap()["code"],
            json!("project.module_disabled")
        );
    }

    #[test]
    fn every_status_is_an_error_status() {
        for c in ErrorCode::ALL {
            assert!((400..=599).contains(&c.status()), "{c}");
        }
    }

    #[test]
    fn unknown_error_code_is_a_malformed_request() {
        let err = "nope".parse::<ErrorCode>().unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::MalformedRequest);
    }

    #[test]
    fn titles_are_human_readable() {
        assert_eq!(ErrorCode::RevertConflict.title(), "Revert conflict");
        assert_eq!(ErrorCode::VersionConflict.title(), "Version conflict");
        assert_eq!(ErrorCode::NotFound.title(), "Not found");
        assert_eq!(ErrorCode::Internal.title(), "Internal error");
    }

    #[test]
    fn adr_0004_version_conflict_example() {
        let rid: RequestId = "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a11".parse().unwrap();
        let problem = Problem::new(ErrorCode::VersionConflict)
            .detail("T-205 changed since version 12 (current version 13).")
            .instance("/api/v1/tasks/T-205")
            .request_id(rid)
            .extension("current_version", json!(13))
            .field_error(FieldError::new("/title", "too_long", "max 256 characters"));
        let expected = json!({
            "type": "/problems/version_conflict",
            "title": "Version conflict",
            "status": 412,
            "code": "version_conflict",
            "detail": "T-205 changed since version 12 (current version 13).",
            "instance": "/api/v1/tasks/T-205",
            "request_id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a11",
            "current_version": 13,
            "errors": [{ "pointer": "/title", "code": "too_long", "message": "max 256 characters" }]
        });
        assert_eq!(serde_json::to_value(&problem).unwrap(), expected);
        let back: Problem = serde_json::from_value(expected).unwrap();
        assert_eq!(back, problem);
        assert_eq!(back.extensions().get("current_version"), Some(&json!(13)));
    }

    #[test]
    fn empty_errors_and_none_fields_are_omitted() {
        let v = serde_json::to_value(Problem::new(ErrorCode::NotFound)).unwrap();
        assert_eq!(
            v,
            json!({"type":"/problems/not_found","title":"Not found","status":404,"code":"not_found"})
        );
    }

    #[test]
    fn unknown_members_land_in_extensions() {
        let v = json!({
            "type": "/problems/rate_limited", "title": "Rate limited", "status": 429,
            "code": "rate_limited", "retry_after": 7, "nested": {"a": [1, 2]}
        });
        let p: Problem = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(p.extensions().get("retry_after"), Some(&json!(7)));
        assert_eq!(p.extensions().len(), 2);
        assert_eq!(serde_json::to_value(&p).unwrap(), v);
    }

    #[test]
    fn extensions_cannot_shadow_standard_members() {
        let p = Problem::new(ErrorCode::Conflict)
            .extension("status", json!(200))
            .extension("x", json!(1));
        assert_eq!(p.status, 409);
        assert!(p.extensions().get("status").is_none());
        assert!(p.extensions().get("x").is_some());
    }

    #[test]
    fn has_error_code_trait() {
        #[derive(Debug)]
        struct Gone;
        impl HasErrorCode for Gone {
            fn error_code(&self) -> ErrorCode {
                ErrorCode::NotFound
            }
        }
        assert_eq!(Gone.error_code().status(), 404);
        assert_eq!(Gone.problem().code, ErrorCode::NotFound);
        assert_eq!(ErrorCode::Forbidden.error_code(), ErrorCode::Forbidden);
    }
}
