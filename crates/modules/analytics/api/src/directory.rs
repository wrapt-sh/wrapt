//! The in-process property read for other modules (plan DT5 D1, D8).

use async_trait::async_trait;
use wrapt_core::Ctx;

use crate::{AnalyticsError, Property};

/// Reads properties for another module (the `web` module's member-readable summaries).
///
/// Unlike the admin routes of the analytics service, this read does **not** apply the analytics
/// administrator check: the calling module authorizes its own callers and decides which fields
/// it passes on (never write keys or internal networks). It still applies the `analytics.enabled`
/// gate, and an unknown slug is `NotFound`.
#[wrapt_core::contract]
#[async_trait]
pub trait PropertyDirectory: Send + Sync {
    /// One property by slug.
    ///
    /// # Errors
    /// Disabled, not found or a store failure.
    async fn property(&self, cx: &Ctx, slug: &str) -> Result<Property, AnalyticsError>;

    /// One property by slug for a change (ADR-0112 decision 13): as [`property`](Self::property),
    /// and the caller must also be allowed to write in the property's project (not a member or
    /// the module off is `NotFound`; an archived project is [`AnalyticsError::ProjectArchived`]).
    /// The default is the plain read, for implementors that know no projects.
    ///
    /// # Errors
    /// As [`property`](Self::property), plus the project refusals above.
    async fn property_for_write(&self, cx: &Ctx, slug: &str) -> Result<Property, AnalyticsError> {
        self.property(cx, slug).await
    }

    /// Every property, ordered by slug.
    ///
    /// # Errors
    /// Disabled or a store failure.
    async fn properties(&self, cx: &Ctx) -> Result<Vec<Property>, AnalyticsError>;
}
