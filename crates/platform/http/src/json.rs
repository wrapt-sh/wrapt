//! JSON bodies and query parameters (plan D8).
//!
//! * [`Json<T>`]: requires a JSON content type (415 otherwise), reads the body through the size
//!   limit (413), deserialises with `serde_path_to_error`, then runs `garde`. An unknown field is
//!   `400 unknown_field` with `valid_fields`, any other deserialisation failure
//!   `400 malformed_request` with the JSON pointer, a rule violation `422 validation_failed`
//!   with one [`FieldError`] per violation.
//! * [`QueryBody`] (`POST …:query`) and [`ListQuery`] (`GET` collections) map every failure to
//!   `invalid_query`, which closes the KR1 follow-up for `Limit`; an unknown top-level member of
//!   a query body is `unknown_field`.
//! * [`merge_patch::double_option`] reads RFC 7396 bodies.

use std::error::Error;
use std::sync::Arc;

use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::HeaderMap;
use axum::http::header::CONTENT_TYPE;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wrapt_core::page::{Cursor, Limit};
use wrapt_core::query::{QueryRequest, SortKey};
use wrapt_core::{ErrorCode, FieldError, Problem};

use crate::config::DEFAULT_BODY_LIMIT_BYTES;
use crate::context::HttpContext;
use crate::error::ApiError;

/// Whether the request declares `application/json` or `application/*+json`.
pub(crate) fn is_json_content_type(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let essence = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence == "application/json"
        || essence
            .strip_prefix("application/")
            .is_some_and(|sub| sub.len() > 5 && sub.ends_with("+json"))
}

/// Maps a body read failure: the size limit is a 413, anything else a malformed request.
pub(crate) fn body_error(error: &(dyn Error + 'static)) -> ApiError {
    let mut current = Some(error);
    while let Some(e) = current {
        if e.is::<LengthLimitError>() {
            return ApiError::from_code(ErrorCode::PayloadTooLarge)
                .with_detail("The request body is over the size limit.");
        }
        current = e.source();
    }
    ApiError::from_code(ErrorCode::MalformedRequest)
        .with_detail("The request body could not be read.")
}

/// Requires JSON and reads the whole body through the size limit.
async fn read_json_body(req: Request) -> Result<Bytes, ApiError> {
    if !is_json_content_type(req.headers()) {
        return Err(ApiError::from_code(ErrorCode::UnsupportedMediaType)
            .with_detail("Send the body as application/json."));
    }
    let limit = req
        .extensions()
        .get::<Arc<HttpContext>>()
        .map_or(DEFAULT_BODY_LIMIT_BYTES, |cx| cx.config().body_limit_bytes);
    let bytes = Limited::new(req.into_body(), limit)
        .collect()
        .await
        .map_err(|e| body_error(e.as_ref()))?
        .to_bytes();
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(ApiError::from_code(ErrorCode::MalformedRequest)
            .with_detail("The request body is empty.")
            .with_errors(vec![FieldError::new(
                "",
                "empty_body",
                "A JSON body is required.",
            )]));
    }
    Ok(bytes)
}

/// A deserialisation failure and the JSON pointer of the value being read.
struct PathError {
    pointer: String,
    inner: serde_json::Error,
}

fn deserialize<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, PathError> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut de).map_err(|e| PathError {
        pointer: pointer_of(e.path()),
        inner: e.into_inner(),
    })?;
    de.end().map_err(|inner| PathError {
        pointer: String::new(),
        inner,
    })?;
    Ok(value)
}

fn pointer_of(path: &serde_path_to_error::Path) -> String {
    use serde_path_to_error::Segment;
    let mut out = String::new();
    for segment in path {
        match segment {
            Segment::Seq { index } => {
                out.push('/');
                out.push_str(&index.to_string());
            }
            Segment::Map { key } => {
                out.push('/');
                out.push_str(&key.replace('~', "~0").replace('/', "~1"));
            }
            Segment::Enum { variant } => {
                out.push('/');
                out.push_str(variant);
            }
            Segment::Unknown => {}
        }
    }
    out
}

/// serde_json's message without the trailing ` at line N column M`.
fn message_of(error: &serde_json::Error) -> String {
    let full = error.to_string();
    match full.rsplit_once(" at line ") {
        Some((message, _)) => message.to_owned(),
        None => full,
    }
}

/// What serde says about an unknown field: its name and the fields that are valid.
fn parse_unknown_field(message: &str) -> Option<(String, Vec<String>)> {
    let rest = message.strip_prefix("unknown field `")?;
    let (name, rest) = rest.split_once('`')?;
    let valid = rest
        .strip_prefix(", expected one of ")
        .or_else(|| rest.strip_prefix(", expected "))
        .map(|list| {
            list.split("`, `")
                .map(|f| f.trim_matches('`').to_owned())
                .collect()
        })
        .unwrap_or_default();
    Some((name.to_owned(), valid))
}

