//! The root-owned Campaigns adapter (module author guide §1). Groups B1 and B2 register the
//! module, its migrations, graph prefix and link kinds, events, settings, registry source and the
//! two jobs; routes, the consumer, search, privacy and the proposal handlers follow with the
//! later groups.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use wrapt_ab_api::{AbError, AbService, AlertKind, MetricRole, ResultSnapshot};
use wrapt_analytics_api::{AnalyticsError, CatalogService};
use wrapt_campaigns::ports::{
    AttachedPage, EmailLookup, EmailMatch, EnsurePartnerPerson, ExperimentInfo, Experiments,
    FeedbackNotes, FeedbackPage, KeyDirectory, MetricCatalog, MetricInfo, NoTraffic, PartnerPeople,
    PeopleError, PersonBrief, PersonByEmail, PersonInfo, PortError, RandomCodes, ResultsFacts,
    SnapshotFacts, TreatmentFacts,
};
use wrapt_campaigns::{CampaignsDeps, LateCampaigns};
use wrapt_core::Ctx;
use wrapt_crm_api::{CreatePolicy, CrmError, CrmService, EnsurePerson, MatchRule, PersonStatus};
use wrapt_notes_api::{CreateNote, NotesService, SpaceId};
use wrapt_realtime::CollectionSpec;

use super::campaigns_ports as ports;
use crate::{AppBuilder, Platform};

/// Person and company keys exist, asked of the CRM as the caller.
struct CrmKeys(Arc<dyn CrmService>, Arc<dyn wrapt_plugins_api::ModuleProbe>);

#[async_trait]
impl KeyDirectory for CrmKeys {
    fn crm_enabled(&self) -> bool {
        self.1.enabled(wrapt_crm_api::MODULE)
    }

    async fn person_exists(&self, cx: &Ctx, key: &str) -> Result<bool, PortError> {
        match self.0.person(cx, key).await {
            Ok(_) => Ok(true),
            Err(CrmError::NotFound) => Ok(false),
            Err(_) => Err(PortError),
        }
    }

    async fn company_exists(&self, cx: &Ctx, key: &str) -> Result<bool, PortError> {
        match self.0.company(cx, key).await {
            Ok(_) => Ok(true),
            Err(CrmError::NotFound) => Ok(false),
            Err(_) => Err(PortError),
        }
    }

    async fn canonical_person(&self, cx: &Ctx, key: &str) -> Result<Option<String>, PortError> {
        ports::Keys(self.0.clone()).canonical(cx, key).await
    }

    async fn person_brief(&self, cx: &Ctx, key: &str) -> Result<Option<PersonBrief>, PortError> {
        ports::Keys(self.0.clone()).brief(cx, key).await
    }

    async fn person_company(&self, cx: &Ctx, key: &str) -> Result<Option<String>, PortError> {
        ports::Keys(self.0.clone()).company_of(cx, key).await
    }
}

/// CRM people by exact email, asked as the caller and never created (attendee import).
pub(crate) struct CrmByEmail(pub(crate) Arc<dyn CrmService>);

#[async_trait]
impl PersonByEmail for CrmByEmail {
    async fn find(&self, cx: &Ctx, email: &str) -> Result<EmailLookup, PortError> {
        self.find_in(cx, email, None).await
    }

    async fn find_in(
        &self,
        cx: &Ctx,
        email: &str,
        project: Option<uuid::Uuid>,
    ) -> Result<EmailLookup, PortError> {
        match self
            .0
            .resolve_person_in(cx, email, None, CreatePolicy::Never, project)
            .await
        {
            // ADR-0104: only the address as the CRM holds it links; a normalised match
            // (`alex+event@` for `alex@`) is a suggestion.
            Ok(r) => Ok(match (r.person, r.rule) {
                (Some(p), MatchRule::EmailExact) => EmailLookup::Found(EmailMatch {
                    key: p.key,
                    name: p.name,
                }),
                (_, MatchRule::Erased) => EmailLookup::Erased,
                _ => EmailLookup::NotFound,
            }),
            Err(CrmError::NotFound) => Ok(EmailLookup::NotFound),
            Err(CrmError::Invalid(_)) => Ok(EmailLookup::Invalid),
            Err(_) => Err(PortError),
        }
    }
}

/// A/B tests read as the caller through `wrapt-ab-api`.
struct AbExperiments(Arc<dyn AbService>);

