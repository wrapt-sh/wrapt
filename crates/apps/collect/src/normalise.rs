//! Normalisation (plan DT3 D7, ADR-0060 step 3): a raw message becomes a [`Normalised`] one with
//! a stable UUID, a corrected timestamp, the event name of its type and the `context` fields
//! mapped to the columns they fill. Nothing here decides about consent or identity.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_analytics_ingest::ids;
use wrapt_analytics_ingest::pii::{self, CLICK_ID_PARAMS};
use wrapt_analytics_ingest::rows::enums;

use crate::consent::Signals;
use crate::wire::{MAX_MESSAGE_BYTES, Message, MessageType};

/// A client timestamp more than this far ahead of the receive time is refused (WEB-FR-21).
pub const MAX_FUTURE: SignedDuration = SignedDuration::from_hours(1);
/// A client timestamp older than this is refused (WEB-FR-21); history uses the import path.
pub const MAX_AGE: SignedDuration = SignedDuration::from_hours(30 * 24);

/// Why one message is refused. The reason is reported to the sender in the response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RejectReason {
    /// The message is larger than 32,000 bytes.
    TooLarge,
    /// The message is not valid JSON for its type.
    InvalidMessage,
    /// The `timestamp` is not an RFC 3339 time.
    InvalidTimestamp,
    /// The event time is more than one hour ahead.
    TimestampInFuture,
    /// The event time is more than 30 days old.
    TimestampTooOld,
    /// A `track` without an event name.
    MissingEvent,
    /// The properties are larger than 32 KB.
    PropertiesTooLarge,
    /// A server message with neither a user nor an anonymous id.
    MissingIdentity,
}

impl RejectReason {
    /// The stable name used in responses and counters.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TooLarge => "too_large",
            Self::InvalidMessage => "invalid_message",
            Self::InvalidTimestamp => "invalid_timestamp",
            Self::TimestampInFuture => "timestamp_in_future",
            Self::TimestampTooOld => "timestamp_too_old",
            Self::MissingEvent => "missing_event",
            Self::PropertiesTooLarge => "properties_too_large",
            Self::MissingIdentity => "missing_identity",
        }
    }
}

/// One refused message: `{index, messageId, reason}` of the response body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// The message's position in the batch.
    pub index: usize,
    /// The client's `messageId`, empty when absent.
    pub message_id: String,
    /// Why.
    pub reason: RejectReason,
}

/// What normalisation needs to know about the request.
#[derive(Debug, Clone, Copy)]
pub struct NormaliseCtx {
    /// The property.
    pub property_id: u16,
    /// When the edge received the request.
    pub received_at: Timestamp,
    /// The request's `sentAt`, when present and valid.
    pub sent_at: Option<Timestamp>,
    /// The `source` of a message that does not name one (`SOURCE_WEB` or `SOURCE_SERVER`).
    pub default_source: i8,
}

/// The parts of the page URL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageParts {
    /// The lower-case host, without port.
    pub host: String,
    /// The path.
    pub path: String,
    /// The query without `?`, deny-listed parameters, UTM parameters and click IDs removed.
    pub query: String,
    /// The referrer URL.
    pub referrer: String,
}

/// The landing campaign.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Campaign {
    /// `utm_source`.
    pub utm_source: String,
    /// `utm_medium`.
    pub utm_medium: String,
    /// `utm_campaign`.
    pub utm_campaign: String,
    /// `utm_term`.
    pub utm_term: String,
    /// `utm_content`.
    pub utm_content: String,
    /// The click-ID parameter name.
    pub click_id_type: String,
    /// The click ID.
    pub click_id: String,
    /// The landing URL's `ref` parameter.
    pub referral: String,
}

/// A message after normalisation.
#[derive(Debug, Clone)]
pub struct Normalised {
    /// Position in the batch.
    pub index: usize,
    /// The client's `messageId` as sent (empty when absent).
    pub client_message_id: String,
    /// The event UUID (the dedupe key).
    pub uuid: Uuid,
    /// The Segment type.
    pub kind: MessageType,
    /// The event name (`$pageview`, `$identify`, or the `track` name).
    pub event: String,
    /// Corrected event time.
    pub timestamp: Timestamp,
    /// `SOURCE_*` of [`enums`].
    pub source: i8,
    /// The client's environment (servers; browsers get theirs from the host).
    pub environment: Option<String>,
    /// `context.wrapt.release`.
    pub app_version: String,
    /// The library name.
    pub lib: String,
    /// The library version.
    pub lib_version: String,
    /// `context.wrapt.debug`.
    pub debug: bool,
    /// `context.wrapt.webdriver`.
    pub webdriver: bool,
    /// `context.wrapt.evidence`.
    pub evidence: bool,
    /// The anonymous id (`previousId` for an alias).
    pub anonymous_id: String,
    /// The user id.
    pub user_id: String,
    /// The account id.
    pub account_id: String,
    /// The URL parts.
    pub page: PageParts,
    /// The landing campaign.
    pub campaign: Campaign,
    /// The screen width.
    pub screen_width: u16,
    /// The locale.
    pub locale: String,
    /// The consent signals.
    pub consent: Signals,
    /// The page title, when sent.
    pub title: String,
    /// Event properties (URL-ish keys of page and screen messages removed).
    pub properties: Map<String, Value>,
    /// Identify (and group) traits.
    pub traits: Map<String, Value>,
    /// Names of deny-listed query parameters that were removed (for counters).
    pub removed_params: Vec<String>,
}

