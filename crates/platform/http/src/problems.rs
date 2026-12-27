//! The problem pages (plan D4): `GET /problems` and `GET /problems/{code}`.
//!
//! Problem `type` values are relative URIs (`/problems/<code>`); KR10 mounts [`router`] at the
//! host root so they resolve. The pages are static HTML generated from [`ErrorCode`], with no
//! script and no inline style, under a `default-src 'none'` content security policy.

use std::fmt::Write as _;

use axum::Router;
use axum::extract::Path;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use wrapt_core::ErrorCode;

use crate::error::ApiError;

/// The `Content-Security-Policy` of every response (ADR-0018 §4: no sources, no framing).
pub(crate) const CSP: &str = "default-src 'none'; frame-ancestors 'none'";

/// A human description of what a code means and what a client should do about it.
///
/// An exhaustive `match`: a new [`ErrorCode`] variant breaks the build until it is described.
#[must_use]
pub fn description(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::MalformedRequest => {
            "The request could not be parsed: the body is not valid JSON, a value has the wrong type or a header is malformed. Fix the request; retrying it unchanged will fail again."
        }
        ErrorCode::UnknownField => {
            "The body contains a field this endpoint does not know. The problem lists the valid fields in valid_fields. Remove the field or fix its spelling."
        }
        ErrorCode::InvalidQuery => {
            "The collection query is invalid: an unknown field, an operator the field does not support, a value of the wrong shape or a limit out of range. The problem names the offending part."
        }
        ErrorCode::CursorMismatch => {
            "The cursor was issued for a different query. Start again from the first page, or keep the filter, sort and grouping identical while paging."
        }
        ErrorCode::Unauthenticated => {
            "The request has no valid credentials: they are missing, expired or revoked. Sign in again or send a valid token."
        }
        ErrorCode::Forbidden => {
            "The caller can see the resource but may not do this. For browser sessions this is also the answer to a failed CSRF check."
        }
        ErrorCode::StepUpRequired => {
            "This sensitive action needs a recent authentication. Re-authenticate and repeat the request."
        }
        ErrorCode::OnboardingRequired => {
            "The person has not finished the first-run checklist (the steps this instance requires, such as connecting Google). Open /welcome and complete it; until then only the checklist and the sign-in endpoints answer."
        }
        ErrorCode::AccountRequired => {
            "This instance runs for one person on this computer, with no account. Adding people, invites and sign-up modes need the owner's account first: create it in Settings, then repeat the request."
        }
        ErrorCode::OnboardingIncomplete => {
            "The first-run checklist still has required steps open. The problem lists them in missing. Finish those steps and call onboarding:complete again."
        }
        ErrorCode::FirstInviteChecklistIncomplete => {
            "This instance has not sent its first invite yet, and the first-invite checklist still has required items open. The problem lists them in items. Finish them (GET /admin/first-invite shows each one) and repeat the request."
        }
        ErrorCode::NotFound => {
            "No such resource, or it is not visible to the caller. The two cases are deliberately indistinguishable."
        }
        ErrorCode::MethodNotAllowed => {
            "The route exists but not for this HTTP method. The Allow header lists the methods it supports."
        }
        ErrorCode::Conflict | ErrorCode::RevertConflict => {
            "The request conflicts with the current state, for example a unique key that is already taken. Read the resource and decide how to proceed."
        }
        ErrorCode::IdempotencyInProgress => {
            "A request with the same Idempotency-Key is still running. Wait a moment and retry with the same key."
        }
        ErrorCode::ProposalStale => {
            "The entity changed since the proposal was made, so the proposal no longer applies. Review the current state and propose again."
        }
        ErrorCode::AskRunning => {
            "One of your Ask answers is still running. Wait for it to finish, or stop it, before asking again."
        }
        ErrorCode::AskClosed => {
            "This question takes no more follow-ups: it reached six turns, expired, was closed or its answer is withheld. Start a new question."
        }
        ErrorCode::AskAccessChanged => {
            "Your access changed since this answer was written, so it is withheld. Ask again to get an answer from what you can see now."
        }
        ErrorCode::SuggestionEdited => {
            "A person has edited the suggested task, so its producer may no longer change it. Read the current task before deciding how to proceed."
        }
        ErrorCode::VersionConflict => {
            "The If-Match version is not the current one: someone else changed the resource. The problem carries current_version; re-read, merge and retry."
        }
        ErrorCode::PayloadTooLarge => {
            "The request body is over the size limit (1 MiB). Send less data, or upload large content through the file endpoints."
        }
        ErrorCode::UnsupportedMediaType => {
            "The request body is not JSON. Send Content-Type: application/json (or application/merge-patch+json for PATCH)."
        }
        ErrorCode::ValidationFailed => {
            "The body is well formed but breaks a rule. The errors member lists every violation with a JSON pointer and a code."
        }
        ErrorCode::IdempotencyKeyReused => {
            "The Idempotency-Key was already used with a different request. Use a new key for a different request."
        }
        ErrorCode::PreconditionRequired => {
            "Agents must send If-Match with the version they read (or expected_version in the body) when overwriting. Read the resource first."
        }
        ErrorCode::Moved => {
            "This Wrapt moved to another server. The problem's moved_to names the new address; sign in there. Nothing is served here any more."
        }
        ErrorCode::RateLimited => {
            "Too many requests. Wait for the number of seconds in Retry-After before retrying."
        }
        ErrorCode::Internal => {
            "An unexpected server error. Quote the request id when reporting it; retrying later may help."
        }
        ErrorCode::ServiceUnavailable => {
            "A dependency is unavailable or the request took too long. Retry with backoff."
        }
        ErrorCode::ProjectRequired => {
            "The request needs a project and names none. Send project=<slug or id>, or work in the project you belong to; the problem lists the projects you may use."
        }
        ErrorCode::ProjectModuleDisabled => {
            "The module is switched off in this project, so its endpoints answer as if it did not exist. A project admin can switch it on; its data was kept."
        }
        ErrorCode::ProjectArchived => {
            "The project is archived and read-only. Restore it, or write to another project."
        }
        ErrorCode::ProjectsIsolationOff => {
            "Project isolation is not active yet, so a second project, members beyond the first project and module switches are refused. A workspace admin activates isolation when every module is ready."
        }
        ErrorCode::ProjectsCurrencyGuardsMissing => {
            "A module that stores amounts has not registered a currency guard, so the project's currency cannot be changed safely. The problem names the modules."
        }
        ErrorCode::ProjectCurrencyHasAmounts => {
            "A module holds amounts in the project's current currency, so the currency cannot change. The problem names the module; clear or move the amounts first."
        }
        ErrorCode::ProjectModuleNotSwitchable => {
            "The module is part of the platform (the inbox, review queue, comments, services) and cannot be switched off per project."
        }
        ErrorCode::MeetingsShareModuleOff => {
            "Meetings is switched off in the target project, so a meeting cannot be shared into it. A project admin can switch it on."
        }
        ErrorCode::MeetingsShareRestricted => {
            "A restricted (private) meeting is never shared with a project. Make it a standard meeting first."
        }
        ErrorCode::MeetingsShareHome => {
            "The target is the meeting's own project, which already reads it. Pick another project."
        }
        ErrorCode::PushKeyChanged => {
            "The browser subscribed with a push key that is no longer the instance's. Fetch GET /me/push-config and subscribe again with the new key."
        }
        ErrorCode::MailSetInConfig => {
            "Outgoing mail is set in the server configuration ([mail]); change it there. The settings screen shows it read-only."
        }
        ErrorCode::VaultUnavailable => {
            "This server has no encryption key, so a secret cannot be stored. Set WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY and restart."
        }
        ErrorCode::ProjectsIsolationGuarded => {
            "The projects.isolation setting is written only by POST /projects:activateIsolation. Use that endpoint; the generic settings calls are refused."
        }
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

fn page(title: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n</head>\n<body>\n{body}</body>\n</html>\n",
        escape(title)
    );
    let mut res = html.into_response();
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    res
}