/// `missing field `x``: the name.
fn parse_missing_field(message: &str) -> Option<String> {
    let rest = message.strip_prefix("missing field `")?;
    rest.split_once('`').map(|(name, _)| name.to_owned())
}

fn unknown_field_error(pointer: &str, name: &str, valid: Vec<String>, as_query: bool) -> ApiError {
    // serde_path_to_error may or may not have recorded the unknown key itself.
    let leaf = format!("/{}", name.replace('~', "~0").replace('/', "~1"));
    let pointer = if pointer.ends_with(&leaf) {
        pointer.to_owned()
    } else {
        format!("{pointer}{leaf}")
    };
    let top_level = pointer == leaf;
    let message = format!("Unknown field `{name}`.");
    let code = if as_query && !top_level {
        ErrorCode::InvalidQuery
    } else {
        ErrorCode::UnknownField
    };
    ApiError::new(
        Problem::new(code)
            .detail(message.clone())
            .field_error(FieldError::new(pointer, "unknown_field", message)),
    )
    .with_extension("valid_fields", valid)
}

/// Maps a deserialisation failure to a problem. `as_query` selects `invalid_query` for
/// everything except syntax errors and unknown top-level members.
fn map_error(error: &PathError, as_query: bool) -> ApiError {
    use serde_json::error::Category;
    let inner = &error.inner;
    let message = message_of(inner);
    if matches!(
        inner.classify(),
        Category::Syntax | Category::Eof | Category::Io
    ) {
        return ApiError::new(
            Problem::new(ErrorCode::MalformedRequest)
                .detail("The request body is not valid JSON.")
                .field_error(FieldError::new("", "malformed_json", message)),
        );
    }
    let pointer = error.pointer.clone();
    if let Some((name, valid)) = parse_unknown_field(&message) {
        return unknown_field_error(&pointer, &name, valid, as_query);
    }
    let (pointer, code) = match parse_missing_field(&message) {
        Some(name) => (
            format!("{pointer}/{}", name.replace('~', "~0").replace('/', "~1")),
            "missing_field",
        ),
        None => (pointer, "invalid_value"),
    };
    let code_of_problem = if as_query {
        ErrorCode::InvalidQuery
    } else {
        ErrorCode::MalformedRequest
    };
    ApiError::new(
        Problem::new(code_of_problem)
            .detail(format!(
                "The request body is invalid at `{pointer}`: {message}"
            ))
            .field_error(FieldError::new(pointer, code, message)),
    )
}

/// The rule code of a garde message (pinned by tests against garde 0.23's English messages).
fn rule_code(message: &str) -> &'static str {
    if message.starts_with("length is lower than") {
        "too_short"
    } else if message.starts_with("length is greater than") {
        "too_long"
    } else if message.starts_with("lower than") || message.starts_with("greater than") {
        "out_of_range"
    } else if message == "not set" {
        "required"
    } else if message.starts_with("not a valid")
        || message.starts_with("does not match pattern")
        || message.starts_with("not ascii")
        || message.starts_with("not alphanumeric")
    {
        "invalid_format"
    } else {
        "invalid"
    }
}

fn garde_pointer(path: &garde::Path) -> String {
    use garde::error::Kind;
    let mut out = String::new();
    for (kind, component) in path.__iter().rev() {
        if kind == Kind::None {
            continue;
        }
        out.push('/');
        out.push_str(&component.replace('~', "~0").replace('/', "~1"));
    }
    out
}

fn validation_error(report: &garde::Report) -> ApiError {
    let errors: Vec<FieldError> = report
        .iter()
        .map(|(path, error)| {
            FieldError::new(
                garde_pointer(path),
                rule_code(error.message()),
                error.message(),
            )
        })
        .collect();
    let detail = format!("{} field(s) are invalid.", errors.len());
    ApiError::new(
        Problem::new(ErrorCode::ValidationFailed)
            .detail(detail)
            .errors(errors),
    )
}

/// A validated JSON body (and a JSON response for any `T: Serialize`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Json<T>(pub T);

impl<S, T> FromRequest<S> for Json<T>
where
    S: Send + Sync,
    T: DeserializeOwned + garde::Validate<Context = ()>,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let bytes = read_json_body(req).await?;
        let value: T = deserialize(&bytes).map_err(|e| map_error(&e, false))?;
        value
            .validate()
            .map_err(|report| validation_error(&report))?;
        Ok(Self(value))
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

/// The body of `POST …:query`: a [`QueryRequest`] whose failures are all `invalid_query`
/// (an unknown top-level member is `unknown_field`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryBody(pub QueryRequest);

