//! The web service: the kill switch, authorization and the shared helpers; the goal, virtual
//! event, channel rule and summary methods live in their own files.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, CatalogReads, CatalogService, CompanyActivity, PersonDirectory,
    PropertyDirectory, QueryService,
};
use wrapt_authz::{Action, AuthzError, Resource, Visibility, require};
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_crm_api::{CompanyDirectory, SignalFeed, WebIntake};
use wrapt_db::{Db, Tx};
use wrapt_events::Events;
use wrapt_plugins_api::Optional;
use wrapt_settings::Settings;
use wrapt_web_api::{WebError, WebService};

use crate::{ENABLED, SCHEMA};

/// The handles the web service needs.
#[derive(Clone)]
pub struct WebDeps {
    /// The application pool.
    pub db: Db,
    /// The runtime settings (`web.enabled`).
    pub settings: Settings,
    /// The events handle (goal events are written in the changing transaction).
    pub events: Events,
    /// The in-process property read of the analytics module.
    pub properties: Arc<dyn PropertyDirectory>,
    /// The C3 query layer: every report number is read through it, with the caller's `Ctx`.
    pub query: Arc<dyn QueryService>,
    /// The C3 metric catalog: `web.goal_metrics_sync` creates and versions the goal metrics
    /// through it as the module's system principal.
    pub catalog: Arc<dyn CatalogService>,
    /// Seen events and metric usages of the analytics catalog (the Events tab).
    pub catalog_reads: Arc<dyn CatalogReads>,
    /// Company activity and journeys of the analytics module (DT5c D6); only this module calls it.
    pub company_activity: Arc<dyn CompanyActivity>,
    /// Persons of the identity graph (needs `dc:analytics.pii`).
    pub persons: Arc<dyn PersonDirectory>,
    /// The CRM's company directory: every CRM company this module shows passes it as the caller.
    /// Optional (PL7): `None` from [`Optional::get`] while the CRM plugin is not enabled.
    pub companies: Optional<dyn CompanyDirectory>,
    /// The CRM's signal feed (C5): `web.company_signals` applies company facts through it.
    /// Optional (PL7): the CRM plugin.
    pub signal_feed: Optional<dyn SignalFeed>,
    /// The CRM's intake of identified visitors: `web.crm_intake` calls it (D7, D9).
    /// Optional (PL7): the CRM plugin.
    pub web_intake: Optional<dyn WebIntake>,
    /// The Directory as Web uses it (release R2, ADR-0126 section 5): a form creates its person
    /// through it while the CRM is off, and Web asserts its source on the people the CRM names.
    pub people: Arc<dyn crate::VisitorPeople>,
    /// The jobs registry, bound after composition; a rebuild request enqueues its job through it.
    pub jobs: wrapt_jobs::LateJobs,
    /// Whose data the countries of visits come from: known once the server receives visits.
    pub country_source: Arc<dyn Fn() -> wrapt_web_api::CountrySource + Send + Sync>,
}

/// The web service.
#[derive(Clone)]
pub struct Service {
    pub(crate) deps: WebDeps,
}

/// The service over the platform handles.
#[must_use]
pub fn service(deps: WebDeps) -> Service {
    Service { deps }
}

pub(crate) fn unavailable(error: impl std::fmt::Display) -> WebError {
    tracing::error!(error = %error, "web store error");
    WebError::Internal
}

/// A property resolved through the directory: its numeric id and slug.
#[derive(Debug, Clone)]
pub(crate) struct Prop {
    pub(crate) id: i16,
    pub(crate) slug: String,
    /// The IANA reporting time zone.
    pub(crate) timezone: String,
    /// The identity namespace (signups are counted in it).
    pub(crate) namespace: String,
    /// The property's project (ADR-0112); `None` for a row with no project yet.
    pub(crate) project: Option<Uuid>,
}

