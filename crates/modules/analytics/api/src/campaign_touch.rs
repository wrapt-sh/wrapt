//! The membership read behind a campaign's lead list (plan CM3a decision 2, ADR-0105): the
//! consented persons who converted on a goal and had a touch of one campaign in the lookback
//! window, with the touches and the models that credit the campaign. It uses the conversion
//! compile of the C3 `attribution` kind, so the list and the aggregate count the same persons.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::{AnalyticsError, Filter, TimeRange};

/// The goal conversion: a pinned catalog metric (`unique`, person unit) with optional further
/// filters on its events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalConversion {
    /// `MET-n`.
    pub metric_key: String,
    /// The pinned version.
    pub metric_version: u32,
    /// Further filters on the conversion events.
    #[serde(default)]
    pub filters: Vec<Filter>,
}

/// One converting person with the touches of the campaign.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchedPerson {
    /// The canonical person id.
    pub person_id: Uuid,
    /// The CRM person key (`P-n`); `None` when the CRM holds no person with the email.
    pub crm_person_key: Option<String>,
    /// The person's first conversion in the range.
    pub converted_at: Timestamp,
    /// The earliest in-window session of the campaign.
    pub first_touch_at: Timestamp,
    /// The latest in-window session of the campaign.
    pub last_touch_at: Timestamp,
    /// How many in-window sessions belong to the campaign.
    pub touch_count: u64,
    /// The campaign has the first in-window session (the `first` model credits it).
    pub sourced: bool,
    /// The campaign has any in-window session (the `influenced` model credits it; always true
    /// in an answer).
    pub influenced: bool,
    /// The campaign has the latest non-direct in-window session (the `last_non_direct` model).
    pub last_non_direct: bool,
}

/// Reads the persons a campaign touched.
///
/// Needs `dc:analytics.pii` or the system principal (else [`AnalyticsError::Forbidden`]); the
/// `analytics.enabled` gate applies. Only consented persons are listed.
#[wrapt_core::contract]
#[async_trait]
pub trait CampaignTouchReader: Send + Sync {
    /// The persons who converted on `goal` in `range` and had a touch with the UTM campaign
    /// `slug` (case-insensitive) within `lookback_days` before the conversion (1 to 180).
    ///
    /// # Errors
    /// Disabled, forbidden, an unsupported metric shape, an invalid request or a store failure.
    async fn persons_touched(
        &self,
        cx: &Ctx,
        goal: GoalConversion,
        slug: &str,
        range: TimeRange,
        lookback_days: u32,
    ) -> Result<Vec<TouchedPerson>, AnalyticsError>;
}
