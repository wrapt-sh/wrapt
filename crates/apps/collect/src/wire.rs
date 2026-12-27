//! The wire format the tracker and the server SDKs send (ADR-0063 "As implemented (DT1)",
//! `sdks/analytics-core/src/wire.ts`): Segment-style messages with the Wrapt `context`
//! extensions, and the two request bodies.
//!
//! A body is parsed leniently into raw JSON messages so one malformed message is a per-message
//! rejection and never fails the request; [`Message::from_value`] then reads a single message.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::{self, Deserializer};
use serde_json::{Map, Value};

/// The largest accepted message, in bytes of compact JSON (DT1's limit, plan D6).
pub const MAX_MESSAGE_BYTES: usize = 32_000;
/// The largest accepted browser request body.
pub const MAX_BROWSER_REQUEST_BYTES: usize = 64 * 1024;
/// The largest accepted server request body.
pub const MAX_SERVER_REQUEST_BYTES: usize = 512 * 1024;
/// The most messages one request may carry.
pub const MAX_MESSAGES: usize = 2_500;

/// Why a whole request body is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BodyError {
    /// The body is larger than the endpoint allows (HTTP 413).
    #[error("request body too large")]
    TooLarge,
    /// The body carries more than [`MAX_MESSAGES`] messages (HTTP 413).
    #[error("too many messages")]
    TooManyMessages,
    /// The body is not the expected JSON document (HTTP 400).
    #[error("malformed request body: {0}")]
    Malformed(String),
}

/// The browser body `{writeKey, sentAt, batch}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserBody {
    /// The property's public browser key.
    pub write_key: String,
    /// When the client sent the request, RFC 3339.
    #[serde(default)]
    pub sent_at: Option<String>,
    /// The messages, unread.
    pub batch: Vec<Value>,
}

/// The server body `{batch, sentAt}` (the key travels in the `Authorization` header).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerBody {
    /// The messages, unread.
    pub batch: Vec<Value>,
    /// When the client sent the request, RFC 3339.
    #[serde(default)]
    pub sent_at: Option<String>,
}

/// Parses a browser request body (`text/plain` JSON).
///
/// # Errors
/// [`BodyError`] for an oversized, over-long or malformed body.
pub fn parse_browser_body(bytes: &[u8]) -> Result<BrowserBody, BodyError> {
    if bytes.len() > MAX_BROWSER_REQUEST_BYTES {
        return Err(BodyError::TooLarge);
    }
    let body: BrowserBody =
        serde_json::from_slice(bytes).map_err(|e| BodyError::Malformed(e.to_string()))?;
    if body.batch.len() > MAX_MESSAGES {
        return Err(BodyError::TooManyMessages);
    }
    Ok(body)
}

/// Parses a server request body.
///
/// # Errors
/// [`BodyError`] for an oversized, over-long or malformed body.
pub fn parse_server_body(bytes: &[u8]) -> Result<ServerBody, BodyError> {
    if bytes.len() > MAX_SERVER_REQUEST_BYTES {
        return Err(BodyError::TooLarge);
    }
    let body: ServerBody =
        serde_json::from_slice(bytes).map_err(|e| BodyError::Malformed(e.to_string()))?;
    if body.batch.len() > MAX_MESSAGES {
        return Err(BodyError::TooManyMessages);
    }
    Ok(body)
}

/// A Segment message type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageType {
    /// A custom event.
    Track,
    /// A page view.
    Page,
    /// A screen view.
    Screen,
    /// A user identification.
    Identify,
    /// A group (account) identification.
    Group,
    /// A link between two identifiers.
    Alias,
}

/// One message.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    /// The type.
    #[serde(rename = "type")]
    pub kind: MessageType,
    /// The client's message id, normally a UUIDv7.
    #[serde(default, deserialize_with = "opt_text")]
    pub message_id: Option<String>,
    /// The client's event time, RFC 3339.
    #[serde(default, deserialize_with = "opt_text")]
    pub timestamp: Option<String>,
    /// The anonymous id.
    #[serde(default, deserialize_with = "opt_text")]
    pub anonymous_id: Option<String>,
    /// The user id.
    #[serde(default, deserialize_with = "opt_text")]
    pub user_id: Option<String>,
    /// The event name of a `track`.
    #[serde(default, deserialize_with = "opt_text")]
    pub event: Option<String>,
    /// The page or screen name.
    #[serde(default, deserialize_with = "opt_text")]
    pub name: Option<String>,
    /// Event properties.
    #[serde(default, deserialize_with = "opt_map")]
    pub properties: Option<Map<String, Value>>,
    /// `identify` and `group` traits.
    #[serde(default, deserialize_with = "opt_map")]
    pub traits: Option<Map<String, Value>>,
    /// The group of a `group` message.
    #[serde(default, deserialize_with = "opt_text")]
    pub group_id: Option<String>,
    /// The previous id of an `alias`.
    #[serde(default, deserialize_with = "opt_text")]
    pub previous_id: Option<String>,
    /// The context.
    #[serde(default, deserialize_with = "null_default")]
    pub context: Context,
}

