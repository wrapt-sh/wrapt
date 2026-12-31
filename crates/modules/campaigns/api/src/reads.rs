//! The read contract other modules use (C18, plan section 4): the same access rules as REST, so a
//! restricted campaign is invisible to a caller who cannot read it, whichever door they use.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::{Ctx, Timestamp};

use wrapt_core::page::Page;

use crate::{
    Basis, Campaign, CampaignStatus, CampaignType, CampaignsError, Funnel, Headline, Lead,
    LeadsQuery, Measurement, Pacing, UserRef,
};

/// One campaign that touched a person or a company.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Touch {
    /// The campaign key, `MC-n`.
    pub campaign_key: String,
    /// The campaign name.
    pub campaign_name: String,
    /// Why people are linked to it, each basis once, in a stable order.
    pub bases: Vec<Basis>,
    /// How many distinct people are linked through it (a count, available to everyone).
    pub leads: i64,
    /// The linked people's keys, `P-n`. Identifying people needs `dc:crm.pii`: empty without it,
    /// while `leads`, the campaign key and its name are not personal data.
    pub people: Vec<String>,
    /// The latest recorded touch.
    pub last_touch_at: Option<Timestamp>,
}

/// A campaign in a list of the running ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignSummary {
    /// The key, `MC-n`.
    pub key: String,
    /// The name.
    pub name: String,
    /// The slug used in UTM.
    pub slug: String,
    /// The kind.
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub campaign_type: CampaignType,
    /// `live` or `paused`.
    pub status: CampaignStatus,
    /// The owner.
    pub owner: UserRef,
    /// The start date.
    pub start: Option<wrapt_core::Date>,
    /// The end date.
    pub end: Option<wrapt_core::Date>,
}

/// What other modules read from Campaigns (CRM, Analytics, Tasks, agents). Every method takes the
/// caller's context and applies the same access rules as the REST API: a campaign the caller
/// cannot read is `NotFound` for single reads and absent from lists and touches. Every call can
/// also return `Disabled` (kill switch) or `Unavailable`.
#[wrapt_core::contract]
#[async_trait]
pub trait CampaignsReads: Send + Sync {
    /// One campaign by key or id.
    ///
    /// # Errors
    /// `NotFound`.
    async fn campaign(&self, cx: &Ctx, key: &str) -> Result<Campaign, CampaignsError>;

    /// The campaign's headline: goal and target, spend per currency, linked leads and the cost per
    /// lead, which is empty without spend, with several currencies, or without leads.
    ///
    /// # Errors
    /// `NotFound`.
    async fn headline(&self, cx: &Ctx, key: &str) -> Result<Headline, CampaignsError>;

    /// The readable campaigns linked to a person, newest touch first.
    ///
    /// # Errors
    /// `Invalid` for a key that is not `P-n`.
    async fn touches_for_person(
        &self,
        cx: &Ctx,
        person_key: &str,
    ) -> Result<Vec<Touch>, CampaignsError>;

    /// The readable campaigns linked to people of a company, newest touch first.
    ///
    /// # Errors
    /// `Invalid` for a key that is not `C-n`.
    async fn touches_for_company(
        &self,
        cx: &Ctx,
        company_key: &str,
    ) -> Result<Vec<Touch>, CampaignsError>;

    /// The readable campaigns that are live or paused, by name.
    ///
    /// # Errors
    /// None beyond the common ones.
    async fn list_active(&self, cx: &Ctx) -> Result<Vec<CampaignSummary>, CampaignsError>;

    /// Goal progress, pacing, views and coverage of a campaign.
    ///
    /// # Errors
    /// `NotFound`.
    async fn measurement(&self, cx: &Ctx, key: &str) -> Result<Measurement, CampaignsError>;

    /// Pacing of the goal.
    ///
    /// # Errors
    /// `NotFound`.
    async fn pacing(&self, cx: &Ctx, key: &str) -> Result<Option<Pacing>, CampaignsError>;

    /// The funnel with cost per stage.
    ///
    /// # Errors
    /// `NotFound`.
    async fn funnel(&self, cx: &Ctx, key: &str) -> Result<Funnel, CampaignsError>;

    /// The lead list; names need `dc:crm.pii`.
    ///
    /// # Errors
    /// `NotFound`, `Invalid`.
    async fn leads(
        &self,
        cx: &Ctx,
        key: &str,
        query: LeadsQuery,
    ) -> Result<Page<Lead>, CampaignsError>;
}
