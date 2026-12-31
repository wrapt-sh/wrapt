//! What the plugin asks Wrapt.

use serde::Serialize;
use serde::de::DeserializeOwned;
use wrapt_core::id::CorrelationId;
use wrapt_core::{Actor, Ctx};
use wrapt_plugin_link::wire::{CORE, ResolveActor, ResolvedActor};
use wrapt_plugin_link::{Call, Link, LinkError, caller};

/// The client for Wrapt. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Core {
    link: Link,
    plugin: String,
}

/// Why a piece of work may not act for its actor.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActorError {
    /// Never again: the grant was revoked or the person is no longer active.
    #[error("{message}")]
    Refused {
        /// `grant_revoked` or `actor_inactive`.
        code: String,
        /// Why.
        message: String,
    },
    /// Not now.
    #[error(transparent)]
    Link(#[from] LinkError),
}

impl Core {
    pub(crate) fn new(link: Link, plugin: String) -> Self {
        Self { link, plugin }
    }

    /// Asks `path` below `/_core/v0`, for the caller in `sealed`.
    ///
    /// # Errors
    /// Wrapt cannot be reached or refuses.
    pub async fn ask<O: DeserializeOwned>(
        &self,
        path: &str,
        sealed: Option<&str>,
        input: &impl Serialize,
    ) -> Result<O, LinkError> {
        let target = format!("{CORE}/{path}");
        self.link
            .json(Call::post(&target, input).caller(sealed))
            .await
    }

    /// What `actor` may do at this moment. Work without a request asks before every attempt, so a
    /// revoked grant or a person who left stops it.
    ///
    /// # Errors
    /// The actor may not act any more, or Wrapt cannot be reached.
    pub async fn resolve(
        &self,
        actor: &Actor,
        correlation_id: Option<CorrelationId>,
    ) -> Result<Ctx, ActorError> {
        let input = ResolveActor {
            actor: actor.clone(),
            correlation_id,
        };
        match self.ask("actor/resolve", None, &input).await? {
            ResolvedActor::Active(sealed) => {
                let clock = self.link.clock().clone();
                caller::read(&sealed, &self.plugin, clock.now())
                    .and_then(|c| c.ctx(clock))
                    .map_err(|e| LinkError::Unreadable(e.to_string()).into())
            }
            ResolvedActor::Refused { code, message } => Err(ActorError::Refused { code, message }),
        }
    }
}
