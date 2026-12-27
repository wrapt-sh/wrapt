//! Keyset cursors (ADR-0004 D14): what a page remembers about its last row.
//!
//! A cursor is the base64url encoding, without padding, of the JSON object
//! `{"v": [<sort values>], "id": "<uuid>", "h": "<query hash>", "g": <group key>?}`:
//!
//! * `v` holds the last row's value for each sort key, in sort order (`null` for a null value);
//! * `id` is the row's id, the implicit last sort key;
//! * `h` is the first 16 bytes (hex) of the SHA-256 of the canonical JSON of the query's
//!   `filter`, the optional module base filter, `text`, `sort` and, for a grouped query, the group field and the selected
//!   group key. The page size (`limit`, `per_group_limit`) and `include_total` are not part of
//!   it, so the same query with another page size continues;
//! * `g` is present only in a grouped query's cursor (`null` is the null group).
//!
//! Cursors are not signed. Their values are type-checked against the sort fields and bound, and
//! the visibility predicate always applies, so a forged cursor can only move the page start.

use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::error::{ErrorCode, FieldError, Problem};
use wrapt_core::page::Cursor;
use wrapt_core::query::{Filter, SortKey};
use wrapt_core::time::{Date, Timestamp};

use super::registry::FieldType;
use super::validate::{Typed, ValidatedQuery};
use crate::ApiError;
use crate::merge_patch::double_option;

/// A sort or group value as a cursor stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyValue {
    /// SQL `NULL`.
    Null,
    /// A text or enum value.
    Text(String),
    /// A number.
    Int(i64),
    /// PostgreSQL numeric's plain decimal text, kept as a JSON string.
    Decimal(String),
    /// A calendar date.
    Date(Date),
    /// A point in time.
    Instant(Timestamp),
    /// A user id.
    Uuid(Uuid),
}

impl KeyValue {
    /// The value as JSON, as it appears in a cursor and as a group's `key`.
    #[must_use]
    pub fn to_json(&self) -> Json {
        match self {
            Self::Null => Json::Null,
            Self::Text(s) | Self::Decimal(s) => Json::String(s.clone()),
            Self::Int(n) => Json::from(*n),
            Self::Date(d) => Json::String(d.to_string()),
            Self::Instant(t) => Json::String(t.to_string()),
            Self::Uuid(u) => Json::String(u.hyphenated().to_string()),
        }
    }

    /// Reads a JSON value for a field of type `ty`; `None` when it does not fit the type
    /// (an enum value must be declared). `null` is [`KeyValue::Null`] for any type.
    #[must_use]
    pub fn from_json(ty: FieldType, value: &Json) -> Option<Self> {
        if value.is_null() {
            return Some(Self::Null);
        }
        match (ty, value) {
            (FieldType::Text, Json::String(s)) => Some(Self::Text(s.clone())),
            (FieldType::Enum(values), Json::String(s)) => {
                values.contains(&s.as_str()).then(|| Self::Text(s.clone()))
            }
            (FieldType::Number, Json::Number(n)) => n.as_i64().map(Self::Int),
            (FieldType::Decimal, Json::String(s)) if plain_decimal(s) => {
                Some(Self::Decimal(s.clone()))
            }
            (FieldType::Date, Json::String(s)) => Date::from_str(s).ok().map(Self::Date),
            (FieldType::Instant, Json::String(s)) => Timestamp::from_str(s).ok().map(Self::Instant),
            (FieldType::User | FieldType::Id, Json::String(s)) => {
                Uuid::parse_str(s).ok().map(Self::Uuid)
            }
            _ => None,
        }
    }

    /// The canonical value of a validated group key; `None` for a relative, ref or bool operand,
    /// which a group key never is.
    #[must_use]
    pub fn from_typed(typed: &Typed) -> Option<Self> {
        match typed {
            Typed::Text(s) => Some(Self::Text(s.clone())),
            Typed::Int(n) => Some(Self::Int(*n)),
            Typed::Date(d) => Some(Self::Date(*d)),
            Typed::Instant(t) => Some(Self::Instant(*t)),
            Typed::User(u) => Some(Self::Uuid(u.as_uuid())),
            Typed::Id(u) => Some(Self::Uuid(*u)),
            Typed::Relative(_) | Typed::Ref(_) | Typed::Bool(_) | Typed::Decimal(_) => None,
        }
    }
}

/// PostgreSQL numeric::text form: `-?\d+(\.\d+)?`, with ASCII digits and no exponent.
fn plain_decimal(text: &str) -> bool {
    let text = text.strip_prefix('-').unwrap_or(text);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match text.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(text),
    }
}

