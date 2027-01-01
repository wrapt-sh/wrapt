//! [`GraphError`], [`RegistryError`] and [`StartupCheckError`] (plan D12).
//!
//! Messages carry keys, ids and names of schemas, never titles: titles may be personal data
//! (ADR-0008).

use std::fmt;

use uuid::Uuid;
use wrapt_core::refs::Prefix;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::DbError;

/// What a graph call fails with. Every variant maps to an [`ErrorCode`] through [`HasErrorCode`]:
///
/// | Variant | Code |
/// |---|---|
/// | [`Db`](GraphError::Db), [`Events`](GraphError::Events) | the underlying error's own code |
/// | [`NotFound`](GraphError::NotFound) | `not_found` |
/// | [`Forbidden`](GraphError::Forbidden) | `forbidden` |
/// | [`InvalidState`](GraphError::InvalidState), [`ProtectedLink`](GraphError::ProtectedLink), [`MergeHasChildren`](GraphError::MergeHasChildren), [`UnmergeWindowClosed`](GraphError::UnmergeWindowClosed), [`UnmergeConflict`](GraphError::UnmergeConflict), [`Conflict`](GraphError::Conflict) | `conflict` |
/// | [`Invalid`](GraphError::Invalid) | `validation_failed` |
/// | [`NotOwner`](GraphError::NotOwner), [`NoActor`](GraphError::NoActor), [`UnknownPrefix`](GraphError::UnknownPrefix), [`UnknownNamespace`](GraphError::UnknownNamespace), [`MissingSequence`](GraphError::MissingSequence), [`Registry`](GraphError::Registry) | `internal` |
#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    /// A database failure.
    #[error(transparent)]
    Db(#[from] DbError),
    /// Writing an event to the outbox failed ([`OutboxSink`](crate::OutboxSink)).
    #[error(transparent)]
    Events(#[from] wrapt_events::EventsError),
    /// No such entity or link, or the viewer may not know it exists.
    #[error("not found")]
    NotFound,
    /// The viewer may not do this (for example list inactive links without being an admin).
    #[error("forbidden")]
    Forbidden,
    /// The entity is not in a state the operation accepts.
    #[error("invalid state: {0}")]
    InvalidState(String),
    /// The link changes only with the column or text it mirrors.
    #[error("protected link: {0}")]
    ProtectedLink(String),
    /// A merge loser still has child entities.
    #[error("entity {0} has child entities and cannot be merged")]
    MergeHasChildren(Uuid),
    /// An undo (`unmerge`) is past its window.
    #[error("the undo window of this merge has closed")]
    UnmergeWindowClosed,
    /// An undo (`unmerge`) cannot run in the entities' current state (the survivor was merged
    /// again, erased or purged, or the loser is not merged into it).
    #[error("cannot undo the merge: {0}")]
    UnmergeConflict(String),
    /// A key, alias or external key is already taken.
    #[error("conflict: {0}")]
    Conflict(String),
    /// The input is not acceptable (a bad title, a kind not allowed between two prefixes, ...).
    #[error("invalid input: {0}")]
    Invalid(String),
    /// The transaction's schema does not own what it tries to write.
    #[error("schema `{schema}` does not own {what}")]
    NotOwner {
        /// The transaction's schema.
        schema: String,
        /// What it tried to write, such as `prefix WG`.
        what: String,
    },
    /// The transaction has no actor, so `created_by` cannot be recorded.
    #[error("the transaction has no actor")]
    NoActor,
    /// A prefix that no module registered.
    #[error("unknown prefix {0}")]
    UnknownPrefix(String),
    /// A namespace that no module registered.
    #[error("unknown namespace {0}")]
    UnknownNamespace(String),
    /// The key sequence of a registered prefix does not exist.
    #[error("the key sequence of prefix {0} does not exist")]
    MissingSequence(Prefix),
    /// The registry in code and the database disagree (startup).
    #[error("registry: {0}")]
    Registry(String),
    /// The program that knows is not running now, such as a plugin that is being updated.
    #[error("away: {0}")]
    Away(String),
}

impl HasErrorCode for GraphError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Db(e) => e.error_code(),
            Self::Events(e) => e.error_code(),
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::InvalidState(_)
            | Self::ProtectedLink(_)
            | Self::MergeHasChildren(_)
            | Self::UnmergeWindowClosed
            | Self::UnmergeConflict(_)
            | Self::Conflict(_) => ErrorCode::Conflict,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::Away(_) => ErrorCode::ServiceUnavailable,
            Self::NotOwner { .. }
            | Self::NoActor
            | Self::UnknownPrefix(_)
            | Self::UnknownNamespace(_)
            | Self::MissingSequence(_)
            | Self::Registry(_) => ErrorCode::Internal,
        }
    }
}