/// The event name of a message.
#[must_use]
pub fn event_name(kind: MessageType, track_event: Option<&str>) -> Option<String> {
    Some(match kind {
        MessageType::Track => return track_event.filter(|e| !e.is_empty()).map(str::to_owned),
        MessageType::Page => "$pageview".to_owned(),
        MessageType::Screen => "$screen".to_owned(),
        MessageType::Identify => "$identify".to_owned(),
        MessageType::Group => "$groupidentify".to_owned(),
        MessageType::Alias => "$alias".to_owned(),
    })
}

/// The event UUID of a client `messageId`: the id itself when it is a UUID, a derived UUIDv5 when
/// it is any other text (so retries of plain Segment libraries still deduplicate), a fresh
/// UUIDv7 when absent.
#[must_use]
pub fn message_uuid(property_id: u16, message_id: Option<&str>) -> Uuid {
    match message_id.map(str::trim).filter(|m| !m.is_empty()) {
        None => Uuid::now_v7(),
        Some(text) => {
            Uuid::parse_str(text).unwrap_or_else(|_| ids::message_uuid(property_id, text))
        }
    }
}

/// `timestamp = received_at − (sent_at − client_timestamp)` when `sentAt` is present, else the
/// client timestamp, else `received_at`.
#[must_use]
pub fn corrected_timestamp(
    client: Option<Timestamp>,
    sent_at: Option<Timestamp>,
    received_at: Timestamp,
) -> Timestamp {
    match (client, sent_at) {
        (Some(client), Some(sent)) => received_at
            .checked_sub(sent.duration_since(client))
            .unwrap_or(received_at),
        (Some(client), None) => client,
        (None, _) => received_at,
    }
}

fn text(value: Option<String>) -> String {
    value.unwrap_or_default()
}

fn split_url(raw: &str) -> (String, String, String) {
    match url::Url::parse(raw) {
        Ok(u) => (
            u.host_str().unwrap_or_default().to_ascii_lowercase(),
            u.path().to_owned(),
            u.query().unwrap_or_default().to_owned(),
        ),
        Err(_) => {
            let no_fragment = raw.split('#').next().unwrap_or_default();
            let (path, query) = no_fragment.split_once('?').unwrap_or((no_fragment, ""));
            (String::new(), path.to_owned(), query.to_owned())
        }
    }
}

