//! The `project` query parameter (ADR-0112 "Creating and listing", ADR-0004 amendment).
//!
//! [`ProjectParam`] reads `?project=<slug or id>` (or `project=all` on a list) and nothing else;
//! the module's handler passes it, with the caller's principal and its module id, to
//! `wrapt_projects_api::resolve_project`, which applies the rules (`project.required`,
//! `project.module_disabled`, `project.archived`). This crate cannot depend on the registry, so
//! the extractor only carries the text.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use wrapt_core::ErrorCode;

use crate::ApiError;

/// The request's `project` query parameter, `None` when absent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectParam(pub Option<String>);

impl ProjectParam {
    /// The text, for the resolver.
    #[must_use]
    pub fn as_deref(&self) -> Option<&str> {
        self.0.as_deref()
    }

    /// The query parameter, else `body` (a create carries `project` in its body).
    #[must_use]
    pub fn or<'a>(&'a self, body: Option<&'a str>) -> Option<&'a str> {
        self.as_deref().or(body)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for ProjectParam {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let Some(query) = parts.uri.query() else {
            return Ok(Self(None));
        };
        let mut values = form_urlencoded::parse(query.as_bytes())
            .filter(|(k, _)| k == "project")
            .map(|(_, v)| v.into_owned());
        let first = values.next();
        if values.next().is_some() {
            return Err(ApiError::from_code(ErrorCode::MalformedRequest)
                .with_detail("`project` may be given once.".to_owned()));
        }
        Ok(Self(first))
    }
}