#[async_trait]
impl Experiments for AbExperiments {
    async fn get(&self, cx: &Ctx, key: &str) -> Result<Option<ExperimentInfo>, PortError> {
        match self.0.get(cx, key).await {
            Ok(e) => Ok(Some(ExperimentInfo {
                key: e.key,
                title: e.title,
                status: e.status.as_str().to_owned(),
                url: e.url,
            })),
            Err(AbError::NotFound | AbError::Forbidden) => Ok(None),
            Err(_) => Err(PortError),
        }
    }

    async fn results(&self, cx: &Ctx, key: &str) -> Result<Option<ResultsFacts>, PortError> {
        let experiment = match self.0.get(cx, key).await {
            Ok(e) => e,
            Err(AbError::NotFound | AbError::Forbidden) => return Ok(None),
            Err(_) => return Err(PortError),
        };
        let results = match self.0.results(cx, key).await {
            Ok(r) => r,
            Err(AbError::NotFound | AbError::Forbidden) => return Ok(None),
            Err(_) => return Err(PortError),
        };
        let srm = results
            .alerts
            .iter()
            .any(|a| a.kind == AlertKind::Srm && a.resolved_at.is_none())
            || results
                .health
                .as_ref()
                .and_then(|h| h.srm.as_ref())
                .is_some_and(|s| s.alert);
        // `results` shows only the newest snapshot per metric, so a refresh after the decision
        // hides the frozen one: the decision's own snapshot is read and joins the list.
        let frozen = match self.0.decision_snapshot(cx, key).await {
            Ok(s) => s,
            Err(AbError::NotFound | AbError::Forbidden) => return Ok(None),
            Err(_) => return Err(PortError),
        };
        let snapshots = with_frozen(
            results.snapshots.iter().map(snapshot_facts).collect(),
            frozen.as_ref().map(snapshot_facts),
        );
        Ok(Some(ResultsFacts {
            has_primary: experiment
                .metrics
                .iter()
                .any(|m| m.role == MetricRole::Primary),
            srm,
            level: 1.0 - experiment.alpha,
            snapshots,
        }))
    }
}

/// A snapshot as Campaigns reads it: the primary metric and its comparisons.
fn snapshot_facts(s: &ResultSnapshot) -> SnapshotFacts {
    let primary = s
        .stats
        .metrics
        .iter()
        .find(|m| m.role == MetricRole::Primary);
    SnapshotFacts {
        decision_grade: s.decision_grade,
        computed_at: s.computed_at,
        primary_metric: primary.map(|m| m.metric.clone()),
        treatments: primary.map_or_else(Vec::new, |m| {
            m.comparisons
                .iter()
                .map(|c| TreatmentFacts {
                    variant: c.variant_key.clone(),
                    lift: c.lift,
                    ci_low: c.ci_low,
                    ci_high: c.ci_high,
                })
                .collect()
        }),
    }
}

/// The decision's frozen snapshot joins the newest ones, unless one of them already is it.
fn with_frozen(
    mut snapshots: Vec<SnapshotFacts>,
    frozen: Option<SnapshotFacts>,
) -> Vec<SnapshotFacts> {
    if let Some(f) = frozen
        && !snapshots.contains(&f)
    {
        snapshots.push(f);
    }
    snapshots
}

/// How many CRM reads one request runs at once.
const NAME_CONCURRENCY: usize = 8;

/// People and companies behind partners, asked of the CRM as the caller; while the CRM cannot
/// answer, a new person is created through the Directory with Campaigns' own writer (release R2,
/// ADR-0126 section 5).
struct CrmPeople {
    crm: Arc<dyn CrmService>,
    creator: super::directory::creation::Creator,
}