fn take_text(map: &mut Map<String, Value>, key: &str) -> Option<String> {
    match map.remove(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// Normalises one raw message.
///
/// # Errors
/// A [`Rejection`] for an oversized or invalid message, an event time out of bounds, a `track`
/// without a name, or properties above 32 KB.
pub fn normalise(index: usize, raw: Value, ctx: &NormaliseCtx) -> Result<Normalised, Rejection> {
    let client_id = raw
        .get("messageId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let reject = |reason| Rejection {
        index,
        message_id: client_id.clone(),
        reason,
    };
    if serde_json::to_vec(&raw).map_or(usize::MAX, |b| b.len()) > MAX_MESSAGE_BYTES {
        return Err(reject(RejectReason::TooLarge));
    }
    let msg = Message::from_value(raw).map_err(|_| reject(RejectReason::InvalidMessage))?;

    let client_ts = match msg.timestamp.as_deref().filter(|t| !t.is_empty()) {
        Some(t) => Some(
            t.parse::<Timestamp>()
                .map_err(|_| reject(RejectReason::InvalidTimestamp))?,
        ),
        None => None,
    };
    let timestamp = corrected_timestamp(client_ts, ctx.sent_at, ctx.received_at);
    if timestamp.duration_since(ctx.received_at) > MAX_FUTURE {
        return Err(reject(RejectReason::TimestampInFuture));
    }
    if ctx.received_at.duration_since(timestamp) > MAX_AGE {
        return Err(reject(RejectReason::TimestampTooOld));
    }
    let event = event_name(msg.kind, msg.event.as_deref())
        .ok_or_else(|| reject(RejectReason::MissingEvent))?;

    let mut properties = msg.properties.unwrap_or_default();
    let traits = msg.traits.unwrap_or_default();
    let is_view = matches!(msg.kind, MessageType::Page | MessageType::Screen);

    // URL parts: context.page first, then the Segment page properties.
    let page = msg.context.page;
    let url_text = page
        .url
        .clone()
        .or_else(|| is_view.then(|| take_text(&mut properties, "url")).flatten());
    let fallback_path = is_view
        .then(|| take_text(&mut properties, "path"))
        .flatten();
    let fallback_search = is_view
        .then(|| take_text(&mut properties, "search"))
        .flatten();
    let fallback_referrer = is_view
        .then(|| take_text(&mut properties, "referrer"))
        .flatten();
    if is_view {
        for key in ["url", "path", "search", "referrer"] {
            properties.remove(key);
        }
    }
    let (host, url_path, url_query) = url_text.as_deref().map(split_url).unwrap_or_default();
    let path = page.path.or(fallback_path).unwrap_or(url_path);
    let raw_query = page
        .search
        .or(fallback_search)
        .map(|s| s.trim_start_matches('?').to_owned())
        .unwrap_or(url_query);
    let referrer = page.referrer.or(fallback_referrer).unwrap_or_default();
    let query = pii::split_query(&raw_query);

    // The campaign: the tracker's own parse first, the URL query as the fallback (servers).
    let c = msg.context.campaign;
    let from_ctx_click = CLICK_ID_PARAMS.iter().find_map(|name| {
        c.click_ids
            .get(*name)
            .filter(|v| !v.is_empty())
            .map(|v| ((*name).to_owned(), v.clone()))
    });
    let (click_id_type, click_id) = from_ctx_click
        .or(query.click_id.clone())
        .unwrap_or_default();
    let utm = |ctx_value: Option<String>, name: &str| {
        ctx_value
            .filter(|v| !v.is_empty())
            .or_else(|| query.utm.get(name).cloned())
            .unwrap_or_default()
    };
    let campaign = Campaign {
        utm_source: utm(c.source, "utm_source"),
        utm_medium: utm(c.medium, "utm_medium"),
        utm_campaign: utm(c.name, "utm_campaign"),
        utm_term: utm(c.term, "utm_term"),
        utm_content: utm(c.content, "utm_content"),
        click_id_type,
        click_id,
        referral: c
            .referral
            .filter(|v| !v.is_empty())
            .or(query.ref_param.clone())
            .unwrap_or_default(),
    };

    if let Some(name) = msg.name.filter(|n| is_view && !n.is_empty()) {
        properties.entry("name").or_insert(Value::String(name));
    }
    let title = text(page.title);
    if is_view && !title.is_empty() {
        properties
            .entry("title")
            .or_insert(Value::String(title.clone()));
    }

    let wrapt = msg.context.wrapt;
    let source = match wrapt.source.as_deref() {
        Some("web") => enums::SOURCE_WEB,
        Some("app") => enums::SOURCE_APP,
        Some("server") => enums::SOURCE_SERVER,
        Some("cli") => enums::SOURCE_CLI,
        _ => ctx.default_source,
    };
    let account_id = if msg.kind == MessageType::Group {
        // Our SDKs name the group type in `context.groups`: only an account group is the
        // account. A plain Segment library sends no `groups`; its group id is the account.
        let is_account = match msg.context.groups.as_ref().filter(|g| !g.is_empty()) {
            Some(groups) => {
                groups.get("account").and_then(Value::as_str) == msg.group_id.as_deref()
                    && msg.group_id.is_some()
            }
            None => true,
        };
        if is_account {
            msg.group_id.or(msg.context.group_id)
        } else {
            None
        }
    } else {
        msg.context.group_id
    };
    let anonymous_id = if msg.kind == MessageType::Alias {
        msg.previous_id
    } else {
        msg.anonymous_id
    };
    // clamped into range first, so the cast neither truncates nor loses a sign
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let width = msg
        .context
        .screen
        .width
        .map_or(0, |w| w.round().clamp(0.0, f64::from(u16::MAX)) as u16);

    Ok(Normalised {
        index,
        client_message_id: client_id.clone(),
        uuid: message_uuid(ctx.property_id, msg.message_id.as_deref()),
        kind: msg.kind,
        event,
        timestamp,
        source,
        environment: wrapt.environment.filter(|e| !e.is_empty()),
        app_version: text(wrapt.release),
        lib: text(msg.context.library.name),
        lib_version: text(msg.context.library.version),
        debug: wrapt.debug,
        webdriver: wrapt.webdriver,
        evidence: wrapt.evidence,
        anonymous_id: text(anonymous_id),
        user_id: text(msg.user_id),
        account_id: text(account_id),
        page: PageParts {
            host,
            path,
            query: query.kept,
            referrer,
        },
        campaign,
        screen_width: width,
        locale: text(msg.context.locale),
        consent: Signals::from_value(msg.context.consent.as_ref()),
        title,
        properties,
        traits,
        removed_params: query.removed,
    })
}

/// Counts of refusals by reason, for the response and the metrics.
#[must_use]
pub fn count_reasons(rejections: &[Rejection]) -> BTreeMap<&'static str, u64> {
    let mut out = BTreeMap::new();
    for r in rejections {
        *out.entry(r.reason.as_str()).or_insert(0) += 1;
    }
    out
}