impl From<sqlx::Error> for GraphError {
    /// The database functions (`wrapt-plugin-db`) tell what is wrong with a call by a code of
    /// their own.
    fn from(error: sqlx::Error) -> Self {
        let told = error.as_database_error();
        let message = || told.map_or_else(String::new, |e| e.message().into());
        match told.and_then(sqlx::error::DatabaseError::code).as_deref() {
            Some("WP404") => Self::NotFound,
            Some("WP409") => Self::InvalidState(message()),
            Some("WP422") => Self::Invalid(message()),
            _ => Self::Db(DbError::from_sqlx(error)),
        }
    }
}

/// Why a [`GraphRegistry`](crate::GraphRegistry) cannot be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// Two modules register the same prefix, namespace, link kind or schema.
    #[error("duplicate {what} `{name}`: registered by module `{first}` and by module `{second}`")]
    Duplicate {
        /// `prefix`, `namespace`, `link kind` or `schema`.
        what: &'static str,
        /// The duplicated name.
        name: String,
        /// The module that registered it first.
        first: String,
        /// The module that registered it again.
        second: String,
    },
    /// A `PrefixSpec.module` differs from its `ModuleGraph.module`.
    #[error("prefix {prefix} names module `{spec}` but is registered by module `{module}`")]
    ModuleMismatch {
        /// The prefix.
        prefix: String,
        /// The module in the spec.
        spec: String,
        /// The module of the `ModuleGraph`.
        module: String,
    },
    /// A name does not have the required shape.
    #[error("module `{module}`: invalid {what} `{name}`: expected {expected}")]
    BadName {
        /// The registering module.
        module: String,
        /// `child kind`, `namespace`, `link kind` or `entity type`.
        what: &'static str,
        /// The name.
        name: String,
        /// The required shape.
        expected: &'static str,
    },
    /// An allowed-prefix list names a prefix nobody registered.
    #[error("link kind `{kind}` of module `{module}` names unknown prefix `{prefix}` in {list}")]
    UnknownPrefix {
        /// The link kind.
        kind: String,
        /// The registering module.
        module: String,
        /// `allowed_from` or `allowed_to`.
        list: &'static str,
        /// The unknown prefix.
        prefix: String,
    },
    /// A route template lacks a placeholder it needs.
    #[error("module `{module}`: route `{route}` of {what} must contain {placeholders}")]
    BadRoute {
        /// The registering module.
        module: String,
        /// What the route belongs to, such as `prefix WG`.
        what: String,
        /// The route.
        route: String,
        /// The required placeholders.
        placeholders: &'static str,
    },
    /// A prefix lists the same child kind twice.
    #[error("prefix {prefix} of module `{module}` lists child kind `{kind}` twice")]
    DuplicateChild {
        /// The registering module.
        module: String,
        /// The prefix.
        prefix: String,
        /// The kind.
        kind: String,
    },
}

/// One problem found by [`Graph::check_database`](crate::Graph::check_database).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupProblem {
    /// A registered prefix has no key sequence.
    MissingSequence(Prefix),
    /// A registered module's role does not exist.
    RoleMissing(String),
    /// A role lacks `USAGE` on schema `graph`.
    MissingSchemaUsage {
        /// The role.
        role: String,
    },
    /// A role lacks a privilege that `grants.toml` lists for a table.
    MissingTablePrivilege {
        /// The role.
        role: String,
        /// The qualified table.
        table: String,
        /// The privilege.
        privilege: String,
    },
    /// A role lacks `USAGE` on the key sequence of a prefix it owns.
    MissingSequencePrivilege {
        /// The role.
        role: String,
        /// The qualified sequence.
        sequence: String,
        /// The prefix.
        prefix: Prefix,
    },
    /// `graph.prefix` records the prefix as another module's.
    PrefixOwnedByOther {
        /// The prefix.
        prefix: Prefix,
        /// The module that registers it in code.
        registered: String,
        /// The module recorded in the database.
        stored: String,
    },
    /// The database could not be asked.
    Database(String),
}

