//! [`PropertyDirectory`] over the analytics service (plan DT5 D1): the in-process read other
//! modules use. No analytics admin check; the `analytics.enabled` gate still applies. With
//! isolation on, a property of a project the caller does not reach (or where Web is off) is not
//! found and the list leaves it out (ADR-0112); a change also needs `Write` in its project. That
//! holds for apps too: what is read through here are Web's reports.

use async_trait::async_trait;
use wrapt_analytics_api::{AnalyticsError, Property, PropertyDirectory};
use wrapt_authz::Action;
use wrapt_core::Ctx;

use crate::project::WEB;
use crate::service::{Service, load, load_filtered};

#[async_trait]
impl PropertyDirectory for Service {
    async fn property(&self, cx: &Ctx, slug: &str) -> Result<Property, AnalyticsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        let mut property = load(&mut tx, slug).await?;
        self.check_visible(cx, &property)?;
        self.attach_projects(cx, std::slice::from_mut(&mut property))
            .await?;
        Ok(property)
    }

    async fn property_for_write(&self, cx: &Ctx, slug: &str) -> Result<Property, AnalyticsError> {
        let property = self.property(cx, slug).await?;
        self.authorize_in_project(cx, WEB, Action::Write, property.project_id)
            .await?;
        Ok(property)
    }

    async fn properties(&self, cx: &Ctx) -> Result<Vec<Property>, AnalyticsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        let term = Self::read_term(cx, WEB);
        let mut items = load_filtered(&mut tx, term.clause("project_id", 1), [term.ids()]).await?;
        self.attach_projects(cx, &mut items).await?;
        Ok(items)
    }
}
