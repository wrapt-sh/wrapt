//! The web analytics adapter (DT5a, PRD-06): registers the module's schema, migrations,
//! settings, events and routes. The session rebuild job registers here.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use wrapt_analytics_api::{AnalyticsError, SessionRules, SessionRulesSource};
use wrapt_core::Ctx;
use wrapt_crm_api::{AccountRange, CompanyFact, CompanyRange, CrmError, SignalSource};
use wrapt_plugins_api::Optional;
use wrapt_projects_api::ModuleAdoption;
use wrapt_web::{WebDeps, WebPluginPurge};
use wrapt_web_api::CountrySource;

use wrapt_collect::enrich::geo::CountryTable;

use crate::collector::CollectorStatus;
use crate::plugin_gate::PluginGate;
use crate::{AppBuilder, Platform};

/// The module namespace of the Web Analytics plugin, as the plugin gate knows it.
const WEB: &str = wrapt_web_api::MODULE;

/// The session-rules source of the Analytics session jobs: Web's while the plugin is enabled,
/// the built-in defaults (channel rule set 1, no goals) otherwise, so session building in
/// Analytics keeps working with Web off (PL7).
struct GatedRules {
    web: Arc<dyn SessionRulesSource>,
    gate: PluginGate,
}

#[async_trait]
impl SessionRulesSource for GatedRules {
    async fn session_rules(&self, property_id: u16) -> Result<SessionRules, AnalyticsError> {
        if self.gate.module_enabled(WEB) {
            self.web.session_rules(property_id).await
        } else {
            Ok(SessionRules::default())
        }
    }
}

/// The session rules for the Analytics session jobs (see [`GatedRules`]).
pub fn session_rules_source(p: &Platform) -> Arc<dyn SessionRulesSource> {
    Arc::new(GatedRules {
        web: wrapt_web::session_rules_source(p.db.clone()),
        gate: p.plugin_gate.clone(),
    })
}

/// The CRM's Web signal source: the days of Web while the plugin is enabled, none otherwise (the
/// restatement and the back-fill skip it, logging once per call).
struct GatedSignals {
    web: Arc<dyn SignalSource>,
    gate: PluginGate,
}