impl CrmPeople {
    /// `ensure_person` of the CRM without the CRM: the checks of its `ensure_person_in` (module
    /// write access, no agent, `crm.pii` for an address, a name of 1 to 200 characters, a valid
    /// address), then the person is found or created with no domain rule and no organization, as
    /// the CRM creates it. Without an address, or with a LinkedIn address the Directory does not
    /// hold, it stays unavailable, as it is with the CRM off today.
    async fn create_without_crm(
        &self,
        cx: &Ctx,
        input: &EnsurePartnerPerson,
    ) -> Result<PersonInfo, PeopleError> {
        use wrapt_directory_api::{
            AssertionMethod, CreationPolicy, EnsurePerson as Ensure, OrganizationLink, ResolveRule,
        };
        let (Some(email), None) = (&input.email, &input.linkedin_url) else {
            return Err(PeopleError::Unavailable);
        };
        if !self.creates_without_crm(cx).await {
            return Err(PeopleError::Unavailable);
        }
        let name = input.full_name.trim();
        if name.is_empty() || name.chars().count() > 200 {
            return Err(PeopleError::Invalid);
        }
        let project = match input.project {
            Some(project) => project,
            None => self
                .creator
                .project(cx)
                .await
                .map_err(|_| PeopleError::Unavailable)?,
        };
        let done = self
            .creator
            .ensure(
                cx,
                &Ensure {
                    project,
                    email: email.clone(),
                    display_name: Some(name.to_owned()),
                    policy: CreationPolicy::Always,
                    method: AssertionMethod::Manual,
                    organization: OrganizationLink::None,
                },
            )
            .await
            .map_err(|e| match e {
                wrapt_directory_api::DirectoryError::Invalid(_) => PeopleError::Invalid,
                _ => PeopleError::Unavailable,
            })?;
        match done.person {
            Some(person) => Ok(PersonInfo {
                key: format!("P-{}", person.number),
                name: name.to_owned(),
                erased: false,
            }),
            // An erased address (or a person the caller cannot read) is refused, as the CRM does.
            None if done.rule == ResolveRule::Erased => Err(PeopleError::Invalid),
            None => Err(PeopleError::Unavailable),
        }
    }

    /// Asserts Campaigns' source on the person of `email` (nothing is created).
    async fn assert_source(
        &self,
        cx: &Ctx,
        email: &str,
        project: Option<uuid::Uuid>,
    ) -> Result<(), PeopleError> {
        use wrapt_directory_api::{
            AssertionMethod, CreationPolicy, EnsurePerson as Ensure, OrganizationLink,
        };
        let project = match project {
            Some(project) => project,
            None => self
                .creator
                .project(cx)
                .await
                .map_err(|_| PeopleError::Unavailable)?,
        };
        self.creator
            .ensure(
                cx,
                &Ensure {
                    project,
                    email: email.to_owned(),
                    display_name: None,
                    policy: CreationPolicy::Never,
                    method: AssertionMethod::Manual,
                    organization: OrganizationLink::None,
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| PeopleError::Unavailable)
    }
}

#[async_trait]
impl PartnerPeople for CrmPeople {
    async fn person(&self, cx: &Ctx, key: &str) -> Result<Option<PersonInfo>, PortError> {
        match self.crm.person(cx, key).await {
            Ok(p) => Ok(Some(PersonInfo {
                key: p.key,
                name: p.full_name.unwrap_or_else(|| "Erased person".to_owned()),
                erased: p.status == PersonStatus::Erased,
            })),
            Err(CrmError::NotFound) => Ok(None),
            Err(_) => Err(PortError),
        }
    }

    async fn creates_without_crm(&self, cx: &Ctx) -> bool {
        use wrapt_authz::{Action, Resource, Visibility, effective_classes, is_system, require};
        use wrapt_core::principal::{DataClass, PrincipalKind};
        let p = cx.principal();
        let agent = p.kind == PrincipalKind::Agent
            || p.plugin_id.is_some()
            || p.agent.is_some()
            || cx.actor().kind() == wrapt_core::actor::ActorKind::Agent;
        let allowed = require(
            p,
            Action::Write,
            &Resource {
                id: uuid::Uuid::nil(),
                module: wrapt_crm_api::MODULE,
                visibility: Visibility::Org,
                acl_principals: &[],
                data_class: None,
            },
        )
        .is_ok();
        let pii = is_system(p) || effective_classes(p).contains(DataClass::CrmPii);
        !agent && allowed && pii && self.creator.serves(cx).await
    }

    async fn ensure_person(
        &self,
        cx: &Ctx,
        input: EnsurePartnerPerson,
    ) -> Result<PersonInfo, PeopleError> {
        let (email, project) = (input.email.clone(), input.project);
        let done = match self
            .crm
            .ensure_person_in(
                cx,
                EnsurePerson {
                    full_name: input.full_name.clone(),
                    email: input.email.clone(),
                    linkedin_url: input.linkedin_url.clone(),
                    request_key: input.request_key.clone(),
                },
                input.project,
            )
            .await
        {
            Ok(done) => done,
            // The CRM is off (plugin or kill switch): the Directory creates the person.
            Err(CrmError::Disabled) => return self.create_without_crm(cx, &input).await,
            Err(CrmError::Invalid(_)) => return Err(PeopleError::Invalid),
            Err(CrmError::Forbidden) => return Err(PeopleError::Forbidden),
            Err(_) => return Err(PeopleError::Unavailable),
        };
        // The person is the CRM's; Campaigns records that it knows it (what a purge of the CRM
        // keeps), through its own writer. Not for an erased person.
        if let Some(email) = &email
            && done.person.status != PersonStatus::Erased
        {
            self.assert_source(cx, email, project).await?;
        }
        Ok(PersonInfo {
            key: done.person.key,
            erased: done.person.status == PersonStatus::Erased,
            name: done
                .person
                .full_name
                .unwrap_or_else(|| "Erased person".to_owned()),
        })
    }

