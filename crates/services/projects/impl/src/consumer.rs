//! The consumer that keeps identity's principal cache fresh (ADR-0112: "the principal's project
//! cache is evicted by the member events"; module switches change the off pairs of everyone).

use std::sync::Arc;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_projects_api::events::{
    MEMBER_ADDED, MEMBER_REMOVED, MEMBER_ROLE_CHANGED, MODULE_DISABLED, MODULE_ENABLED,
};

use crate::cache::PrincipalCache;

/// The consumer's name.
pub const CONSUMER: &str = "projects.principal_cache";

struct Evict(Arc<dyn PrincipalCache>);

impl EventHandler for Evict {
    fn handle<'a>(
        &'a self,
        _cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if event.event_type.starts_with("projects.member.") {
                let user = event.payload["user_id"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .ok_or_else(|| HandlerError::permanent("member event without a user"))?;
                self.0.evict_user(UserId::from_uuid(user));
            } else {
                self.0.evict_all();
            }
            Ok(())
        })
    }
}

/// The eviction consumer: member events evict that user, module switches evict everyone.
#[must_use]
pub fn eviction_consumer(cache: Arc<dyn PrincipalCache>) -> ConsumerSpec {
    ConsumerSpec::new(
        CONSUMER,
        EventFilter::Types(vec![
            MEMBER_ADDED,
            MEMBER_REMOVED,
            MEMBER_ROLE_CHANGED,
            MODULE_ENABLED,
            MODULE_DISABLED,
        ]),
        Arc::new(Evict(cache)),
    )
}