async fn index() -> Response {
    let mut body = String::from(
        "<h1>Wrapt API problems</h1>\n<p>Every error response is an <code>application/problem+json</code> document whose <code>code</code> is one of these.</p>\n<table>\n<thead><tr><th>Code</th><th>Status</th><th>Title</th><th>What it means</th></tr></thead>\n<tbody>\n",
    );
    for code in ErrorCode::ALL {
        let _ = writeln!(
            body,
            "<tr id=\"{wire}\"><td><a href=\"/problems/{wire}\"><code>{wire}</code></a></td><td>{status}</td><td>{title}</td><td>{description}</td></tr>",
            wire = code.as_str(),
            status = code.status(),
            title = escape(code.title()),
            description = escape(description(*code)),
        );
    }
    body.push_str("</tbody>\n</table>\n");
    page("Wrapt API problems", &body)
}

async fn show(Path(code): Path<String>) -> Result<Response, ApiError> {
    let code: ErrorCode = code.parse().map_err(|_| {
        ApiError::from_code(ErrorCode::NotFound).with_detail("Unknown problem code.")
    })?;
    let body = format!(
        "<h1><code>{wire}</code></h1>\n<p>HTTP status {status}: {title}</p>\n<p>{description}</p>\n<p><a href=\"/problems\">All problems</a></p>\n",
        wire = code.as_str(),
        status = code.status(),
        title = escape(code.title()),
        description = escape(description(code)),
    );
    Ok(page(code.as_str(), &body))
}

/// The router serving `GET /problems` and `GET /problems/{code}`.
pub fn router() -> Router {
    Router::new()
        .route("/problems", get(index))
        .route("/problems/{code}", get(show))
}