impl Service {
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), WebError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(WebError::Disabled)
        }
    }

    /// The kill switch, then the caller's right to `action` on the (organisation-wide) web
    /// resources. A caller that cannot read gets `NotFound`; an agent principal cannot write
    /// (DT5a) and gets `AgentWriteUnavailable`.
    pub(crate) fn gate(&self, cx: &Ctx, action: Action) -> Result<(), WebError> {
        self.gate_as(cx, action, false)
    }

    /// [`Self::gate`], optionally letting an agent principal write: only `web.define_goal` does,
    /// after its own policy decision (ADR-0090 "Comments under policy"); REST keeps refusing.
    pub(crate) fn gate_as(
        &self,
        cx: &Ctx,
        action: Action,
        agent_may_write: bool,
    ) -> Result<(), WebError> {
        self.enabled(cx)?;
        let p = cx.principal();
        let resource = Resource {
            id: Uuid::nil(),
            module: wrapt_web_api::MODULE,
            visibility: Visibility::Org,
            acl_principals: &[],
            data_class: None,
        };
        require(p, Action::Read, &resource).map_err(denied)?;
        if action == Action::Read {
            return Ok(());
        }
        if !agent_may_write
            && !p.is_system()
            && (p.agent.is_some() || p.kind == PrincipalKind::Agent || p.plugin_id.is_some())
        {
            return Err(WebError::AgentWriteUnavailable);
        }
        require(p, action, &resource).map_err(denied)
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, WebError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// [`Self::begin`] for a write: reads the purge fence `FOR SHARE` and refuses (`Disabled`)
    /// while a plugin purge has set it.
    pub(crate) async fn begin_write(&self, cx: &Ctx) -> Result<Tx, WebError> {
        let mut tx = self.begin(cx).await?;
        crate::fence::ensure_open(&mut tx).await?;
        Ok(tx)
    }

    /// Resolves a property slug through the analytics directory.
    pub(crate) async fn property(&self, cx: &Ctx, slug: &str) -> Result<Prop, WebError> {
        let p = self
            .deps
            .properties
            .property(cx, slug)
            .await
            .map_err(directory_error)?;
        Ok(Prop {
            id: i16::try_from(p.id).map_err(unavailable)?,
            slug: p.slug,
            timezone: p.timezone,
            namespace: p.namespace,
            project: p.project_id,
        })
    }

    /// [`Self::property`] for a change (ADR-0112 decision 13): the caller must also be allowed
    /// to write in the property's project (a project they do not reach or where Web is off is
    /// `NotFound`, an archived one `ProjectArchived`); denied requests change nothing.
    pub(crate) async fn property_w(&self, cx: &Ctx, slug: &str) -> Result<Prop, WebError> {
        let p = self
            .deps
            .properties
            .property_for_write(cx, slug)
            .await
            .map_err(directory_error)?;
        Ok(Prop {
            id: i16::try_from(p.id).map_err(unavailable)?,
            slug: p.slug,
            timezone: p.timezone,
            namespace: p.namespace,
            project: p.project_id,
        })
    }
}

fn denied(error: AuthzError) -> WebError {
    match error {
        AuthzError::NotFound => WebError::NotFound,
        AuthzError::Forbidden(_) => WebError::Forbidden,
        other => unavailable(other),
    }
}

pub(crate) fn directory_error(error: AnalyticsError) -> WebError {
    match error {
        AnalyticsError::NotFound => WebError::NotFound,
        AnalyticsError::Disabled => WebError::AnalyticsUnavailable,
        AnalyticsError::ProjectArchived => WebError::ProjectArchived,
        AnalyticsError::Forbidden => WebError::Forbidden,
        other => unavailable(other),
    }
}

/// Maps a unique violation to a conflict naming the rule; anything else is a store failure.
pub(crate) fn write_error(error: sqlx::Error) -> WebError {
    if let sqlx::Error::Database(db) = &error
        && db.code().as_deref() == Some("23505")
    {
        return WebError::Conflict("slug_in_use".to_owned());
    }
    unavailable(error)
}

/// Checks the caller's `If-Match` against the locked row's version.
pub(crate) fn check_version(expected: Option<Version>, current: Version) -> Result<(), WebError> {
    match expected {
        Some(e) if e != current => Err(WebError::PreconditionFailed { current }),
        _ => Ok(()),
    }
}

pub(crate) fn invalid(errors: Vec<FieldError>) -> WebError {
    WebError::Validation(errors)
}

pub(crate) fn invalid_at(pointer: &str, code: &str, message: &str) -> WebError {
    WebError::Validation(vec![FieldError::new(pointer, code, message)])
}

#[async_trait]
impl WebService for Service {
    async fn ensure_enabled(&self, cx: &Ctx) -> Result<(), WebError> {
        self.enabled(cx)
    }
}
