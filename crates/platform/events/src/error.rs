//! [`EventsError`] and [`RegistryError`] (plan D5).
//!
//! Messages carry type names, module names, schema names and sizes, never payload or facet
//! values: payloads may hold personal data (ADR-0019).

use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::DbError;

/// What `emit`, `emit_platform` and `dedupe` fail with. Every variant maps to an [`ErrorCode`]
/// through [`HasErrorCode`]:
///
/// | Variant | Code |
/// |---|---|
/// | [`Db`](EventsError::Db), [`Jobs`](EventsError::Jobs) | the wrapped error's own code |
/// | [`PayloadTooLarge`](EventsError::PayloadTooLarge), [`PayloadNotObject`](EventsError::PayloadNotObject), [`Serialize`](EventsError::Serialize), [`FacetsInvalid`](EventsError::FacetsInvalid), [`FacetsTooLarge`](EventsError::FacetsTooLarge) | `validation_failed` |
/// | [`UnknownType`](EventsError::UnknownType), [`NotOwner`](EventsError::NotOwner), [`PlatformEvent`](EventsError::PlatformEvent), [`ModuleEvent`](EventsError::ModuleEvent), [`NoActor`](EventsError::NoActor), [`Decode`](EventsError::Decode), [`AuditContent`](EventsError::AuditContent), [`AuditAgentCall`](EventsError::AuditAgentCall) | `internal` |
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EventsError {
    /// A database failure.
    #[error(transparent)]
    Db(#[from] DbError),
    /// A singleton lease failure (`run_as_singleton`).
    #[error(transparent)]
    Jobs(#[from] wrapt_jobs::JobsError),
    /// No module registered this event type.
    #[error("event type `{0}` is not registered")]
    UnknownType(String),
    /// The transaction's schema is not the schema of the module that owns the type.
    #[error("schema `{schema}` does not own event type `{event_type}`")]
    NotOwner {
        /// The event type.
        event_type: String,
        /// The transaction's schema.
        schema: String,
    },
    /// A platform event type was passed to `emit`; platform crates use `emit_platform`.
    #[error("event type `{0}` is emitted by a platform crate: use `emit_platform`")]
    PlatformEvent(String),
    /// A module event type was passed to `emit_platform`; modules use `emit`.
    #[error("event type `{0}` belongs to a module: use `emit`")]
    ModuleEvent(String),
    /// The serialised payload exceeds the limit.
    #[error("payload of `{event_type}` is {bytes} bytes; the limit is {max}")]
    PayloadTooLarge {
        /// The event type.
        event_type: String,
        /// The serialised size.
        bytes: usize,
        /// The limit.
        max: usize,
    },
    /// The payload is not a JSON object.
    #[error("payload of `{0}` must be a JSON object")]
    PayloadNotObject(String),
    /// The payload could not be serialised to JSON.
    #[error("payload of `{event_type}` cannot be serialised: {message}")]
    Serialize {
        /// The event type.
        event_type: String,
        /// The serialiser's message.
        message: String,
    },
    /// The facets are not a flat object of scalars.
    #[error("facets of `{event_type}` must be a flat object of scalars: {problem}")]
    FacetsInvalid {
        /// The event type.
        event_type: String,
        /// What is wrong (names a key, never its value).
        problem: String,
    },
    /// The serialised facets exceed the limit.
    #[error("facets of `{event_type}` are {bytes} bytes; the limit is {max}")]
    FacetsTooLarge {
        /// The event type.
        event_type: String,
        /// The serialised size.
        bytes: usize,
        /// The limit.
        max: usize,
    },
    /// The transaction has no actor, so the event cannot name one.
    #[error("consumer `{0}` is not registered")]
    UnknownConsumer(String),
    #[error("the transaction has no actor")]
    NoActor,
    /// An audit record's `details` hold content (or are not an object); names the JSON path,
    /// never the value (plan D11).
    #[error("audit details at `{path}` are not allowed (content gate)")]
    AuditContent {
        /// The JSON path of the offending key or value, such as `$.a.b[2]`.
        path: String,
    },
    /// An `agent_call` draft was passed to `audit::record`; those belong to the `AuditWriter`.
    #[error("agent_call audit records go through AuditWriter::record_async, not audit::record")]
    AuditAgentCall,
    /// A stored outbox row cannot be read as an envelope. Names the column, never a value.
    #[error("the event at feed_seq {feed_seq} cannot be decoded: column `{what}` is invalid")]
    Decode {
        /// The row's feed position.
        feed_seq: i64,
        /// The offending column.
        what: &'static str,
    },
}

impl HasErrorCode for EventsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Db(e) => e.error_code(),
            Self::Jobs(e) => e.error_code(),
            Self::PayloadTooLarge { .. }
            | Self::PayloadNotObject(_)
            | Self::Serialize { .. }
            | Self::FacetsInvalid { .. }
            | Self::FacetsTooLarge { .. } => ErrorCode::ValidationFailed,
            Self::UnknownConsumer(_) => ErrorCode::NotFound,
            Self::UnknownType(_)
            | Self::NotOwner { .. }
            | Self::PlatformEvent(_)
            | Self::ModuleEvent(_)
            | Self::NoActor
            | Self::AuditContent { .. }
            | Self::AuditAgentCall
            | Self::Decode { .. } => ErrorCode::Internal,
        }
    }
}

impl From<sqlx::Error> for EventsError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(DbError::from_sqlx(error))
    }
}