#[async_trait]
impl SignalSource for GatedSignals {
    fn name(&self) -> &'static str {
        self.web.name()
    }

    async fn web_days(
        &self,
        cx: &Ctx,
        companies: &[CompanyRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        if !self.gate.module_enabled(WEB) {
            tracing::info!("Web Analytics is not enabled; its signal source is skipped");
            return Ok(Vec::new());
        }
        self.web.web_days(cx, companies).await
    }

    async fn product_usage(
        &self,
        cx: &Ctx,
        accounts: &[AccountRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        self.web.product_usage(cx, accounts).await
    }
}

/// `source` as the CRM sees it while Web may be off.
pub fn gated_signal_source(p: &Platform, source: Arc<dyn SignalSource>) -> Arc<dyn SignalSource> {
    Arc::new(GatedSignals {
        web: source,
        gate: p.plugin_gate.clone(),
    })
}

/// The session rebuild over Analytics (PL7): answers `Disabled` while the `analytics` plugin is
/// not enabled, so the rebuild job fails the request with the typed reason and writes nothing.
struct GatedRebuild {
    inner: Arc<dyn wrapt_analytics_api::SessionRebuild>,
    gate: PluginGate,
}

#[async_trait]
impl wrapt_analytics_api::SessionRebuild for GatedRebuild {
    async fn rebuild_day(
        &self,
        cx: &Ctx,
        property_id: u16,
        day: wrapt_core::Date,
    ) -> Result<wrapt_analytics_api::RebuiltDay, AnalyticsError> {
        if !self.gate.module_enabled(wrapt_analytics_api::MODULE) {
            return Err(AnalyticsError::Disabled);
        }
        self.inner.rebuild_day(cx, property_id, day).await
    }
}

/// The rollout gate's view of Web: complete, with no unscoped rows, while the plugin is not
/// enabled (it holds no rows then that the gate could wait for; Analytics reports its own
/// properties).
struct GatedAdoption {
    web: Arc<dyn ModuleAdoption>,
    gate: Arc<OnceLock<PluginGate>>,
}

impl GatedAdoption {
    fn off(&self) -> bool {
        self.gate.get().is_some_and(|g| !g.module_enabled(WEB))
    }
}

#[async_trait]
impl ModuleAdoption for GatedAdoption {
    fn module(&self) -> &str {
        self.web.module()
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        if self.off() {
            return Ok(true);
        }
        self.web.project_adopted().await
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        if self.off() {
            return Ok(0);
        }
        self.web.count_unscoped().await
    }
}

/// Wraps Web's adoption report; `gate` is filled by a job factory once the platform exists.
pub fn gated_adoption(
    web: Arc<dyn ModuleAdoption>,
    gate: Arc<OnceLock<PluginGate>>,
) -> Arc<dyn ModuleAdoption> {
    Arc::new(GatedAdoption { web, gate })
}

/// The CRM handles Web uses, optional (PL7): `None` while the CRM plugin is not enabled.
fn crm_handle<T: ?Sized>(p: &Platform, service: Arc<T>) -> Optional<T> {
    Optional::bound(
        wrapt_crm_api::MODULE,
        Arc::new(p.plugin_gate.clone()),
        service,
    )
}

/// Web's use of the Directory (release R2): the delegated writer of `web-analytics`, the
/// properties, which say to which project a product or a site belongs, and the persons Analytics
/// keeps.
struct DirectoryPeople(
    super::directory::creation::Creator,
    Arc<dyn wrapt_analytics_api::PropertyDirectory>,
    Arc<dyn wrapt_analytics_api::PersonDirectory>,
);

impl DirectoryPeople {
    async fn ensure(
        &self,
        cx: &Ctx,
        email: &str,
        name: Option<&str>,
        policy: wrapt_directory_api::CreationPolicy,
    ) -> Result<(), wrapt_web::PeopleError> {
        use wrapt_directory_api::{
            AssertionMethod, DirectoryError, EnsurePerson, OrganizationLink,
        };
        let project = self
            .0
            .project(cx)
            .await
            .map_err(|_| wrapt_web::PeopleError::Unavailable)?;
        self.0
            .ensure(
                cx,
                &EnsurePerson {
                    project,
                    email: email.to_owned(),
                    display_name: name.map(str::to_owned),
                    policy,
                    method: AssertionMethod::Form,
                    organization: OrganizationLink::ByDomain,
                },
            )
            .await
            .map(|_| ())
            .map_err(|e| match e {
                DirectoryError::Invalid(_) => wrapt_web::PeopleError::Invalid,
                _ => wrapt_web::PeopleError::Unavailable,
            })
    }
}

#[async_trait]
impl wrapt_web::VisitorPeople for DirectoryPeople {
    async fn serves(&self, cx: &Ctx) -> bool {
        self.0.serves(cx).await
    }

    async fn create_form_lead(
        &self,
        cx: &Ctx,
        email: &str,
        name: Option<&str>,
    ) -> Result<(), wrapt_web::PeopleError> {
        self.ensure(cx, email, name, wrapt_directory_api::CreationPolicy::Always)
            .await
    }

    async fn assert_source(&self, cx: &Ctx, email: &str) -> Result<(), wrapt_web::PeopleError> {
        self.ensure(cx, email, None, wrapt_directory_api::CreationPolicy::Never)
            .await
    }

    async fn source_on_since(
        &self,
        cx: &Ctx,
        source: wrapt_web::VisitorSource,
    ) -> Result<Option<wrapt_core::Timestamp>, wrapt_web::PeopleError> {
        self.0
            .source_on_since(cx, super::directory::sources::visitor_source(source))
            .await
            .map_err(|_| wrapt_web::PeopleError::Unavailable)
    }

    async fn create_from_source(
        &self,
        cx: &Ctx,
        visitor: &wrapt_web::SourceVisitor<'_>,
    ) -> Result<(), wrapt_web::PeopleError> {
        use wrapt_directory_api::{DirectoryError, SourceArrival};
        let unavailable = |_| wrapt_web::PeopleError::Unavailable;
        let properties = self
            .1
            .properties(cx)
            .await
            .map_err(|_| wrapt_web::PeopleError::Unavailable)?;
        // A product or site that is gone has no project, and nobody comes to it.
        let Some(home) = properties.iter().find(|p| p.namespace == visitor.namespace) else {
            return Ok(());
        };
        let project = self
            .0
            .source_project(cx, home.project_id)
            .await
            .map_err(unavailable)?;
        let request = super::directory::sources::visitor_request(
            visitor,
            project,
            SourceArrival::At(visitor.arrived),
        );
        self.0
            .ensure(cx, &request)
            .await
            .map(|_| ())
            .map_err(|e| match e {
                DirectoryError::Invalid(_) => wrapt_web::PeopleError::Invalid,
                _ => wrapt_web::PeopleError::Unavailable,
            })
    }

    async fn end_unkept_visitors(&self, cx: &Ctx) -> Result<u64, wrapt_web::PeopleError> {
        self.0
            .end_unkept(cx, |addresses| {
                Box::pin(async move {
                    let kept = self
                        .2
                        .kept_addresses(cx, &addresses)
                        .await
                        .map_err(|error| {
                            tracing::warn!(%error, "web: the kept identities are unavailable");
                            wrapt_directory_api::DirectoryError::Unavailable
                        })?;
                    Ok(kept.into_iter().map(|k| k.email).collect())
                })
            })
            .await
            .map_err(|_| wrapt_web::PeopleError::Unavailable)
    }
}

/// The web module's dependencies on a built platform (the tests build services from it).
#[must_use]
pub fn deps(p: &Platform) -> WebDeps {
    // The analytics service doubles as the in-process property directory (no admin check) and
    // the C3 query layer: every report number is read through `QueryService`.
    let analytics =
        Arc::new(super::analytics::gated(p).with_projects(Arc::new(p.projects.clone())));
    WebDeps {
        db: p.db.clone(),
        settings: p.settings.clone(),
        events: p.events.clone(),
        properties: analytics.clone(),
        query: analytics.clone(),
        catalog: analytics.clone(),
        catalog_reads: analytics.clone(),
        company_activity: analytics.clone(),
        persons: analytics.clone(),
        // Read-only: the directory needs neither the Inbox nor the proposal gate.
        companies: crm_handle(
            p,
            wrapt_crm::company_directory(super::crm::deps(p, &wrapt_crm::LateCrm::new())),
        ),
        // The CRM's signal feed never reaches the Inbox or the proposal gate.
        signal_feed: crm_handle(p, super::crm::signal_feed(p)),
        web_intake: crm_handle(
            p,
            wrapt_crm::web_intake(super::crm::deps(p, &wrapt_crm::LateCrm::new())),
        ),
        people: Arc::new(DirectoryPeople(
            super::directory::creation::Creator::new(p, "web-analytics", wrapt_web::SCHEMA),
            analytics.clone(),
            analytics.clone(),
        )),
        jobs: p.late_jobs.clone(),
        country_source: country_source(p),
    }
}

/// Whose table the collector of this server reads (ADR-0133 section 4).
fn country_source(p: &Platform) -> Arc<dyn Fn() -> CountrySource + Send + Sync> {
    let collector = p.collector.clone();
    Arc::new(move || match collector.get() {
        CollectorStatus::Ready {
            countries: Some(CountryTable::DbIp),
        } => CountrySource::DbIp,
        CollectorStatus::Ready {
            countries: Some(CountryTable::Other),
        } => CountrySource::Other,
        _ => CountrySource::None,
    })
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    build(app, late.web_tools.clone());
}

/// What Web Analytics adds to the shell: its Inbox type (the tracking anomaly, B7) and the
/// proposal gate `web.define_event` files through.
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    parts.inbox(
        wrapt_web_api::MODULE,
        wrapt_web::inbox_types(),
        wrapt_web::inbox_describers(),
    );
    let tools = late.web_tools.clone();
    parts.bind(move |_, shell| {
        tools.set_gate(shell.proposals());
    });
}

