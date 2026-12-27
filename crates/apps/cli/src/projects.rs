//! The platform project of a command (ADR-0112 "Agents") and the pointer that replaced the
//! `wrapt project` verb (PJ5 T9, THR-FR-04): agents and the CLI never manage projects, so the
//! verb prints where to do it and exits without a request.

use reqwest::Method;
use serde_json::Value;

use crate::exit::CliError;
use crate::http::Client;

/// The pointer `wrapt project ...` prints (exit 2, no request).
#[must_use]
pub fn moved() -> CliError {
    CliError::with_exit(
        2,
        "malformed_request",
        "`wrapt project` was removed: projects are managed in the app, under Admin -> Projects",
        Some(
            "Open /admin/projects in the app; `wrapt thread start --project <slug>` starts a thread in one.",
        ),
    )
}

/// The slug of the platform project named by `text` (its slug, name or id, ignoring case) among
/// the caller's projects.
///
/// # Errors
/// `project.not_found` (exit 4) naming the caller's slugs when none matches; the transport or
/// server error of the lookup.
pub async fn resolve(client: &Client, text: &str) -> Result<String, CliError> {
    let wanted = text.trim().to_lowercase();
    let answer = client
        .api(&Method::GET, "/api/v1/projects", &[], None)
        .await?;
    let items = answer
        .get("items")
        .or(Some(&answer))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // `GET /projects` answers `ProjectView`s: the project sits under `project`.
    let items: Vec<Value> = items
        .iter()
        .filter_map(|item| item.get("project").cloned())
        .collect();
    let field = |p: &Value, name: &str| {
        p.get(name)
            .and_then(Value::as_str)
            .map(str::to_lowercase)
            .unwrap_or_default()
    };
    if !wanted.is_empty()
        && let Some(slug) = items
            .iter()
            .find(|p| {
                field(p, "slug") == wanted || field(p, "id") == wanted || field(p, "name") == wanted
            })
            .and_then(|p| p.get("slug").and_then(Value::as_str))
    {
        return Ok(slug.to_owned());
    }
    let slugs: Vec<&str> = items
        .iter()
        .filter_map(|p| p.get("slug").and_then(Value::as_str))
        .collect();
    let mut error = CliError::new(
        "not_found",
        format!("no project matches `{}`", text.trim()),
        false,
        Some(&format!("Your projects: {}.", slugs.join(", "))),
    );
    error.body["reason"] = Value::from("project.not_found");
    Err(error)
}
