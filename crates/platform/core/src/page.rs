//! Pagination types (ADR-0004).
//!
//! Keyset pagination: a response is `{"items":[…],"next_cursor":"…"|null}`; `total` appears only when
//! asked for (`include_total`) and is capped at 10,000 with `"total_capped": true` beyond. Cursor
//! encoding is the HTTP layer's job (KR7); here a cursor is an opaque string.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value as Json;

use crate::query::QueryError;

/// Largest `total` a page reports.
pub const TOTAL_CAP: u64 = 10_000;

/// An opaque continuation token.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(String);

impl Cursor {
    /// Wraps an encoded cursor.
    #[must_use]
    pub fn new(encoded: impl Into<String>) -> Self {
        Self(encoded.into())
    }

    /// The encoded text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A page size: 1 to 200, default 50. Out of range is an `invalid_query` error, not a silent clamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Limit(u16);

impl Limit {
    /// The default page size.
    pub const DEFAULT: Self = Self(50);
    /// The largest page size.
    pub const MAX: u16 = 200;

    /// Checks the range.
    ///
    /// # Errors
    /// `invalid_query` unless `1 <= n <= 200`.
    pub fn new(n: u32) -> Result<Self, QueryError> {
        match u16::try_from(n) {
            Ok(v) if (1..=Self::MAX).contains(&v) => Ok(Self(v)),
            _ => Err(QueryError::new(format!(
                "limit must be between 1 and {}, got {n}",
                Self::MAX
            ))),
        }
    }

    /// The page size.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl Default for Limit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Serialize for Limit {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u16(self.0)
    }
}

impl<'de> Deserialize<'de> for Limit {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let n = u32::deserialize(d)?;
        Self::new(n).map_err(serde::de::Error::custom)
    }
}

/// One page of results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct Page<T> {
    /// The items.
    pub items: Vec<T>,
    /// Continuation token, `null` on the last page.
    #[cfg_attr(feature = "utoipa", schema(required = true))]
    pub next_cursor: Option<Cursor>,
    /// Total matching rows (capped), only when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = u64, required = false))]
    pub total: Option<u64>,
    /// `true` when the real total is above [`TOTAL_CAP`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub total_capped: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if signature
const fn is_false(b: &bool) -> bool {
    !*b
}

impl<T> Page<T> {
    /// A page without a total.
    #[must_use]
    pub const fn new(items: Vec<T>, next_cursor: Option<Cursor>) -> Self {
        Self {
            items,
            next_cursor,
            total: None,
            total_capped: false,
        }
    }

    /// Sets the total, capping it at [`TOTAL_CAP`].
    #[must_use]
    pub const fn with_total(mut self, count: u64) -> Self {
        if count > TOTAL_CAP {
            self.total = Some(TOTAL_CAP);
            self.total_capped = true;
        } else {
            self.total = Some(count);
            self.total_capped = false;
        }
        self
    }

    /// Maps the items, keeping cursor and total.
    #[must_use]
    pub fn map<U>(self, f: impl FnMut(T) -> U) -> Page<U> {
        Page {
            items: self.items.into_iter().map(f).collect(),
            next_cursor: self.next_cursor,
            total: self.total,
            total_capped: self.total_capped,
        }
    }
}

/// One group of a grouped list (a board column).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct Group<T> {
    /// The group key, e.g. a status; `null` for rows without a value.
    #[cfg_attr(feature = "utoipa", schema(value_type = crate::query::GroupKey))]
    pub key: Json,
    /// Rows in the group.
    pub count: u64,
    /// The first page of the group.
    pub items: Vec<T>,
    /// Continuation token for this group.
    #[cfg_attr(feature = "utoipa", schema(required = true))]
    pub next_cursor: Option<Cursor>,
}