/// Registers the web module.
fn build(app: &mut AppBuilder, tools: wrapt_web::LateWebTools) {
    app.module(wrapt_web_api::MODULE, wrapt_web::SCHEMA)
        .migrations(wrapt_web::migrator_spec())
        .events(wrapt_web::module_events());
    for spec in wrapt_web::settings() {
        app.setting(spec);
    }
    // The session rebuild job (D7): the web module owns the request, analytics rewrites the days.
    app.job_kind_with(|p| {
        wrapt_web::rebuild_job(
            wrapt_web::RebuildDeps {
                db: p.db.clone(),
                settings: p.settings.clone(),
            },
            Arc::new(GatedRebuild {
                inner: wrapt_analytics::session_rebuilder(
                    super::analytics::deps(p),
                    session_rules_source(p),
                ),
                gate: p.plugin_gate.clone(),
            }),
        )
    });
    // Goal metrics (B4): a consumer of the goal events queues the sync job, which also runs
    // nightly. The consumer reaches the jobs registry through a slot the job factory fills.
    let jobs: wrapt_web::JobsSlot = Arc::default();
    app.consumer(wrapt_web::goal_metrics_consumer(jobs.clone()));
    // The same factory fills the cell of the `web` tools (B9); job factories run in every role.
    for tool in wrapt_web::mcp_tools(tools.clone()) {
        app.mcp_tool(tool);
    }
    app.job_kind_with(move |p| {
        let _ = jobs.set(p.late_jobs.clone());
        tools.set(wrapt_web::service(deps(p)));
        // The purge handler (PL7, ADR-0115): the platform's plugin purges call it for
        // `web-analytics`. Web has no search documents; the call keeps the contract uniform.
        let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        }));
        p.plugin_purges.register(Arc::new(
            WebPluginPurge::new(deps(p), search)
                .with_directory(super::directory::writes_of(p, "web-analytics")),
        ));
        // The purge fence is cleared when the plugin is enabled again; the gate opens after it.
        let for_enable = deps(p);
        // Keyed by the plugin id, not the module namespace.
        p.plugin_gate.on_enable(
            "web-analytics",
            Arc::new(move |started| {
                let deps = for_enable.clone();
                Box::pin(async move {
                    let cx = Ctx::system("web.enable", Arc::new(wrapt_core::time::SystemClock));
                    // Only a fence set before this enable began: a later purge keeps it.
                    wrapt_web::clear_purge_fence_before(&deps, &cx, started)
                        .await
                        .map_err(|e| e.to_string())
                })
            }),
        );
        wrapt_web::goal_metrics_job(deps(p), jobs.clone())
    });
    app.schedule(wrapt_web::goal_metrics_schedule());
    // Tracking health (B7): hourly, a goal or key event far below its weekday baseline raises
    // `web.tracking.anomaly_detected` and an Inbox item for the administrators.
    app.job_kind_with(|p| {
        wrapt_web::tracking_health_job(wrapt_web::TrackingDeps {
            web: deps(p),
            identity: p.identity.clone(),
        })
    });
    app.schedule(wrapt_web::tracking_health_schedule());
    // Company signals (DT5c D9, D10): the daily visits and the 15-minute buying signals emit
    // `web.company.*`; a consumer queues the job that hands each to the CRM's signal feed.
    app.job_kind_with(|p| wrapt_web::company_visits_job(deps(p)));
    app.schedule(wrapt_web::company_visits_schedule());
    app.job_kind_with(|p| wrapt_web::buying_signals_job(deps(p)));
    app.schedule(wrapt_web::buying_signals_schedule());
    // Retention of the bookkeeping tables (retention plan D1) and of what the creation sources
    // told the Directory; runs while the plugin is off.
    app.job_kind_with(|p| {
        wrapt_web::retention_logs::retention_job((*p.retention).clone(), deps(p).people)
    });
    app.schedule(wrapt_web::retention_logs::retention_schedule());
    let signal_jobs: wrapt_web::JobsSlot = Arc::default();
    app.consumer(wrapt_web::company_signals_consumer(signal_jobs.clone()));
    app.job_kind_with(move |p| {
        let _ = signal_jobs.set(p.late_jobs.clone());
        wrapt_web::company_signals_job(deps(p))
    });
    // Identification hand-off (DT5c D9, D11): every minute the new identification records become
    // `web.visitor.identified`; a consumer queues the job that gives each visitor to the CRM.
    app.job_kind_with(|p| wrapt_web::identification_handoff_job(deps(p)));
    app.schedule(wrapt_web::identification_handoff_schedule());
    let intake_jobs: wrapt_web::JobsSlot = Arc::default();
    app.consumer(wrapt_web::crm_intake_consumer(intake_jobs.clone()));
    app.job_kind_with(move |p| {
        let _ = intake_jobs.set(p.late_jobs.clone());
        wrapt_web::crm_intake_job(deps(p))
    });
    app.routes_with(|p| wrapt_web::routes(deps(p)));
}