    async fn person_names(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<BTreeMap<String, String>, PortError> {
        let found: Vec<Result<Option<(String, String)>, PortError>> =
            futures_util::stream::iter(keys.iter().cloned())
                .map(|key| async move {
                    match self.crm.person(cx, &key).await {
                        Ok(p) => Ok(Some((
                            key,
                            p.full_name.unwrap_or_else(|| "Erased person".to_owned()),
                        ))),
                        // A CRM that is not enabled shows the stored key, not an error.
                        Err(CrmError::NotFound | CrmError::Disabled) => Ok(None),
                        Err(_) => Err(PortError),
                    }
                })
                .buffer_unordered(NAME_CONCURRENCY)
                .collect()
                .await;
        found.into_iter().filter_map(Result::transpose).collect()
    }

    async fn company_names(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<BTreeMap<String, String>, PortError> {
        let found: Vec<Result<Option<(String, String)>, PortError>> =
            futures_util::stream::iter(keys.iter().cloned())
                .map(|key| async move {
                    match self.crm.company(cx, &key).await {
                        Ok(c) => Ok(Some((key, c.name))),
                        // A CRM that is not enabled shows the stored key, not an error.
                        Err(CrmError::NotFound | CrmError::Disabled) => Ok(None),
                        Err(_) => Err(PortError),
                    }
                })
                .buffer_unordered(NAME_CONCURRENCY)
                .collect()
                .await;
        found.into_iter().filter_map(Result::transpose).collect()
    }
}

/// Product feedback pages, written through Notes as the caller.
/// Optional (PL7): every method answers `PortError` while the Notes plugin is not enabled, which
/// Campaigns reports as its typed `unavailable("notes")`.
struct NotesFeedback(wrapt_plugins_api::Optional<dyn NotesService>);

impl NotesFeedback {
    fn notes(&self) -> Result<Arc<dyn NotesService>, PortError> {
        self.0.get().ok_or(PortError)
    }
}

#[async_trait]
impl FeedbackNotes for NotesFeedback {
    async fn find_space(
        &self,
        cx: &Ctx,
        configured: Option<&str>,
    ) -> Result<Option<String>, PortError> {
        let spaces = self.notes()?.list_spaces(cx).await.map_err(|_| PortError)?;
        let mut live = spaces
            .iter()
            .filter(|s| s.archived_at.is_none() && s.my_role.is_some());
        Ok(match configured {
            Some(id) => live.find(|s| s.id.as_uuid().to_string() == id),
            None => live.find(|s| s.name.trim().eq_ignore_ascii_case("Product feedback")),
        }
        .map(|s| s.id.as_uuid().to_string()))
    }

    async fn attached(&self, cx: &Ctx, reference: &str) -> Result<Vec<AttachedPage>, PortError> {
        Ok(self
            .notes()?
            .list_attached(cx, reference)
            .await
            .map_err(|_| PortError)?
            .into_iter()
            .map(|n| AttachedPage {
                key: n.key,
                title: n.title,
            })
            .collect())
    }

    async fn create_page(&self, cx: &Ctx, page: FeedbackPage) -> Result<String, PortError> {
        let space = uuid::Uuid::parse_str(&page.space).map_err(|_| PortError)?;
        let note = self
            .notes()?
            .create(
                cx,
                CreateNote {
                    space_id: SpaceId::from_uuid(space),
                    parent: None,
                    title: Some(page.title),
                    icon: None,
                    markdown: Some(page.markdown),
                    attach_to: vec![page.attach_to],
                    after: None,
                    before: None,
                    project: None,
                    idempotency_key: Some(page.idempotency_key),
                },
            )
            .await
            .map_err(|_| PortError)?;
        Ok(note.key)
    }
}

/// The metric catalog (C3), asked as the caller.
struct CatalogMetrics(Arc<dyn CatalogService>);

#[async_trait]
impl MetricCatalog for CatalogMetrics {
    async fn metric(&self, cx: &Ctx, key: &str) -> Result<Option<MetricInfo>, PortError> {
        match self.0.get(cx, key).await {
            Ok(m) => Ok(Some(MetricInfo {
                key: m.key,
                name: m.name,
                version: i32::try_from(m.current_version).map_err(|_| PortError)?,
            })),
            Err(AnalyticsError::NotFound) => Ok(None),
            Err(_) => Err(PortError),
        }
    }
}

/// The Campaigns dependencies of this process: the platform handles, Tasks, the CRM, Analytics and
/// Privacy through their `-api` crates (the adapters are in `campaigns_ports`).
pub(super) fn deps(p: &Platform, crm: &wrapt_crm::LateCrm, late: &LateCampaigns) -> CampaignsDeps {
    let crm_service = wrapt_crm::service(super::crm::deps(p, crm));
    let analytics = Arc::new(
        super::analytics::gated(p)
            // ADR-0112 decision 4: the launch annotation takes the campaign's project.
            .with_projects(Arc::new(p.projects.clone()))
            .with_revenue_watermark(super::revenue::watermark(p)),
    );
    // Analytics and A/B Tests are optional plugins (PL7 Campaigns): each port answers through a probe
    // and falls back to its null object while the plugin is not enabled.
    let probe: Arc<dyn wrapt_plugins_api::ModuleProbe> = Arc::new(p.plugin_gate.clone());
    macro_rules! analytics_port {
        ($t:ty, $real:expr, $null:expr) => {
            ports::Gated::<$t> {
                probe: probe.clone(),
                module: wrapt_analytics_api::MODULE,
                real: Arc::new($real),
                null: Arc::new($null),
            }
        };
    }
    let crm_for_funnel = crm_service.clone();
    CampaignsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        // Optional (ADR-0115, PL7): `None` while Tasks is not enabled.
        tasks: wrapt_plugins_api::Optional::bound(
            wrapt_tasks_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
            wrapt_tasks::service(super::tasks::deps(p)),
        ),
        settings: p.settings.clone(),
        jobs: p.late_jobs.clone(),
        clock: p.clock.clone(),
        keys: Arc::new(CrmKeys(crm_service.clone(), probe.clone())),
        metrics: Arc::new(analytics_port!(
            dyn wrapt_campaigns::ports::MetricCatalog,
            CatalogMetrics(analytics.clone()),
            ports::NoMetrics
        )),
        annotations: Arc::new(analytics_port!(
            dyn wrapt_campaigns::ports::Annotations,
            ports::LaunchAnnotations {
                service: analytics.clone(),
                clock: p.clock.clone(),
            },
            wrapt_campaigns::ports::NoAnnotations
        )),
        evaluator: Arc::new(analytics_port!(
            dyn wrapt_campaigns::ports::GoalEvaluator,
            ports::Evaluator {
                query: analytics.clone(),
                catalog: analytics.clone(),
            },
            wrapt_campaigns::ports::NoEvaluator
        )),
        touches: Arc::new(analytics_port!(
            dyn wrapt_campaigns::ports::TouchReader,
            ports::Touches {
                reader: analytics.clone(),
                clock: p.clock.clone(),
            },
            wrapt_campaigns::ports::NoTouches
        )),
        funnel: Arc::new(analytics_port!(
            dyn wrapt_campaigns::ports::FunnelSource,
            ports::Funnel {
                query: analytics.clone(),
                crm: crm_for_funnel,
            },
            wrapt_campaigns::ports::NoFunnel
        )),
        people: Arc::new(CrmPeople {
            crm: crm_service.clone(),
            creator: super::directory::creation::Creator::new(
                p,
                "campaigns",
                wrapt_campaigns::SCHEMA,
            ),
        }),
        traffic: Arc::new(NoTraffic),
        notes: Arc::new(NotesFeedback(wrapt_plugins_api::Optional::bound(
            wrapt_notes_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
            wrapt_notes::service(super::notes::deps(p, &wrapt_notes::LateGate::new())),
        ))),
        person_by_email: Arc::new(super::campaigns_directory::SwitchingByEmail::new(
            p,
            CrmByEmail(crm_service.clone()),
        )),
        // Optional (ADR-0115, PL7): `None` while the A/B Tests plugin is not enabled.
        experiments: wrapt_plugins_api::Optional::bound(
            wrapt_ab_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
            Arc::new(AbExperiments(wrapt_ab::service(super::ab::deps(p)))) as Arc<dyn Experiments>,
        ),
        // The erasure read is privacy-critical (ADR-0019): it keeps answering while the CRM is
        // disabled or in maintenance, so it goes through a handle that does not ask the gate.
        erasure: Arc::new(ports::Erasure(wrapt_crm::service(wrapt_crm::CrmDeps {
            availability: Arc::new(wrapt_plugins_api::AlwaysOn),
            ..super::crm::deps(p, crm)
        }))),
        shape: Arc::new(analytics_port!(
            dyn wrapt_campaigns::ports::MetricShape,
            ports::Shape(analytics.clone()),
            wrapt_campaigns::ports::AnyShape
        )),
        impact: Arc::new(analytics_port!(
            dyn wrapt_campaigns::ports::ImpactRead,
            ports::Impact(analytics),
            wrapt_campaigns::ports::NoImpact
        )),
        codes: Arc::new(RandomCodes),
        inbox: late.inbox(),
        gate: late.gate(),
        projects: Some(std::sync::Arc::new(p.projects.clone())),
        ad_connectors: p.providers.ad_connectors.clone(),
        // Whether a merge is already undone: the merge path skips one that is (DR5c part 2).
        directory_reads: Some(Arc::new(wrapt_directory::DirectoryReader::new(
            p.db.clone(),
        ))),
        currency_change: Some(std::sync::Arc::new(ports::ProjectCurrency(
            p.projects.clone(),
        ))),
    }
}

/// Whether the Tasks plugin is `purged`, asked of the plugin gate (the purge settles its Tasks
/// obligations against the tombstones then).
struct GateTasks(crate::plugin_gate::PluginGate);

impl wrapt_campaigns::TasksState for GateTasks {
    fn purged(&self) -> bool {
        self.0.purged(wrapt_tasks_api::MODULE)
    }
}

/// The purge handler (PL7, ADR-0115) and the hook that clears the purge fence when the plugin is
/// enabled again (the gate opens after it).
fn register_purge(p: &Platform, deps: CampaignsDeps) {
    let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        projects: None,
    }));
    p.plugin_purges.register(Arc::new(
        wrapt_campaigns::CampaignsPluginPurge::new(
            deps.clone(),
            search,
            p.late_jobs.clone(),
            Arc::new(GateTasks(p.plugin_gate.clone())),
        )
        .with_directory(super::directory::writes_of(p, wrapt_campaigns_api::MODULE)),
    ));
    p.plugin_gate.on_enable(
        wrapt_campaigns_api::MODULE,
        Arc::new(move |started| {
            let deps = deps.clone();
            Box::pin(async move {
                let cx = Ctx::system("campaigns.enable", deps.clock.clone());
                // Only a fence set before this enable began: a later purge keeps it.
                wrapt_campaigns::clear_purge_fence_before(&deps, &cx, started)
                    .await
                    .map_err(|e| e.to_string())?;
                // Merges the Directory made while Campaigns was off are applied at once (the
                // job waits for the gate to open), whatever became of their events.
                wrapt_campaigns::request_directory_merged(&deps, &cx, started).await?;
                // Merges undone while Campaigns was off are restored at once.
                wrapt_campaigns::request_directory_unmerged(&deps, &cx, started).await
            })
        }),
    );
}

