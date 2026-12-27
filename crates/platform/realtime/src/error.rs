//! Errors of the protocol layer.

use wrapt_core::refs::RefParseError;

/// Why a topic name was refused (the connection answers `error {code: "invalid_topic"}`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TopicError {
    /// The head is not an ADR-0005 topic head.
    #[error("unknown topic head `{0}`")]
    UnknownHead(String),
    /// The head is known but the rest is missing or malformed.
    #[error("malformed topic `{0}`")]
    Malformed(String),
    /// The reference in the topic does not parse.
    #[error("invalid reference in topic: {0}")]
    InvalidRef(#[from] RefParseError),
}

/// Why a [`RealtimeRegistry`](crate::registry::RealtimeRegistry) could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// Two collections share a name.
    #[error("collection `{name}` is registered twice (for prefixes `{first}` and `{second}`)")]
    DuplicateName {
        /// The shared name.
        name: String,
        /// The prefix (and child kind) of the first spec.
        first: String,
        /// The prefix (and child kind) of the second spec.
        second: String,
    },
    /// Two collections claim the same prefix (and child kind).
    #[error("the prefix `{prefix}` is claimed by collections `{first}` and `{second}`")]
    DuplicatePrefix {
        /// The prefix, with its child kind when there is one (`L/run`).
        prefix: String,
        /// The first collection.
        first: String,
        /// The second collection.
        second: String,
    },
    /// The name is not `[a-z][a-z0-9_-]{0,63}`.
    #[error("collection name `{0}` is not a lower-case identifier")]
    BadName(String),
    /// The collection's prefix is not registered in the graph registry.
    #[error(
        "collection `{collection}` names the prefix `{prefix}`, which no module registered in the graph"
    )]
    UnknownPrefix {
        /// The collection.
        collection: String,
        /// The prefix.
        prefix: String,
    },
    /// The collection's child kind is not a child kind of its prefix in the graph registry.
    #[error(
        "collection `{collection}` names the child kind `{kind}`, which the prefix `{prefix}` does not declare"
    )]
    UnknownChildKind {
        /// The collection.
        collection: String,
        /// The prefix.
        prefix: String,
        /// The child kind.
        kind: String,
    },
}

/// Why a hub operation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HubError {
    /// The connection is not (or no longer) registered.
    #[error("unknown connection")]
    UnknownConnection,
    /// A second active subscription with the same id (`duplicate_subscription`).
    #[error("duplicate subscription id")]
    DuplicateSubscription,
    /// More active subscriptions than the limit (`too_many_subscriptions`).
    #[error("too many subscriptions")]
    TooManySubscriptions,
    /// A topic kind this server does not serve (`presence:`, `unsupported`).
    #[error("unsupported topic kind")]
    Unsupported,
    /// The topic's ref has an anchor; events carry canonical refs only (`invalid_topic`).
    #[error("topic ref is not canonical")]
    NotCanonical,
    /// The user already holds the most connections one user may (`1008` after the upgrade).
    #[error("too many connections for this user")]
    TooManyConnections,
    /// The connection's outbound queue overflowed; it is being closed with 4008.
    #[error("outbound queue overflowed")]
    Overflow,
}

/// Why a [`Realtime`](crate::Realtime) could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BuildError {
    /// The configuration is inconsistent.
    #[error("invalid realtime configuration: {0}")]
    Config(#[from] crate::config::ConfigError),
    /// The collections do not fit the graph registry.
    #[error("invalid realtime collections: {0}")]
    Registry(#[from] RegistryError),
    /// A channel stream is registered twice or with a bad name.
    #[error("invalid realtime stream: {0}")]
    Stream(#[from] crate::streams::StreamRegistryError),
}
