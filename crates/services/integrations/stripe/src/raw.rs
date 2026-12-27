//! Raw Stripe objects (DT7a D2): the bytes exactly as Stripe sent them.
//!
//! Nothing here re-serialises. A [`RawObject`] is checked once to be a JSON object and keeps its
//! bytes; the archive of raw objects (ADR-0074) stores them as they are.

use std::fmt;

use bytes::Bytes;
use serde_json::{Map, Value, value::RawValue};
use wrapt_core::time::Timestamp;

use crate::error::StripeError;

/// One Stripe object as received.
#[derive(Clone, PartialEq, Eq)]
pub struct RawObject {
    bytes: Bytes,
    id: Option<String>,
    object: Option<String>,
}

impl RawObject {
    /// An object from a whole response body, whitespace around it included.
    ///
    /// # Errors
    /// [`StripeError::BadResponse`] when the body is not UTF-8 JSON holding one object.
    pub fn from_body(body: Bytes) -> Result<Self, StripeError> {
        const BAD: StripeError = StripeError::BadResponse("a JSON object");
        let text = std::str::from_utf8(&body).map_err(|_| BAD)?;
        // `Map` accepts only an object; a string, array, number or `null` fails here.
        let Value::Object(map) = serde_json::from_str::<Value>(text).map_err(|_| BAD)? else {
            return Err(BAD);
        };
        Ok(Self {
            id: text_of(&map, "id"),
            object: text_of(&map, "object"),
            bytes: body,
        })
    }

    /// An object from one list item: the exact text of the item inside the page body.
    ///
    /// # Errors
    /// [`StripeError::BadResponse`] when the item is not an object.
    pub fn from_raw_value(item: &RawValue) -> Result<Self, StripeError> {
        Self::from_body(Bytes::copy_from_slice(item.get().as_bytes()))
    }

    /// Stripe's `id`, when the object has a string one.
    #[must_use]
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// Stripe's `object` field (`customer`, `invoice`, ...), when it has a string one.
    #[must_use]
    pub fn object(&self) -> Option<&str> {
        self.object.as_deref()
    }

    /// The JSON text, as received.
    #[must_use]
    pub fn get(&self) -> &str {
        // Checked as UTF-8 in the constructors; an empty text is the unreachable fallback.
        std::str::from_utf8(&self.bytes).unwrap_or_default()
    }

    /// The bytes, as received.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// The bytes, consuming the object.
    #[must_use]
    pub fn into_bytes(self) -> Bytes {
        self.bytes
    }

    /// The object parsed into a JSON value (a copy; the bytes stay untouched).
    ///
    /// # Errors
    /// [`StripeError::BadResponse`] if the bytes no longer parse (they did when it was made).
    pub fn to_value(&self) -> Result<Value, StripeError> {
        serde_json::from_slice(&self.bytes).map_err(|_| StripeError::BadResponse("a JSON object"))
    }
}

fn text_of(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(str::to_owned)
}

impl fmt::Debug for RawObject {
    /// Names the object and its size, never its content (ADR-0019).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawObject")
            .field("id", &self.id)
            .field("object", &self.object)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// A value with where and when it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched<T> {
    /// What Stripe sent.
    pub value: T,
    /// When the response arrived, from the injected clock (ADR-0074 section 5).
    pub fetched_at: Timestamp,
    /// The `Stripe-Version` that was sent.
    pub api_version: String,
    /// Stripe's `Request-Id` header, when well formed.
    pub request_id: Option<String>,
    /// `Idempotent-Replayed: true`: Stripe answered from an earlier request with the same key.
    pub replayed: bool,
    /// The `Stripe-Version` response header, when Stripe sent one and it is well formed: the
    /// version that served the request, which a contract check compares with the pinned one.
    pub served_version: Option<String>,
}

impl<T> Fetched<T> {
    /// The same metadata around another value.
    #[must_use]
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Fetched<U> {
        Fetched {
            value: f(self.value),
            fetched_at: self.fetched_at,
            api_version: self.api_version,
            request_id: self.request_id,
            replayed: self.replayed,
            served_version: self.served_version,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn an_object_keeps_its_bytes_and_names() {
        let body = Bytes::from_static(b" {\"b\": 1, \"id\":\"cus_1\",\"object\":\"customer\"}\n");
        let o = RawObject::from_body(body.clone()).unwrap();
        assert_eq!(o.bytes(), &body);
        assert_eq!(o.id(), Some("cus_1"));
        assert_eq!(o.object(), Some("customer"));
        assert_eq!(o.to_value().unwrap()["b"], 1);
    }

    #[test]
    fn only_objects_are_accepted() {
        for bad in [&b"[]"[..], b"1", b"null", b"\"x\"", b"", b"{", b"\xff{}"] {
            assert!(RawObject::from_body(Bytes::copy_from_slice(bad)).is_err());
        }
        let o = RawObject::from_body(Bytes::from_static(b"{\"id\":5}")).unwrap();
        assert_eq!(o.id(), None);
    }

    #[test]
    fn a_list_item_is_its_exact_text() {
        #[derive(serde::Deserialize)]
        struct Page {
            data: Vec<Box<RawValue>>,
        }
        let page: Page = serde_json::from_str("{\"data\":[ {\"a\" :1} ]}").unwrap();
        let items = page.data;
        let o = RawObject::from_raw_value(&items[0]).unwrap();
        assert_eq!(o.get(), "{\"a\" :1}");
    }

    #[test]
    fn debug_has_no_content() {
        let o = RawObject::from_body(Bytes::from_static(
            b"{\"id\":\"cus_1\",\"email\":\"jane.roe@acme.example\"}",
        ))
        .unwrap();
        assert!(!format!("{o:?}").contains("jane"));
    }
}
