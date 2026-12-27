//! Typed UUIDv7 ids (ADR-0003).
//!
//! `id!(TaskId)` declares a newtype over [`uuid::Uuid`] generated with `Uuid::now_v7()`, so ids are
//! time-ordered and exist before insert. The macro expands to `__id_base!` plus the feature-gated
//! helpers `__id_sqlx!` and `__id_utoipa!`, which are no-ops without the `sqlx` and `utoipa` features
//! of this crate (a `cfg` inside the expansion would be evaluated in the calling crate, so the
//! feature-gated variants are separate macros).

/// Error for text that is not a canonical hyphenated UUID.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid id: {0}")]
pub struct IdParseError(String);

impl IdParseError {
    /// Parses the canonical 36-character hyphenated form.
    ///
    /// # Errors
    /// Fails for anything that is not a canonical UUID.
    #[doc(hidden)]
    pub fn parse_uuid(s: &str) -> Result<uuid::Uuid, Self> {
        if s.len() != 36 {
            return Err(Self(format!(
                "expected a 36-character UUID, got {} characters",
                s.len()
            )));
        }
        uuid::Uuid::parse_str(s).map_err(|e| Self(e.to_string()))
    }
}

impl crate::error::HasErrorCode for IdParseError {
    fn error_code(&self) -> crate::error::ErrorCode {
        crate::error::ErrorCode::MalformedRequest
    }
}

