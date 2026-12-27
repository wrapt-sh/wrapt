//! The swappable delivery state of a [`crate::Mail`]: settings, sender and transport.
//!
//! A [`MailState`] is immutable. A reconfiguration installs a new `Arc<MailState>`; a handler
//! that cloned the previous one finishes with it. Each state carries the generation of the
//! candidate that produced it, so an older candidate can never replace a newer one.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_mail_api::Mailbox;

use crate::{MailConfig, Transport};

/// Generation of a configuration that came from the server configuration file and enables mail.
/// No candidate can be lower, so such a state is never replaced.
pub const FILE_GENERATION: u64 = u64::MAX;

/// How long a fetched answer of a [`ConfigSource`] stays fresh.
pub const REFRESH_TTL_SECS: i64 = 5;

/// One consistent view of the delivery settings. Cloned out of the service with
/// [`crate::Mail::snapshot`].
pub struct MailState {
    config: MailConfig,
    from: Option<Mailbox>,
    transport: Option<Arc<dyn Transport>>,
    generation: u64,
}

impl MailState {
    pub(crate) fn new(
        config: MailConfig,
        from: Option<Mailbox>,
        transport: Option<Arc<dyn Transport>>,
        generation: u64,
    ) -> Self {
        Self {
            config,
            from,
            transport,
            generation,
        }
    }

    /// The settings of this state.
    #[must_use]
    pub const fn config(&self) -> &MailConfig {
        &self.config
    }

    /// Whether this state delivers mail.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.config.is_enabled()
    }

    /// The generation of the candidate that produced this state.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) const fn from(&self) -> Option<&Mailbox> {
        self.from.as_ref()
    }

    pub(crate) const fn transport(&self) -> Option<&Arc<dyn Transport>> {
        self.transport.as_ref()
    }
}

/// A configuration with its ordering generation (the setting's version for stored settings).
pub struct Candidate {
    /// Higher replaces lower; equal generations are the same configuration.
    pub generation: u64,
    /// The settings to install.
    pub config: MailConfig,
}

/// The result of an accepted-or-ignored reconfiguration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconfigured {
    /// The candidate is now the state.
    Installed,
    /// The candidate's generation is lower than the installed one; nothing changed.
    Stale,
}

/// Where a process learns the effective configuration (the app reads its settings).
pub trait ConfigSource: Send + Sync {
    /// The current candidate, or `None` when the source has nothing to say (state stays).
    fn fetch(&self) -> BoxFuture<'_, Result<Option<Candidate>, SourceError>>;
}

/// A source could not answer. Carries no detail, so nothing sensitive can leak through it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the mail configuration source is unavailable")]
pub struct SourceError;
