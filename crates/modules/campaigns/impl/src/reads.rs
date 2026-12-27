//! C18: the Campaigns read contract, delegating to the service so the access rules are the REST
//! rules (restricted campaigns are invisible, names of people need `dc:crm.pii`).

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_campaigns_api::{
    Campaign, CampaignSummary, CampaignsError, CampaignsReads, Headline, Touch,
};
use wrapt_core::Ctx;

use crate::CampaignsDeps;
use crate::repo::TouchOf;
use crate::service::Service;

pub(crate) struct Reads(Service);

impl Reads {
    pub(crate) fn of(service: Service) -> Self {
        Self(service)
    }
}

#[async_trait]
impl CampaignsReads for Reads {
    async fn campaign(&self, cx: &Ctx, key: &str) -> Result<Campaign, CampaignsError> {
        Ok(self.0.get_in(cx, key).await?)
    }

    async fn headline(&self, cx: &Ctx, key: &str) -> Result<Headline, CampaignsError> {
        Ok(self.0.headline_in(cx, key).await?)
    }

    async fn touches_for_person(
        &self,
        cx: &Ctx,
        person_key: &str,
    ) -> Result<Vec<Touch>, CampaignsError> {
        Ok(self.0.touches_in(cx, TouchOf::Person(person_key)).await?)
    }

    async fn touches_for_company(
        &self,
        cx: &Ctx,
        company_key: &str,
    ) -> Result<Vec<Touch>, CampaignsError> {
        Ok(self.0.touches_in(cx, TouchOf::Company(company_key)).await?)
    }

    async fn list_active(&self, cx: &Ctx) -> Result<Vec<CampaignSummary>, CampaignsError> {
        Ok(self.0.list_active_in(cx).await?)
    }
    async fn measurement(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<wrapt_campaigns_api::Measurement, CampaignsError> {
        wrapt_campaigns_api::CampaignsService::measurement(&self.0, cx, key).await
    }

    async fn pacing(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<wrapt_campaigns_api::Pacing>, CampaignsError> {
        wrapt_campaigns_api::CampaignsService::pacing(&self.0, cx, key).await
    }

    async fn funnel(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<wrapt_campaigns_api::Funnel, CampaignsError> {
        wrapt_campaigns_api::CampaignsService::funnel(&self.0, cx, key).await
    }

    async fn leads(
        &self,
        cx: &Ctx,
        key: &str,
        query: wrapt_campaigns_api::LeadsQuery,
    ) -> Result<wrapt_core::page::Page<wrapt_campaigns_api::Lead>, CampaignsError> {
        wrapt_campaigns_api::CampaignsService::leads(&self.0, cx, key, query).await
    }
}

/// The C18 reads over the module's dependencies.
#[must_use]
pub fn campaigns_reads(deps: CampaignsDeps) -> Arc<dyn CampaignsReads> {
    Arc::new(Reads(Service::new(deps)))
}