/// Declares a typed UUIDv7 id. See the module documentation.
///
/// The generated type deliberately has no `Default`: a default id would silently invent a new
/// identity. Call `new()` explicitly.
#[macro_export]
macro_rules! id {
    ($(#[$meta:meta])* $vis:vis $name:ident) => {
        $crate::__id_base!($(#[$meta])* $vis $name);
        $crate::__id_sqlx!($name);
        $crate::__id_utoipa!($name);
    };
}

/// Base impls of `id!`. Not public API.
#[doc(hidden)]
#[macro_export]
macro_rules! __id_base {
    ($(#[$meta:meta])* $vis:vis $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        $vis struct $name($crate::__private::uuid::Uuid);

        impl $name {
            /// A new time-ordered (UUIDv7) id.
            #[must_use]
            #[allow(clippy::new_without_default)] // ids have no `Default` on purpose
            pub fn new() -> Self {
                Self($crate::__private::uuid::Uuid::now_v7())
            }

            /// Wraps an existing UUID.
            #[must_use]
            pub const fn from_uuid(uuid: $crate::__private::uuid::Uuid) -> Self {
                Self(uuid)
            }

            /// The underlying UUID.
            #[must_use]
            pub const fn as_uuid(&self) -> $crate::__private::uuid::Uuid {
                self.0
            }
        }

        impl ::core::fmt::Display for $name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                ::core::fmt::Display::fmt(&self.0.hyphenated(), f)
            }
        }

        impl ::core::str::FromStr for $name {
            type Err = $crate::id::IdParseError;

            fn from_str(s: &str) -> ::core::result::Result<Self, Self::Err> {
                $crate::id::IdParseError::parse_uuid(s).map(Self)
            }
        }

        impl ::core::convert::From<$crate::__private::uuid::Uuid> for $name {
            fn from(uuid: $crate::__private::uuid::Uuid) -> Self {
                Self(uuid)
            }
        }

        impl ::core::convert::From<$name> for $crate::__private::uuid::Uuid {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl $crate::__private::serde::Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> ::core::result::Result<S::Ok, S::Error>
            where
                S: $crate::__private::serde::Serializer,
            {
                $crate::__private::serde::Serialize::serialize(&self.0, serializer)
            }
        }

        impl<'de> $crate::__private::serde::Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> ::core::result::Result<Self, D::Error>
            where
                D: $crate::__private::serde::Deserializer<'de>,
            {
                // Compact formats carry the 16 raw bytes, which is what `Serialize` writes there.
                if !deserializer.is_human_readable() {
                    return <$crate::__private::uuid::Uuid as $crate::__private::serde::Deserialize>::deserialize(deserializer).map(Self);
                }
                // The uuid crate also accepts non-canonical spellings; require the canonical one.
                let text = <::std::borrow::Cow<'de, str> as $crate::__private::serde::Deserialize>::deserialize(deserializer)?;
                $crate::id::IdParseError::parse_uuid(&text)
                    .map(Self)
                    .map_err(<D::Error as $crate::__private::serde::de::Error>::custom)
            }
        }
    };
}

/// sqlx impls of `id!` (`UUID`), delegating to `uuid::Uuid`. The variant is chosen by wrapt-core's
/// own `sqlx` feature, so calling crates need no `sqlx` dependency or feature of their own.
#[cfg(feature = "sqlx")]
#[doc(hidden)]
#[macro_export]
macro_rules! __id_sqlx {
    ($name:ident) => {
        impl $crate::__private::sqlx::Type<$crate::__private::sqlx::Postgres> for $name {
            fn type_info() -> $crate::__private::sqlx::postgres::PgTypeInfo {
                <$crate::__private::uuid::Uuid as $crate::__private::sqlx::Type<
                    $crate::__private::sqlx::Postgres,
                >>::type_info()
            }

            fn compatible(ty: &$crate::__private::sqlx::postgres::PgTypeInfo) -> bool {
                <$crate::__private::uuid::Uuid as $crate::__private::sqlx::Type<
                    $crate::__private::sqlx::Postgres,
                >>::compatible(ty)
            }
        }

        impl $crate::__private::sqlx::postgres::PgHasArrayType for $name {
            fn array_type_info() -> $crate::__private::sqlx::postgres::PgTypeInfo {
                <$crate::__private::uuid::Uuid as $crate::__private::sqlx::postgres::PgHasArrayType>::array_type_info()
            }

            fn array_compatible(ty: &$crate::__private::sqlx::postgres::PgTypeInfo) -> bool {
                <$crate::__private::uuid::Uuid as $crate::__private::sqlx::postgres::PgHasArrayType>::array_compatible(ty)
            }
        }

        impl<'q> $crate::__private::sqlx::Encode<'q, $crate::__private::sqlx::Postgres> for $name {
            fn encode_by_ref(
                &self,
                buf: &mut $crate::__private::sqlx::postgres::PgArgumentBuffer,
            ) -> ::core::result::Result<
                $crate::__private::sqlx::encode::IsNull,
                $crate::__private::sqlx::error::BoxDynError,
            > {
                <$crate::__private::uuid::Uuid as $crate::__private::sqlx::Encode<
                    'q,
                    $crate::__private::sqlx::Postgres,
                >>::encode_by_ref(&self.0, buf)
            }
        }

        impl<'r> $crate::__private::sqlx::Decode<'r, $crate::__private::sqlx::Postgres> for $name {
            fn decode(
                value: $crate::__private::sqlx::postgres::PgValueRef<'r>,
            ) -> ::core::result::Result<Self, $crate::__private::sqlx::error::BoxDynError> {
                <$crate::__private::uuid::Uuid as $crate::__private::sqlx::Decode<
                    'r,
                    $crate::__private::sqlx::Postgres,
                >>::decode(value)
                .map(Self)
            }
        }
    };
}

/// sqlx impls of `id!`; a no-op without wrapt-core's `sqlx` feature.
#[cfg(not(feature = "sqlx"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __id_sqlx {
    ($name:ident) => {};
}

/// utoipa impls of `id!`; a no-op without wrapt-core's `utoipa` feature.
#[cfg(not(feature = "utoipa"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __id_utoipa {
    ($name:ident) => {};
}

/// utoipa impls of `id!`: a string with `format: uuid`. The `cfg` is evaluated here, in
/// wrapt-core, so the calling crate needs no feature of its own.
#[cfg(feature = "utoipa")]
#[doc(hidden)]
#[macro_export]
macro_rules! __id_utoipa {
    ($name:ident) => {
        impl $crate::__private::utoipa::PartialSchema for $name {
            fn schema() -> $crate::__private::utoipa::openapi::RefOr<
                $crate::__private::utoipa::openapi::schema::Schema,
            > {
                use $crate::__private::utoipa::openapi::schema::{
                    KnownFormat, ObjectBuilder, SchemaFormat, Type,
                };
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .format(::core::option::Option::Some(SchemaFormat::KnownFormat(
                        KnownFormat::Uuid,
                    )))
                    .into()
            }
        }

        impl $crate::__private::utoipa::ToSchema for $name {}
    };
}