/// A grouped list: `{"groups":[{"key","count","items","next_cursor"}]}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct GroupedPage<T> {
    /// The groups.
    pub groups: Vec<Group<T>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ErrorCode, HasErrorCode};
    use serde_json::json;

    #[test]
    fn limit_default_and_bounds() {
        assert_eq!(Limit::default().get(), 50);
        assert_eq!(Limit::DEFAULT.get(), 50);
        assert_eq!(Limit::MAX, 200);
        assert_eq!(Limit::new(1).unwrap().get(), 1);
        assert_eq!(Limit::new(200).unwrap().get(), 200);
        for bad in [0, 201, 10_000, u32::MAX] {
            let err = Limit::new(bad).unwrap_err();
            assert_eq!(err.error_code(), ErrorCode::InvalidQuery);
            assert!(err.to_string().contains("limit"), "{err}");
        }
    }

    #[test]
    fn limit_serde_is_strict() {
        assert_eq!(
            serde_json::to_value(Limit::new(25).unwrap()).unwrap(),
            json!(25)
        );
        assert_eq!(
            serde_json::from_value::<Limit>(json!(200)).unwrap().get(),
            200
        );
        assert!(serde_json::from_value::<Limit>(json!(0)).is_err());
        assert!(serde_json::from_value::<Limit>(json!(201)).is_err());
        assert!(serde_json::from_value::<Limit>(json!(-1)).is_err());
        assert!(serde_json::from_value::<Limit>(json!("50")).is_err());
    }

    #[test]
    fn cursor_is_an_opaque_string() {
        let c = Cursor::new("eyJ4IjoxfQ");
        assert_eq!(c.as_str(), "eyJ4IjoxfQ");
        assert_eq!(serde_json::to_value(&c).unwrap(), json!("eyJ4IjoxfQ"));
        assert_eq!(
            serde_json::from_value::<Cursor>(json!("abc")).unwrap(),
            Cursor::new("abc")
        );
    }

    #[test]
    fn page_json_without_total() {
        let page = Page::new(vec![1, 2, 3], None);
        assert_eq!(
            serde_json::to_value(&page).unwrap(),
            json!({"items": [1, 2, 3], "next_cursor": null})
        );
        let page = Page::new(vec!["a"], Some(Cursor::new("c1")));
        assert_eq!(
            serde_json::to_value(&page).unwrap(),
            json!({"items": ["a"], "next_cursor": "c1"})
        );
    }

    #[test]
    fn page_total_and_cap() {
        let p = Page::new(vec![1], None).with_total(42);
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            json!({"items": [1], "next_cursor": null, "total": 42})
        );
        let p = Page::new(vec![1], None).with_total(10_000);
        assert_eq!(p.total, Some(10_000));
        assert!(!p.total_capped);
        let p = Page::new(vec![1], None).with_total(10_001);
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            json!({"items": [1], "next_cursor": null, "total": 10_000, "total_capped": true})
        );
        let back: Page<i32> = serde_json::from_value(serde_json::to_value(&p).unwrap()).unwrap();
        assert_eq!(back, p);
        let bare: Page<i32> =
            serde_json::from_value(json!({"items": [], "next_cursor": null})).unwrap();
        assert_eq!(bare.total, None);
        assert!(!bare.total_capped);
    }

    #[test]
    fn page_map_keeps_cursor_and_total() {
        let p = Page::new(vec![1, 2], Some(Cursor::new("c")))
            .with_total(2)
            .map(|n| n * 10);
        assert_eq!(p.items, vec![10, 20]);
        assert_eq!(p.next_cursor, Some(Cursor::new("c")));
        assert_eq!(p.total, Some(2));
    }

    #[test]
    fn grouped_page_json() {
        let page = GroupedPage {
            groups: vec![
                Group {
                    key: json!("todo"),
                    count: 12,
                    items: vec![1, 2],
                    next_cursor: Some(Cursor::new("k")),
                },
                Group {
                    key: json!(null),
                    count: 0,
                    items: vec![],
                    next_cursor: None,
                },
            ],
        };
        assert_eq!(
            serde_json::to_value(&page).unwrap(),
            json!({"groups": [
                {"key": "todo", "count": 12, "items": [1, 2], "next_cursor": "k"},
                {"key": null, "count": 0, "items": [], "next_cursor": null}
            ]})
        );
        let back: GroupedPage<i32> =
            serde_json::from_value(serde_json::to_value(&page).unwrap()).unwrap();
        assert_eq!(back, page);
    }
}