impl<S: Send + Sync> FromRequest<S> for QueryBody {
    type Rejection = ApiError;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let bytes = read_json_body(req).await?;
        let request: QueryRequest = deserialize(&bytes).map_err(|e| map_error(&e, true))?;
        request.validate()?;
        Ok(Self(request))
    }
}

/// The query string of a `GET` collection: `q`, `sort`, `limit`, `cursor` and `include_total`.
///
/// `sort`, `limit`, `cursor` and `include_total` fill [`ListQuery::request`]; `q` stays raw
/// because parsing the text DSL needs the collection's field registry. Unknown or repeated
/// parameters and bad values are `invalid_query`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListQuery {
    /// The raw `q` text-DSL expression.
    pub q: Option<String>,
    /// The structured part of the query.
    pub request: QueryRequest,
}

const LIST_PARAMETERS: [&str; 5] = ["q", "sort", "limit", "cursor", "include_total"];

fn invalid_parameter(name: &str, message: impl Into<String>) -> ApiError {
    let message = message.into();
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(format!("Invalid query parameter `{name}`: {message}"))
            .field_error(FieldError::new(
                format!("/{name}"),
                "invalid_parameter",
                message,
            )),
    )
}

impl ListQuery {
    /// Parses a raw query string.
    ///
    /// # Errors
    /// `invalid_query` for an unknown or repeated parameter or a bad value.
    pub fn parse(query: &str) -> Result<Self, ApiError> {
        let mut out = Self::default();
        let mut seen: Vec<String> = Vec::new();
        for (name, value) in form_urlencoded::parse(query.as_bytes()) {
            let name = name.into_owned();
            if !LIST_PARAMETERS.contains(&name.as_str()) {
                return Err(invalid_parameter(&name, "unknown parameter")
                    .with_extension("valid_fields", LIST_PARAMETERS.to_vec()));
            }
            if seen.contains(&name) {
                return Err(invalid_parameter(&name, "given more than once"));
            }
            match name.as_str() {
                "q" => out.q = (!value.is_empty()).then(|| value.to_string()),
                "sort" => {
                    out.request.sort = SortKey::parse_list(&value)
                        .map_err(|e| invalid_parameter("sort", e.message()))?;
                }
                "limit" => {
                    let n: u32 = value
                        .parse()
                        .map_err(|_| invalid_parameter("limit", "expected a whole number"))?;
                    out.request.limit =
                        Limit::new(n).map_err(|e| invalid_parameter("limit", e.message()))?;
                }
                "cursor" => {
                    if value.is_empty() {
                        return Err(invalid_parameter("cursor", "must not be empty"));
                    }
                    out.request.cursor = Some(Cursor::new(value.to_string()));
                }
                _ => {
                    out.request.include_total = match value.as_ref() {
                        "true" => true,
                        "false" => false,
                        _ => {
                            return Err(invalid_parameter(
                                "include_total",
                                "expected `true` or `false`",
                            ));
                        }
                    };
                }
            }
            seen.push(name);
        }
        out.request.validate()?;
        Ok(out)
    }
}

impl ListQuery {
    /// Applies the text DSL in `q` to the request: its conditions become the filter (combined
    /// with an existing filter by `and`) and its free words become `text`.
    ///
    /// # Errors
    /// `invalid_query` (pointer `/q`) when the expression does not parse.
    pub fn into_request(
        self,
        registry: &crate::query::FieldRegistry,
    ) -> Result<QueryRequest, ApiError> {
        let Self { q, mut request } = self;
        let Some(q) = q else {
            return Ok(request);
        };
        let (filter, text) = crate::query::dsl::parse(&q, registry)
            .map_err(|e| invalid_parameter("q", e.message()))?;
        request.filter = match (request.filter.take(), filter) {
            (Some(existing), Some(new)) => Some(wrapt_core::query::Filter::And {
                and: vec![existing, new],
            }),
            (existing, new) => existing.or(new),
        };
        if text.is_some() {
            request.text = text;
        }
        Ok(request)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for ListQuery {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Self::parse(parts.uri.query().unwrap_or(""))
    }
}

/// RFC 7396 merge-patch helpers.
pub mod merge_patch {
    use serde::{Deserialize, Deserializer};

    /// Deserialises `Option<Option<T>>` for a merge-patch field: absent keeps the value
    /// (`None`, from `#[serde(default)]`), `null` clears it (`Some(None)`), a value sets it
    /// (`Some(Some(v))`).
    ///
    /// ```
    /// # use serde::Deserialize;
    /// #[derive(Deserialize)]
    /// struct Patch {
    ///     #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    ///     note: Option<Option<String>>,
    /// }
    /// let cleared: Patch = serde_json::from_str(r#"{"note": null}"#).unwrap();
    /// assert_eq!(cleared.note, Some(None));
    /// ```
    ///
    /// # Errors
    /// The value's own deserialisation error.
    pub fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}