id!(
    /// Id of a user (people, the system user and agents' accountable users).
    pub UserId
);
id!(
    /// Id of an agent grant (ADR-0009).
    pub GrantId
);
id!(
    /// Id of one request; echoed as `request_id` in problems (ADR-0004).
    pub RequestId
);
id!(
    /// Groups everything one action caused (ADR-0006).
    pub CorrelationId
);

impl From<RequestId> for CorrelationId {
    /// A request's id is the default correlation id.
    fn from(id: RequestId) -> Self {
        Self::from_uuid(id.as_uuid())
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    crate::id!(
        /// A test id.
        TaskId
    );

    #[test]
    fn id_parse_error_is_a_malformed_request() {
        use crate::error::{ErrorCode, HasErrorCode};
        let err = TaskId::from_str("nope").unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::MalformedRequest);
    }

    #[test]
    fn new_is_version_7() {
        let id = TaskId::new();
        assert_eq!(id.as_uuid().get_version_num(), 7);
    }

    #[test]
    fn ids_sort_in_creation_order() {
        let ids: Vec<TaskId> = (0..1000).map(|_| TaskId::new()).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
    }

    #[test]
    fn serde_is_bare_uuid_string() {
        let id = TaskId::new();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{id}\""));
        let back: TaskId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
    }

    /// A non-human-readable deserializer that presents the 16 bytes the way `Uuid`'s own
    /// `Serialize` writes them in compact formats.
    struct Compact([u8; 16]);

    impl<'de> serde::Deserializer<'de> for Compact {
        type Error = serde::de::value::Error;

        fn deserialize_any<V: serde::de::Visitor<'de>>(
            self,
            v: V,
        ) -> Result<V::Value, Self::Error> {
            v.visit_bytes(&self.0)
        }

        fn is_human_readable(&self) -> bool {
            false
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
            byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map
            struct enum identifier ignored_any
        }
    }

    #[test]
    fn deserialize_accepts_what_serialize_writes_in_compact_formats() {
        let uuid = uuid::Uuid::from_bytes([
            0xff, 0x01, 0x80, 0x7f, 0xfe, 0x02, 0x70, 0xc3, 0xa9, 0x99, 0x00, 0xb0, 0xd1, 0xe2,
            0xf3, 0x04,
        ]);
        let id: TaskId = serde::Deserialize::deserialize(Compact(*uuid.as_bytes()))
            .unwrap_or_else(|e| panic!("compact deserialize failed: {e}"));
        assert_eq!(id.as_uuid(), uuid);
    }

    #[test]
    fn display_from_str_round_trip() {
        let id = TaskId::new();
        let parsed = TaskId::from_str(&id.to_string()).unwrap();
        assert_eq!(parsed, id);
    }

    #[test]
    fn parse_errors() {
        assert!(TaskId::from_str("not-a-uuid").is_err());
        assert!(TaskId::from_str("").is_err());
        assert!(serde_json::from_str::<TaskId>("\"T-205\"").is_err());
        assert!(serde_json::from_str::<TaskId>("42").is_err());
    }

    #[test]
    fn core_ids_exist_and_are_distinct_types() {
        let u = crate::id::UserId::new();
        let _g = crate::id::GrantId::new();
        let r = crate::id::RequestId::new();
        let c = crate::id::CorrelationId::from(r);
        assert_eq!(c.as_uuid(), r.as_uuid());
        assert_eq!(u.to_string().len(), 36);
    }

    #[test]
    fn conversions() {
        let u = uuid::Uuid::now_v7();
        let id = TaskId::from_uuid(u);
        assert_eq!(uuid::Uuid::from(id), u);
        assert_eq!(TaskId::from(u), id);
    }
}