/// Why an [`Events`](crate::Events) registry cannot be built. Each message names the type,
/// module or consumer at fault.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// An event type is not `module.entity.verb` in lowercase snake case.
    #[error(
        "module `{module}`: event type `{event_type}` must have three segments `module.entity.verb`, each matching [a-z][a-z0-9_]*"
    )]
    BadTypeName {
        /// The registering module.
        module: String,
        /// The type.
        event_type: String,
    },
    /// The first segment of a type is not the registering module.
    #[error(
        "module `{module}`: event type `{event_type}` must start with `{module}.` (its first segment is the module)"
    )]
    WrongModulePrefix {
        /// The registering module.
        module: String,
        /// The type.
        event_type: String,
    },
    /// A module name is not `[a-z][a-z0-9_]*`.
    #[error("module name `{0}` must match [a-z][a-z0-9_]*")]
    BadModuleName(String),
    /// Two registrations use the same module name.
    #[error("module `{0}` is registered twice")]
    DuplicateModule(String),
    /// Two registrations (or one module twice) use the same event type.
    #[error("event type `{event_type}` is registered by module `{first}` and by module `{second}`")]
    DuplicateType {
        /// The type.
        event_type: String,
        /// The module that registered it first.
        first: String,
        /// The module that registered it again.
        second: String,
    },
    /// An event type has no versions.
    #[error("event type `{0}` has no versions")]
    NoVersions(String),
    /// The versions of a type are not `1..=n` in order.
    #[error(
        "event type `{event_type}`: versions must be 1..=n in order, found version {found} at position {position} (expected {expected})"
    )]
    VersionOrder {
        /// The type.
        event_type: String,
        /// One-based position in the list.
        position: usize,
        /// The version expected there.
        expected: u16,
        /// The version found.
        found: u16,
    },
    /// A version above 1 has no upcaster from the previous one.
    #[error("event type `{event_type}`: version {version} has no upcaster from version {}", .version - 1)]
    MissingUpcaster {
        /// The type.
        event_type: String,
        /// The version.
        version: u16,
    },
    /// A type is marked `activity` but its module registered no describer.
    #[error(
        "event type `{event_type}` is marked activity but module `{module}` has no activity describer"
    )]
    MissingDescriber {
        /// The type.
        event_type: String,
        /// The module.
        module: String,
    },
    /// A consumer name is not dotted lowercase snake case of at most 63 bytes.
    #[error(
        "consumer name `{0}` must match [a-z][a-z0-9_]*(.[a-z][a-z0-9_]*)* and be at most 63 bytes"
    )]
    BadConsumerName(String),
    /// Two consumers use the same name.
    #[error("consumer `{0}` is registered twice")]
    DuplicateConsumer(String),
    /// A consumer's filter names a type nobody registered.
    #[error("consumer `{consumer}` filters on event type `{event_type}`, which is not registered")]
    UnknownFilterType {
        /// The consumer.
        consumer: String,
        /// The type.
        event_type: String,
    },
    /// A consumer's filter names a module nobody registered.
    #[error("consumer `{consumer}` filters on module `{module}`, which is not registered")]
    UnknownFilterModule {
        /// The consumer.
        consumer: String,
        /// The module.
        module: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_follow_the_plan() {
        let cases = [
            (
                EventsError::UnknownType("a.b.c".into()),
                ErrorCode::Internal,
            ),
            (
                EventsError::NotOwner {
                    event_type: "a.b.c".into(),
                    schema: "s".into(),
                },
                ErrorCode::Internal,
            ),
            (
                EventsError::PlatformEvent("a.b.c".into()),
                ErrorCode::Internal,
            ),
            (
                EventsError::ModuleEvent("a.b.c".into()),
                ErrorCode::Internal,
            ),
            (EventsError::NoActor, ErrorCode::Internal),
            (
                EventsError::PayloadNotObject("a.b.c".into()),
                ErrorCode::ValidationFailed,
            ),
            (
                EventsError::PayloadTooLarge {
                    event_type: "a.b.c".into(),
                    bytes: 2,
                    max: 1,
                },
                ErrorCode::ValidationFailed,
            ),
            (
                EventsError::FacetsTooLarge {
                    event_type: "a.b.c".into(),
                    bytes: 2,
                    max: 1,
                },
                ErrorCode::ValidationFailed,
            ),
        ];
        for (err, code) in cases {
            assert_eq!(err.error_code(), code, "{err}");
        }
        assert_eq!(
            EventsError::Db(DbError::NotFound).error_code(),
            ErrorCode::NotFound
        );
    }
}

impl wrapt_db::Transient for EventsError {
    fn transient_sqlstate(&self) -> Option<&str> {
        match self {
            Self::Db(error) => wrapt_db::Transient::transient_sqlstate(error),
            Self::Jobs(error) => wrapt_db::Transient::transient_sqlstate(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod transient_tests {
    use wrapt_db::Transient;

    use super::*;

    fn wrapped(code: &str) -> EventsError {
        EventsError::Db(DbError::Internal {
            sqlstate: Some(code.to_owned()),
            error: sqlx::Error::RowNotFound,
        })
    }

    #[test]
    fn a_wrapped_serialization_failure_or_deadlock_is_transient() {
        assert_eq!(wrapped("40001").transient_sqlstate(), Some("40001"));
        assert_eq!(wrapped("40P01").transient_sqlstate(), Some("40P01"));
        assert!(wrapped("40001").is_transient_conflict());
    }

    #[test]
    fn a_wrapped_unique_violation_and_other_errors_are_not() {
        assert!(!wrapped("23505").is_transient_conflict());
        assert!(!EventsError::NoActor.is_transient_conflict());
    }
}