impl fmt::Display for StartupProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSequence(p) => write!(f, "prefix {p} has no key sequence"),
            Self::RoleMissing(role) => write!(f, "role {role} does not exist"),
            Self::MissingSchemaUsage { role } => {
                write!(f, "role {role} lacks USAGE on schema graph")
            }
            Self::MissingTablePrivilege {
                role,
                table,
                privilege,
            } => write!(f, "role {role} lacks {privilege} on {table}"),
            Self::MissingSequencePrivilege {
                role,
                sequence,
                prefix,
            } => write!(
                f,
                "role {role} lacks USAGE on {sequence} (the key sequence of prefix {prefix})"
            ),
            Self::PrefixOwnedByOther {
                prefix,
                registered,
                stored,
            } => write!(
                f,
                "prefix {prefix} is registered by module `{registered}` but graph.prefix records module `{stored}`"
            ),
            Self::Database(e) => write!(f, "database: {e}"),
        }
    }
}

/// The problems [`Graph::check_database`](crate::Graph::check_database) found, all at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupCheckError {
    /// What is wrong; never empty.
    pub problems: Vec<StartupProblem>,
}

impl fmt::Display for StartupCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the graph schema check found {} problem(s)",
            self.problems.len()
        )?;
        for p in &self.problems {
            write!(f, "\n  - {p}")?;
        }
        Ok(())
    }
}

impl std::error::Error for StartupCheckError {}

impl HasErrorCode for StartupCheckError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Internal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_follow_the_plan() {
        let cases: [(GraphError, ErrorCode); 15] = [
            (GraphError::NotFound, ErrorCode::NotFound),
            (GraphError::Forbidden, ErrorCode::Forbidden),
            (GraphError::InvalidState("x".into()), ErrorCode::Conflict),
            (GraphError::ProtectedLink("x".into()), ErrorCode::Conflict),
            (
                GraphError::MergeHasChildren(Uuid::nil()),
                ErrorCode::Conflict,
            ),
            (GraphError::UnmergeWindowClosed, ErrorCode::Conflict),
            (GraphError::UnmergeConflict("x".into()), ErrorCode::Conflict),
            (GraphError::Conflict("x".into()), ErrorCode::Conflict),
            (GraphError::Invalid("x".into()), ErrorCode::ValidationFailed),
            (
                GraphError::NotOwner {
                    schema: "a".into(),
                    what: "b".into(),
                },
                ErrorCode::Internal,
            ),
            (GraphError::NoActor, ErrorCode::Internal),
            (GraphError::UnknownPrefix("X".into()), ErrorCode::Internal),
            (
                GraphError::UnknownNamespace("x".into()),
                ErrorCode::Internal,
            ),
            (
                GraphError::MissingSequence(Prefix::new("T")),
                ErrorCode::Internal,
            ),
            (GraphError::Registry("x".into()), ErrorCode::Internal),
        ];
        for (err, code) in cases {
            assert_eq!(err.error_code(), code, "{err}");
        }
        assert_eq!(
            GraphError::Db(DbError::NotFound).error_code(),
            ErrorCode::NotFound
        );
    }

    #[test]
    fn the_startup_error_lists_every_problem() {
        let e = StartupCheckError {
            problems: vec![
                StartupProblem::MissingSequence(Prefix::new("WG")),
                StartupProblem::RoleMissing("wrapt_x".into()),
            ],
        };
        let text = e.to_string();
        assert!(text.contains("2 problem(s)"));
        assert!(text.contains("prefix WG has no key sequence"));
        assert!(text.contains("role wrapt_x does not exist"));
        assert_eq!(e.error_code(), ErrorCode::Internal);
    }
}

impl wrapt_db::Transient for GraphError {
    fn transient_sqlstate(&self) -> Option<&str> {
        match self {
            Self::Db(error) => wrapt_db::Transient::transient_sqlstate(error),
            Self::Events(error) => wrapt_db::Transient::transient_sqlstate(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod transient_tests {
    use wrapt_db::Transient;

    use super::*;

    fn wrapped(code: &str) -> GraphError {
        GraphError::Db(DbError::Internal {
            sqlstate: Some(code.to_owned()),
            error: sqlx::Error::RowNotFound,
        })
    }

    #[test]
    fn a_wrapped_serialization_failure_or_deadlock_is_transient() {
        assert_eq!(wrapped("40001").transient_sqlstate(), Some("40001"));
        assert_eq!(wrapped("40P01").transient_sqlstate(), Some("40P01"));
        let via_events = GraphError::Events(wrapt_events::EventsError::Db(DbError::Internal {
            sqlstate: Some("40001".to_owned()),
            error: sqlx::Error::RowNotFound,
        }));
        assert!(via_events.is_transient_conflict());
    }

    #[test]
    fn a_wrapped_unique_violation_and_other_errors_are_not() {
        assert!(!wrapped("23505").is_transient_conflict());
        assert!(!GraphError::NotFound.is_transient_conflict());
    }
}