impl Message {
    /// Reads one message from its JSON value.
    ///
    /// # Errors
    /// The value is not a message (unknown type, wrongly typed field).
    pub fn from_value(value: Value) -> Result<Self, serde_json::Error> {
        serde_json::from_value(value)
    }
}

/// The message context with the Wrapt extensions.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    /// The sending library.
    #[serde(default, deserialize_with = "null_default")]
    pub library: Library,
    /// The Wrapt extension block. The pre-rename wire key stays this release (SDKs in the
    /// field send it; ADR-0113, RN3); `wrapt` is accepted too.
    #[serde(
        default,
        deserialize_with = "null_default",
        rename = "harness",
        alias = "workplace"
    )]
    pub wrapt: WraptContext,
    /// The current group.
    #[serde(default, deserialize_with = "opt_text")]
    pub group_id: Option<String>,
    /// The groups by type (`{"account": "acme", "team": "core"}`), written by our SDKs.
    #[serde(default, deserialize_with = "opt_map")]
    pub groups: Option<Map<String, Value>>,
    /// The consent signals, read by [`crate::consent`].
    #[serde(default)]
    pub consent: Option<Value>,
    /// The page the browser was on.
    #[serde(default, deserialize_with = "null_default")]
    pub page: PageContext,
    /// The screen.
    #[serde(default, deserialize_with = "null_default")]
    pub screen: ScreenContext,
    /// The browser language.
    #[serde(default, deserialize_with = "opt_text")]
    pub locale: Option<String>,
    /// The landing campaign.
    #[serde(default, deserialize_with = "null_default")]
    pub campaign: CampaignContext,
}

/// `context.library`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Library {
    /// The package name.
    #[serde(default, deserialize_with = "opt_text")]
    pub name: Option<String>,
    /// The package version.
    #[serde(default, deserialize_with = "opt_text")]
    pub version: Option<String>,
}

/// `context.wrapt`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WraptContext {
    /// `web`, `app`, `server` or `cli`.
    #[serde(default, deserialize_with = "opt_text")]
    pub source: Option<String>,
    /// The client's namespace; ignored, the property's wins.
    #[serde(default, deserialize_with = "opt_text")]
    pub namespace: Option<String>,
    /// The release (`app_version`).
    #[serde(default, deserialize_with = "opt_text")]
    pub release: Option<String>,
    /// The environment.
    #[serde(default, deserialize_with = "opt_text")]
    pub environment: Option<String>,
    /// Debug traffic.
    #[serde(default)]
    pub debug: bool,
    /// The browser says it is automated.
    #[serde(default)]
    pub webdriver: bool,
    /// A consent evidence message.
    #[serde(default)]
    pub evidence: bool,
}

/// `context.page`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PageContext {
    /// The path.
    #[serde(default, deserialize_with = "opt_text")]
    pub path: Option<String>,
    /// The referrer URL.
    #[serde(default, deserialize_with = "opt_text")]
    pub referrer: Option<String>,
    /// The query string, with its `?`.
    #[serde(default, deserialize_with = "opt_text")]
    pub search: Option<String>,
    /// The page title.
    #[serde(default, deserialize_with = "opt_text")]
    pub title: Option<String>,
    /// The full URL.
    #[serde(default, deserialize_with = "opt_text")]
    pub url: Option<String>,
}

/// `context.screen`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ScreenContext {
    /// The width in CSS pixels.
    #[serde(default)]
    pub width: Option<f64>,
}

/// `context.campaign`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CampaignContext {
    /// `utm_source`.
    #[serde(default, deserialize_with = "opt_text")]
    pub source: Option<String>,
    /// `utm_medium`.
    #[serde(default, deserialize_with = "opt_text")]
    pub medium: Option<String>,
    /// `utm_campaign`.
    #[serde(default, deserialize_with = "opt_text")]
    pub name: Option<String>,
    /// `utm_term`.
    #[serde(default, deserialize_with = "opt_text")]
    pub term: Option<String>,
    /// `utm_content`.
    #[serde(default, deserialize_with = "opt_text")]
    pub content: Option<String>,
    /// The landing URL's `ref` parameter.
    #[serde(default, rename = "ref", deserialize_with = "opt_text")]
    pub referral: Option<String>,
    /// The click IDs present on the landing URL, by parameter name.
    #[serde(default, deserialize_with = "null_default")]
    pub click_ids: BTreeMap<String, String>,
}

/// A string, or a number rendered as text (Segment libraries accept numeric ids); `null` and
/// other types are absent.
fn opt_text<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    match Value::deserialize(d)? {
        Value::String(s) => Ok(Some(s)),
        Value::Number(n) => Ok(Some(n.to_string())),
        Value::Null => Ok(None),
        other => Err(de::Error::custom(format!("expected text, got {other}"))),
    }
}

fn opt_map<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Map<String, Value>>, D::Error> {
    match Value::deserialize(d)? {
        Value::Object(m) => Ok(Some(m)),
        Value::Null => Ok(None),
        other => Err(de::Error::custom(format!(
            "expected an object, got {other}"
        ))),
    }
}

fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}