/// The reconciler that applies the moves of the person merges the Directory performed (for tests
/// and tools).
#[doc(hidden)]
#[must_use]
pub fn directory_merged(p: &Platform) -> wrapt_campaigns::DirectoryMergedReconciler {
    wrapt_campaigns::DirectoryMergedReconciler::new(
        deps(p, &wrapt_crm::LateCrm::new(), &LateCampaigns::new()),
        Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// The reconciler that restores the rows Campaigns moved for the person merges the Directory
/// undid (for tests and tools).
#[doc(hidden)]
#[must_use]
pub fn directory_unmerged(p: &Platform) -> wrapt_campaigns::DirectoryUnmergedReconciler {
    wrapt_campaigns::DirectoryUnmergedReconciler::new(
        deps(p, &wrapt_crm::LateCrm::new(), &LateCampaigns::new()),
        Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// Queues a reconciliation of the Directory's undone merges, as Campaigns' enable step does (for
/// tests and tools).
///
/// # Errors
/// A database or job failure, as text.
#[doc(hidden)]
pub async fn request_directory_unmerged(
    p: &Platform,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let cx = Ctx::system("campaigns.enable", p.clock.clone());
    wrapt_campaigns::request_directory_unmerged(
        &deps(p, &wrapt_crm::LateCrm::new(), &LateCampaigns::new()),
        &cx,
        started,
    )
    .await
}

/// The C15 handler over the platform handles (for tests and tools).
#[doc(hidden)]
#[must_use]
pub fn privacy(p: &Platform) -> wrapt_campaigns::CampaignsPrivacy {
    wrapt_campaigns::CampaignsPrivacy::new(&deps(
        p,
        &wrapt_crm::LateCrm::new(),
        &LateCampaigns::new(),
    ))
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    late.campaigns.set(build(app, &late.crm.get()));
}

/// What Campaigns adds to the shell: its proposal kinds (`campaigns.commitment` and
/// `campaigns.transition`), its Inbox types (the new owner and the date that has passed), its
/// comment rule (the access check is the shell's; the policy names the plugin), and the Inbox its
/// date reminders raise through with the proposal gate an agent's commitments are held at.
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    let campaigns = late.campaigns.get();
    parts.proposals(wrapt_campaigns::apply_handlers(&campaigns));
    parts.inbox(
        wrapt_campaigns_api::MODULE,
        wrapt_campaigns::inbox_types(),
        wrapt_campaigns::inbox_describers(),
    );
    parts.conditions(wrapt_campaigns::condition_checks(campaigns.clone()));
    parts.comments(
        wrapt_campaigns_api::MODULE,
        wrapt_campaigns_api::PREFIX,
        wrapt_campaigns::comment_policy(),
    );
    parts.bind(move |_, shell| {
        campaigns.inbox().set(shell.inbox());
        campaigns.gate().set(shell.proposals());
    });
}

/// Feeds the module's registration items to the builder.
fn build(app: &mut AppBuilder, crm: &wrapt_crm::LateCrm) -> LateCampaigns {
    let late = LateCampaigns::new();
    app.module(wrapt_campaigns_api::MODULE, wrapt_campaigns::SCHEMA)
        .migrations(wrapt_campaigns::migrator_spec())
        .graph(wrapt_campaigns::module_graph())
        .events(wrapt_campaigns::module_events());
    // The rollout gate's report and the batched backfill to the first project (ADR-0112, PJ6).
    let (adoption, cell) = super::crm::LateAdoption::new(wrapt_campaigns_api::MODULE);
    app.project_adoption(std::sync::Arc::new(adoption));
    app.job_kind_with(move |p| {
        let _ = cell.set(std::sync::Arc::new(
            wrapt_campaigns::CampaignsAdoption::new(p.db.clone(), p.graph.clone(), p.clock.clone()),
        ));
        wrapt_campaigns::project_backfill_job(p.graph.clone())
    });
    app.schedule(wrapt_campaigns::project_backfill_schedule());
    // A3 and A6: access follows the campaign onto its tasks; a stop can cancel the open ones.
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| {
        // Job factories run in every process role, so the task consumer and the Inbox condition
        // check find the module's dependencies in workers too.
        l.set(deps(p, &c, &l));
        register_purge(p, deps(p, &c, &l));
        wrapt_campaigns::propagate_acl_job(deps(p, &c, &l))
    });
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| wrapt_campaigns::cancel_tasks_job(deps(p, &c, &l)));
    // The daily reminders that a planned campaign's start or a live one's end has passed.
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| wrapt_campaigns::date_reminders_job(deps(p, &c, &l)));
    app.schedule(wrapt_campaigns::date_reminders_schedule());
    // CM3a: the durable launch annotation and the daily readout and pacing alerts.
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| wrapt_campaigns::annotate_launch_job(deps(p, &c, &l)));
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| wrapt_campaigns::readouts_due_job(deps(p, &c, &l)));
    app.schedule(wrapt_campaigns::readouts_due_schedule());
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| wrapt_campaigns::pacing_job(deps(p, &c, &l)));
    app.schedule(wrapt_campaigns::pacing_schedule());
    // Partner access that ends within two weeks: a task and an Inbox item for the owner.
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| wrapt_campaigns::access_reminders_job(deps(p, &c, &l)));
    app.schedule(wrapt_campaigns::access_reminders_schedule());
    // Retention of the ad import runs (retention plan D1); runs while the plugin is off.
    app.job_kind_with(|p| wrapt_campaigns::retention_logs::retention_job((*p.retention).clone()));
    app.schedule(wrapt_campaigns::retention_logs::retention_schedule());
    // CM6a: the ad-spend import. The hourly tick makes the runs the ad connectors are asked for;
    // the factory also binds Campaigns' `AdImportDirectory` into the connectors' late handle (the
    // factories run in every process role, so the worker that syncs finds it too). Without a
    // connector plugin installed nothing is asked and the tick finds no account.
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| {
        let _ = p
            .providers
            .ad_import
            .set(wrapt_campaigns::ad_import_directory(deps(p, &c, &l)));
        wrapt_campaigns::spend_import_tick_job(deps(p, &c, &l))
    });
    app.schedule(wrapt_campaigns::spend_import_tick_schedule());
    for spec in wrapt_campaigns::settings() {
        app.setting(spec);
    }
    // The ad connectors' items (CM6a): discovery, daily rows and run completions. It runs while
    // the module is off, so a cursor never skips events.
    app.consumer(wrapt_campaigns::ad_import_consumer(late.clone()));
    // Keeps the campaign task index current; it runs while the module is switched off.
    app.consumer(wrapt_campaigns::tasks_consumer(late.clone()));
    // CM3a: lead links from the CRM's touch event, and the merge of a person's links. Both run
    // while the module is off, so a cursor never skips events.
    app.consumer(wrapt_campaigns::touch_consumer(late.clone()));
    app.consumer(wrapt_campaigns::merged_consumer(late.clone()));
    // A merge of two CRM people repoints their partner rows.
    app.consumer(wrapt_campaigns::partner_merge_consumer(late.clone()));
    // The moves of the person merges the Directory performed, whatever became of their events
    // (DR5b): the job is held while the Directory is off and queued when Campaigns is enabled.
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| {
        wrapt_campaigns::directory_merged_reconcile_job(
            deps(p, &c, &l),
            Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_campaigns::directory_merged_reconcile_schedule());
    // The restore of those rows when the Directory undoes a merge (DR5c part 2): the consumer is
    // held while the Directory is off, and the reconciler covers events retention trimmed.
    app.consumer(wrapt_campaigns::directory_unmerged_consumer(late.clone()));
    let (c, l) = (crm.clone(), late.clone());
    app.job_kind_with(move |p| {
        wrapt_campaigns::directory_unmerged_reconcile_job(
            deps(p, &c, &l),
            Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_campaigns::directory_unmerged_reconcile_schedule());
    app.search_provider_with(|db| wrapt_campaigns::search_provider(db.clone()));
    app.registry_source_with(|db| wrapt_campaigns::registry_source(db.clone()));
    let (c, l) = (crm.clone(), late.clone());
    app.routes_with(move |p| wrapt_campaigns::routes(deps(p, &c, &l)));
    // The read tools (group B of the CM5 plan); they read through the late dependencies.
    for tool in wrapt_campaigns::mcp_tools(late.clone()) {
        app.mcp_tool(tool);
    }
    // Live lists: `collection:campaigns`.
    app.collection(CollectionSpec::new(
        wrapt_campaigns_api::COLLECTION,
        wrapt_campaigns_api::PREFIX,
    ));
    // The C15 handler: lead links, the owned text stores and the agent audit sweeper rule.
    let (c, l) = (crm.clone(), late.clone());
    app.privacy_with(move |p| {
        wrapt_campaigns::privacy_entry(
            Arc::new(wrapt_campaigns::CampaignsPrivacy::new(&deps(p, &c, &l))),
            p.retention.campaigns_ad_spend_day_days,
            p.retention.campaigns_ad_reach_window_days,
        )
    });
    // After Tasks' and the CRM's seeders: campaigns are made through the same service.
    let (c, l) = (crm.clone(), late.clone());
    app.seeder(wrapt_campaigns_api::MODULE, move |p, cx| {
        let deps = deps(p, &c, &l);
        Box::pin(async move {
            wrapt_campaigns::seed(&deps, cx)
                .await
                .map_err(|e| e.to_string())
        })
    });
    late
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(grade: bool, at: &str, lift: f64) -> SnapshotFacts {
        SnapshotFacts {
            decision_grade: grade,
            computed_at: at.parse().unwrap(),
            primary_metric: Some("Trial starts".into()),
            treatments: vec![TreatmentFacts {
                variant: "B".into(),
                lift: Some(lift),
                ci_low: Some(lift - 0.04),
                ci_high: Some(lift + 0.04),
            }],
        }
    }

    #[test]
    fn the_frozen_decision_snapshot_joins_a_list_a_refresh_left_interim() {
        let refreshed = vec![snap(false, "2026-11-02T00:00:00Z", 0.20)];
        let frozen = snap(true, "2026-10-28T00:00:00Z", 0.12);
        let all = with_frozen(refreshed.clone(), Some(frozen.clone()));
        assert!(all.contains(&frozen) && all.contains(&refreshed[0]));
        // Without a decision, or when the frozen one is already listed, nothing changes.
        assert_eq!(with_frozen(refreshed.clone(), None), refreshed);
        assert_eq!(
            with_frozen(vec![frozen.clone()], Some(frozen.clone())).len(),
            1
        );
    }
}