/// Where a page ended: the last row's sort values and id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    /// One value per sort key of the query, in sort order.
    pub values: Vec<KeyValue>,
    /// The row's id.
    pub id: Uuid,
}

/// The group a cursor of a grouped query belongs to.
#[derive(Debug, Clone, Copy)]
pub struct GroupSel<'a> {
    /// The group-by field's name.
    pub field: &'a str,
    /// The group's key ([`KeyValue::Null`] for the null group).
    pub key: &'a KeyValue,
}

/// A failure with its pointer, as `invalid_query`.
pub(crate) fn invalid_query(pointer: &str, message: impl Into<String>) -> ApiError {
    let message = message.into();
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(message.clone())
            .field_error(FieldError::new(pointer, "invalid_value", message)),
    )
}

#[derive(Serialize)]
struct HashGroup<'a> {
    field: &'a str,
    key: Json,
}

#[derive(Serialize)]
struct HashInput<'a> {
    filter: &'a Option<Filter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: &'a Option<Filter>,
    text: &'a Option<String>,
    sort: &'a [SortKey],
    group: Option<HashGroup<'a>>,
}

/// The query hash a cursor carries (32 lowercase hex characters).
///
/// It covers the request's filter, the optional base filter, the trimmed free text, the request's
/// sort and, for a grouped
/// query, the group field and key. It does not cover the page size or `include_total`.
#[must_use]
pub fn query_hash(q: &ValidatedQuery, group: Option<GroupSel<'_>>) -> String {
    let input = HashInput {
        filter: &q.request.filter,
        base: &q.base_request,
        text: &q.text,
        sort: &q.request.sort,
        group: group.map(|g| HashGroup {
            field: g.field,
            key: g.key.to_json(),
        }),
    };
    // Serialising plain data cannot fail; an empty input would only weaken the hash.
    let bytes = serde_json::to_vec(&input).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(32);
    for b in &digest[..16] {
        out.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(b & 0xf), 16).unwrap_or('0'));
    }
    out
}

#[derive(Serialize)]
struct Payload<'a> {
    v: Vec<Json>,
    id: Uuid,
    h: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    g: Option<Json>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPayload {
    v: Vec<Json>,
    id: Uuid,
    h: String,
    #[serde(default, deserialize_with = "double_option")]
    g: Option<Option<Json>>,
}

/// Encodes `position` as the cursor of query `q` (of group `group` for a grouped query).
#[must_use]
pub fn encode(q: &ValidatedQuery, group: Option<GroupSel<'_>>, position: &Position) -> Cursor {
    let hash = query_hash(q, group);
    let payload = Payload {
        v: position.values.iter().map(KeyValue::to_json).collect(),
        id: position.id,
        h: &hash,
        g: group.map(|g| g.key.to_json()),
    };
    let json = serde_json::to_vec(&payload).unwrap_or_default();
    Cursor::new(URL_SAFE_NO_PAD.encode(json))
}

fn bad_cursor(why: &str) -> ApiError {
    invalid_query("/cursor", format!("the cursor is not valid: {why}"))
}

/// Decodes the request's cursor for query `q` (for group `group` in a grouped query); `None`
/// when the request has no cursor.
///
/// # Errors
/// `400 invalid_query` when the text does not decode, has the wrong shape or holds values that do
/// not fit the sort fields' types; `400 cursor_mismatch` when it was issued for another filter,
/// text, sort or group.
pub fn decode(
    q: &ValidatedQuery,
    group: Option<GroupSel<'_>>,
) -> Result<Option<Position>, ApiError> {
    let Some(cursor) = &q.cursor else {
        return Ok(None);
    };
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor.as_str())
        .map_err(|_| bad_cursor("it does not decode"))?;
    let raw: RawPayload =
        serde_json::from_slice(&bytes).map_err(|_| bad_cursor("it has the wrong shape"))?;
    if raw.h != query_hash(q, group) {
        return Err(ApiError::from_code(ErrorCode::CursorMismatch)
            .with_detail("The cursor was issued for a different query; start again without it."));
    }
    let expected_group = group.map(|g| g.key.to_json());
    if raw.g.clone().map(|g| g.unwrap_or(Json::Null)) != expected_group {
        return Err(ApiError::from_code(ErrorCode::CursorMismatch)
            .with_detail("The cursor belongs to a different group."));
    }
    if raw.v.len() != q.sort.len() {
        return Err(bad_cursor("it does not fit the sort"));
    }
    let values = raw
        .v
        .iter()
        .zip(&q.sort)
        .map(|(v, key)| {
            KeyValue::from_json(key.field.ty, v)
                .filter(|k| key.field.nullable || *k != KeyValue::Null)
                .ok_or_else(|| bad_cursor("a value does not fit its sort field"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(Position { values, id: raw.id }))
}
