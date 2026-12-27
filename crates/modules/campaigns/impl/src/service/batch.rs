//! The batch and audited entry points the agent write tools use (plan group C): up to 20 links or
//! tasks per call, and a spend proposal. Each audits like the trait methods do.

use wrapt_campaigns_api::{
    CampaignPlan, CampaignTaskCreated, CampaignsError, NewCampaignTask, NewLinkResult, NewSpend,
    NewTrackedLink, ProposalRef,
};
use wrapt_core::Ctx;

use super::Service;
use super::gate::AuditOutcome;
use super::request::Request;

impl Service {
    /// Links created in one transaction; audited as `add_link`.
    pub(crate) async fn add_links(
        &self,
        cx: &Ctx,
        key: &str,
        links: Vec<NewTrackedLink>,
    ) -> Result<Vec<NewLinkResult>, CampaignsError> {
        let r = self
            .add_links_in(cx, key, links)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "add_link", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    /// Tasks created through Tasks with keys derived from the request, so a retry after a failure
    /// in the middle creates each task once; audited once as `add_task`.
    pub(crate) async fn add_tasks(
        &self,
        cx: &Ctx,
        key: &str,
        tasks: Vec<NewCampaignTask>,
        request: &Request,
    ) -> Result<Vec<CampaignTaskCreated>, CampaignsError> {
        let mut created = Vec::new();
        let mut r = Ok(());
        for (n, task) in tasks.into_iter().enumerate() {
            match self
                .add_task_keyed(cx, key, task, Some(request.item_key(n)))
                .await
            {
                Ok(c) => created.push(c),
                Err(e) => {
                    r = Err(CampaignsError::from(e));
                    break;
                }
            }
        }
        self.audit_agent(cx, "add_task", Some(key), AuditOutcome::plain(&r))
            .await;
        r.map(|()| created)
    }

    /// An agent's spend entry as a proposal; audited as `add_spend`.
    pub(crate) async fn propose_spend_audited(
        &self,
        cx: &Ctx,
        key: &str,
        entry: &NewSpend,
    ) -> Result<ProposalRef, CampaignsError> {
        let r = self
            .propose_spend(cx, key, entry)
            .await
            .map_err(CampaignsError::from);
        let outcome = match &r {
            Ok(p) => AuditOutcome::Proposed(&p.key),
            Err(CampaignsError::Forbidden | CampaignsError::AgentUnsupported) => {
                AuditOutcome::Refused
            }
            Err(_) => AuditOutcome::Ignore,
        };
        self.audit_agent(cx, "add_spend", Some(key), outcome).await;
        r
    }
}

impl Service {
    /// An agent's campaign plan as a proposal; audited as `create_plan`.
    pub(crate) async fn propose_plan_audited(
        &self,
        cx: &Ctx,
        plan: &CampaignPlan,
    ) -> Result<ProposalRef, CampaignsError> {
        let mut plan = plan.clone();
        if plan.owner.is_none() {
            plan.owner = Some(wrapt_core::id::UserId::from_uuid(
                cx.actor().user_id().as_uuid(),
            ));
        }
        let r = self
            .propose_plan(cx, &plan)
            .await
            .map_err(CampaignsError::from);
        let outcome = match &r {
            Ok(p) => AuditOutcome::Proposed(&p.key),
            Err(CampaignsError::Forbidden | CampaignsError::AgentUnsupported) => {
                AuditOutcome::Refused
            }
            Err(_) => AuditOutcome::Ignore,
        };
        self.audit_agent(cx, "create_plan", None, outcome).await;
        r
    }
}
