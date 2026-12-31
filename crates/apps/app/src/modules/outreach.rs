//! The root-owned Outreach adapter (module author guide section 1; ADR-0110). It registers the
//! module, its migrations, graph prefix `MD`, settings, privacy entry, routes, the `outreach.sweep`
//! job and the source port that asks the owning modules (CRM, Campaigns, Meetings, Loops and the
//! shell's review queue) through their `-api` crates whether the caller may read what a mail is
//! written from. The apply handler, the drafts, the consumers follow in the later tasks.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsError, PartnersService};
use wrapt_core::Ctx;
use wrapt_core::refs::HumanKey;
use wrapt_crm_api::{CrmError, CrmService};
use wrapt_loops_api::{LoopsError, LoopsService};
use wrapt_meetings_api::{MeetingsError, MeetingsService};
use wrapt_outreach::{Late, LateOutreach, OutreachDeps};
use wrapt_outreach_api::{SourceAccess, SourceError, SourceInfo, SourceKind, SourceRef};
use wrapt_realtime::CollectionSpec;
use wrapt_shell_api::{ProposalService, ShellError};

use crate::{AppBuilder, Platform};

/// The classes of a CRM-derived source: recipients are CRM contact data.
fn crm_classes() -> Vec<String> {
    vec![wrapt_core::principal::DataClass::CrmPii.as_str().to_owned()]
}

/// Asks each owning module, as the caller, whether the source is readable. Not readable and
/// missing are the same `NotFound`; a module that cannot answer is `Unavailable`.
struct AppSources {
    /// The CRM person and company sources: the Directory while it serves, else the CRM's (which
    /// is `None` while the CRM is not enabled, ADR-0115, PL7 Mail).
    crm_sources: SwitchingCrmSources,
    proposals: Late<dyn ProposalService>,
    meetings: Arc<dyn MeetingsService>,
    /// Meetings is a removable plugin: a Meeting source is unavailable unless it is enabled.
    gate: crate::plugin_gate::PluginGate,
    loops: Arc<dyn LoopsService>,
    /// Optional: `None` while Campaigns is not enabled.
    partners: wrapt_plugins_api::Optional<dyn PartnersService>,
}

/// The CRM mail feed as the `outreach.mail_log` consumer sees it: `Disabled` while the CRM is not
/// enabled, which the consumer answers by deferring the fact.
struct OptionalFeed(wrapt_plugins_api::Optional<dyn wrapt_crm_api::MailFeed>);

#[async_trait]
impl wrapt_crm_api::MailFeed for OptionalFeed {
    async fn apply(
        &self,
        cx: &Ctx,
        fact: wrapt_crm_api::MailFact,
    ) -> Result<wrapt_crm_api::FeedOutcome, CrmError> {
        self.0
            .get()
            .ok_or(CrmError::Disabled)?
            .apply(cx, fact)
            .await
    }

    async fn apply_in(
        &self,
        cx: &Ctx,
        fact: wrapt_crm_api::MailFact,
        project: Option<Uuid>,
    ) -> Result<wrapt_crm_api::FeedOutcome, CrmError> {
        self.0
            .get()
            .ok_or(CrmError::Disabled)?
            .apply_in(cx, fact, project)
            .await
    }
}

/// The partner history port as the consumer sees it: `Disabled` while Campaigns is not enabled.
struct OptionalPartnerLog(wrapt_plugins_api::Optional<dyn wrapt_campaigns_api::PartnerMailLog>);

#[async_trait]
impl wrapt_campaigns_api::PartnerMailLog for OptionalPartnerLog {
    async fn record(
        &self,
        cx: &Ctx,
        partner: Uuid,
        sender: wrapt_core::id::UserId,
        at: wrapt_core::time::Timestamp,
        receipt_id: Uuid,
    ) -> Result<bool, CampaignsError> {
        self.0
            .get()
            .ok_or(CampaignsError::Disabled)?
            .record(cx, partner, sender, at, receipt_id)
            .await
    }
}

fn info(reference: String, id: Uuid, classes: Vec<String>) -> SourceInfo {
    SourceInfo {
        visibility_ref: Some(reference),
        visibility_entity_id: Some(id),
        data_classes: classes,
        campaign_ref: None,
    }
}

const fn crm(e: &CrmError) -> SourceError {
    match e {
        CrmError::NotFound | CrmError::Forbidden => SourceError::NotFound,
        _ => SourceError::Unavailable,
    }
}

/// The CRM sources (a person or a company), asked as the caller: the CRM arms of
/// [`AppSources`], shared with [`CrmSources`].
async fn check_crm_source(
    crm_service: &wrapt_plugins_api::Optional<dyn CrmService>,
    cx: &Ctx,
    source: &SourceRef,
) -> Result<SourceInfo, SourceError> {
    let svc = crm_service.get().ok_or(SourceError::CrmUnavailable)?;
    let r = source.reference.as_str();
    match source.kind {
        SourceKind::CrmPerson => {
            let p = svc.person(cx, r).await.map_err(|e| crm(&e))?;
            Ok(info(p.key, p.id.as_uuid(), crm_classes()))
        }
        SourceKind::CrmCompany => {
            let c = svc.company(cx, r).await.map_err(|e| crm(&e))?;
            Ok(info(c.key, c.id.as_uuid(), crm_classes()))
        }
        _ => Err(SourceError::Forbidden),
    }
}

/// The CRM-backed read path of the Directory test seam: only the CRM sources, the same code as
/// the CRM arms of `AppSources`.
pub(crate) struct CrmSources(wrapt_plugins_api::Optional<dyn CrmService>);

impl CrmSources {
    pub(crate) fn new(p: &Platform) -> Self {
        Self(wrapt_plugins_api::Optional::bound(
            wrapt_crm_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
            wrapt_crm::service(super::crm::deps(p, &wrapt_crm::LateCrm::new())),
        ))
    }
}

#[async_trait]
impl SourceAccess for CrmSources {
    async fn check(&self, cx: &Ctx, source: &SourceRef) -> Result<SourceInfo, SourceError> {
        check_crm_source(&self.0, cx, source).await
    }
}

/// The CRM sources over the Directory (DR4 task 5, ADR-0126 section 11): the same answers as
/// [`check_crm_source`] for the same caller, with a person or company read through the
/// Directory's resolver. The CRM's `person` and `company` reads make no module-level call of their
/// own: the row check (`require_row`, module `crm`) is the access check, on the row returned and,
/// for a merged key, on the merged row asked for; the same checks run here on the Directory's
/// rows. A missing, trashed, hidden or unreadable record is `NotFound`; a Directory that cannot
/// answer is `Unavailable`. The Directory has no CRM kill switch: its reads are for the times the
/// CRM is off, so `crm.enabled` does not close them, and `CrmUnavailable` is never answered here.
///
/// The CRM's mail log (`MailFeed`) is a CRM write and stays on the CRM; it is held while the CRM
/// is off.
pub(crate) struct DirectoryCrmSources {
    reads: Arc<dyn wrapt_directory_api::DirectoryResolver>,
}

impl DirectoryCrmSources {
    pub(crate) fn new(p: &Platform) -> Self {
        Self {
            reads: super::directory::resolve::resolver(p),
        }
    }
}

#[async_trait]
impl SourceAccess for DirectoryCrmSources {
    async fn check(&self, cx: &Ctx, source: &SourceRef) -> Result<SourceInfo, SourceError> {
        use super::directory::resolve::{crm_row_readable, lookup};
        let unavailable = |e: wrapt_directory_api::DirectoryError| {
            tracing::warn!(error = %e, "mail: the Directory call failed");
            SourceError::Unavailable
        };
        let r = source.reference.as_str();
        match source.kind {
            SourceKind::CrmPerson => {
                let which =
                    lookup(wrapt_crm_api::PERSON.as_str(), r).ok_or(SourceError::NotFound)?;
                let found = self
                    .reads
                    .person_by(cx, which)
                    .await
                    .map_err(unavailable)?
                    .ok_or(SourceError::NotFound)?;
                let row = &found.person.row;
                let readable = crm_row_readable(cx, row.id, row.project_id, &row.standard)
                    && found.asked.as_ref().is_none_or(|a| {
                        crm_row_readable(cx, a.row.id, a.row.project_id, &a.row.standard)
                    });
                if !readable {
                    return Err(SourceError::NotFound);
                }
                Ok(info(
                    format!("{}-{}", wrapt_crm_api::PERSON, row.number),
                    row.id,
                    crm_classes(),
                ))
            }
            SourceKind::CrmCompany => {
                let which =
                    lookup(wrapt_crm_api::COMPANY.as_str(), r).ok_or(SourceError::NotFound)?;
                let found = self
                    .reads
                    .organization_by(cx, which)
                    .await
                    .map_err(unavailable)?
                    .ok_or(SourceError::NotFound)?;
                let row = &found.organization.row;
                let readable = crm_row_readable(cx, row.id, row.project_id, &row.standard)
                    && found.asked.as_ref().is_none_or(|a| {
                        crm_row_readable(cx, a.row.id, a.row.project_id, &a.row.standard)
                    });
                if !readable {
                    return Err(SourceError::NotFound);
                }
                Ok(info(
                    format!("{}-{}", wrapt_crm_api::COMPANY, row.number),
                    row.id,
                    crm_classes(),
                ))
            }
            _ => Err(SourceError::Forbidden),
        }
    }
}

/// The production CRM sources: the Directory while it serves the caller, else the CRM's, so a
/// Directory that is off (which takes the CRM with it) or not yet back-filled answers as before.
pub(crate) struct SwitchingCrmSources {
    gate: super::directory::DirectoryGate,
    directory: DirectoryCrmSources,
    crm: wrapt_plugins_api::Optional<dyn CrmService>,
}

impl SwitchingCrmSources {
    fn new(p: &Platform, crm: wrapt_plugins_api::Optional<dyn CrmService>) -> Self {
        Self {
            gate: super::directory::gate(p),
            directory: DirectoryCrmSources::new(p),
            crm,
        }
    }
}

#[async_trait]
impl SourceAccess for SwitchingCrmSources {
    async fn check(&self, cx: &Ctx, source: &SourceRef) -> Result<SourceInfo, SourceError> {
        if self.gate.serves(cx).await {
            self.directory.check(cx, source).await
        } else {
            check_crm_source(&self.crm, cx, source).await
        }
    }
}

#[async_trait]
impl SourceAccess for AppSources {
    async fn check(&self, cx: &Ctx, source: &SourceRef) -> Result<SourceInfo, SourceError> {
        let r = source.reference.as_str();
        match source.kind {
            SourceKind::CrmPerson | SourceKind::CrmCompany => {
                self.crm_sources.check(cx, source).await
            }
            SourceKind::Proposal => {
                let key: HumanKey = r.parse().map_err(|_| SourceError::NotFound)?;
                let gate = self.proposals.get().ok_or(SourceError::Unavailable)?;
                match gate.get(cx, &key).await {
                    Ok(p) => Ok(info(p.key.to_string(), p.id.as_uuid(), Vec::new())),
                    Err(ShellError::NotFound | ShellError::Forbidden) => Err(SourceError::NotFound),
                    Err(_) => Err(SourceError::Unavailable),
                }
            }
            SourceKind::Meeting if !self.gate.module_enabled(wrapt_meetings_api::MODULE) => {
                Err(SourceError::Unavailable)
            }
            SourceKind::Meeting => match self.meetings.get(cx, r).await {
                Ok(m) => Ok(info(m.row.key, m.row.id, Vec::new())),
                Err(MeetingsError::NotFound | MeetingsError::Forbidden) => {
                    Err(SourceError::NotFound)
                }
                Err(_) => Err(SourceError::Unavailable),
            },
            SourceKind::LoopRun => {
                let (loop_key, number) = r
                    .split_once("/run-")
                    .and_then(|(l, n)| Some((l, n.parse::<i64>().ok()?)))
                    .ok_or(SourceError::NotFound)?;
                let map = |e: LoopsError| match e {
                    LoopsError::NotFound | LoopsError::Forbidden => SourceError::NotFound,
                    _ => SourceError::Unavailable,
                };
                let run = self
                    .loops
                    .get_run(cx, loop_key, number)
                    .await
                    .map_err(map)?;
                // A reader who sees only the run's metadata (`content_restricted`) may not draw
                // a mail from what the run found: the same `404` as the run's log.
                if run.run.content_restricted {
                    return Err(SourceError::NotFound);
                }
                let detail = self.loops.get(cx, loop_key).await.map_err(map)?;
                Ok(info(
                    loop_key.to_owned(),
                    detail.loop_.id.as_uuid(),
                    Vec::new(),
                ))
            }
            SourceKind::CampaignPartner => {
                let id: Uuid = r.parse().map_err(|_| SourceError::NotFound)?;
                let partners = self.partners.get().ok_or(SourceError::Unavailable)?;
                match partners.partner_campaign(cx, id).await {
                    Ok(c) => {
                        let mut found = info(c.key.clone(), c.id, crm_classes());
                        found.campaign_ref = Some(c.key);
                        Ok(found)
                    }
                    Err(CampaignsError::NotFound | CampaignsError::Forbidden) => {
                        Err(SourceError::NotFound)
                    }
                    Err(_) => Err(SourceError::Unavailable),
                }
            }
        }
    }
}

/// The Outreach dependencies of this process: the platform handles and the source port.
pub(super) fn deps(
    p: &Platform,
    late: &LateOutreach,
    crm_late: &wrapt_crm::LateCrm,
    loops_late: &super::loops::LoopsLate,
    campaigns_late: &wrapt_campaigns::LateCampaigns,
) -> OutreachDeps {
    OutreachDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        jobs: p.late_jobs.clone(),
        clock: p.clock.clone(),
        sources: Arc::new(AppSources {
            crm_sources: SwitchingCrmSources::new(
                p,
                wrapt_plugins_api::Optional::bound(
                    wrapt_crm_api::MODULE,
                    Arc::new(p.plugin_gate.clone()),
                    wrapt_crm::service(super::crm::deps(p, crm_late)),
                ),
            ),
            proposals: late.gate(),
            meetings: wrapt_meetings::service(super::meetings::deps(p)),
            gate: p.plugin_gate.clone(),
            loops: wrapt_loops::service(super::loops::deps(p, loops_late)),
            partners: wrapt_plugins_api::Optional::bound(
                wrapt_campaigns_api::MODULE,
                Arc::new(p.plugin_gate.clone()),
                wrapt_campaigns::partners_service(super::campaigns::deps(
                    p,
                    crm_late,
                    campaigns_late,
                )),
            ),
        }),
        mail: p.google_mail(),
        receipts: p.action_receipts(),
        connections: Arc::new(p.integrations.clone()),
        gate: late.gate(),
        projects: Some(Arc::new(p.projects.clone())),
    }
}

/// Binds the CRM mail feed and the Campaigns partner history port the `outreach.mail_log`
/// consumer calls (the plain hand-over, no logic): done in every process role, where the job
/// factories and the privacy factory run.
fn bind_logs(
    p: &Platform,
    late: &LateOutreach,
    crm_late: &wrapt_crm::LateCrm,
    campaigns_late: &wrapt_campaigns::LateCampaigns,
) {
    // Both go through the plugin probe: with the CRM or Campaigns not enabled the consumer
    // defers the fact instead of burning an attempt.
    let probe: Arc<dyn wrapt_plugins_api::ModuleProbe> = Arc::new(p.plugin_gate.clone());
    let _ = late
        .mail_feed()
        .set(Arc::new(OptionalFeed(wrapt_plugins_api::Optional::bound(
            wrapt_crm_api::MODULE,
            probe.clone(),
            wrapt_crm::mail_feed(super::crm::deps(p, crm_late)),
        ))));
    let _ = late.partner_log().set(Arc::new(OptionalPartnerLog(
        wrapt_plugins_api::Optional::bound(
            wrapt_campaigns_api::MODULE,
            probe,
            wrapt_campaigns::partner_mail_log(super::campaigns::deps(p, crm_late, campaigns_late)),
        ),
    )));
}

/// Which of some entities a legal hold covers: the held entities and what is linked to them
/// (ADR-0019), over the privacy service and the graph. The Mail purge asks it for the entities a
/// mail was written from, which the generic held-entity count does not see.
struct PrivacyHolds {
    privacy: wrapt_privacy::Privacy,
    graph: wrapt_graph::Graph,
    db: wrapt_db::Db,
}

#[async_trait]
impl wrapt_outreach::HeldEntities for PrivacyHolds {
    async fn held_among(&self, ids: &[Uuid]) -> Result<Vec<Uuid>, String> {
        let holds = self
            .privacy
            .snapshot_holds()
            .await
            .map_err(|e| e.to_string())?;
        if holds.is_empty() {
            return Ok(Vec::new());
        }
        let held: Vec<Uuid> = holds.iter().collect();
        let cx = Ctx::system("outreach.purge", Arc::new(wrapt_core::time::SystemClock));
        let mut tx = wrapt_db::Tx::begin(&self.db, wrapt_graph::SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        let linked = self
            .graph
            .linked_entity_ids_any(&mut tx, &held)
            .await
            .map_err(|e| e.to_string());
        let _ = tx.rollback().await;
        let covered: std::collections::BTreeSet<Uuid> = held.into_iter().chain(linked?).collect();
        Ok(ids
            .iter()
            .copied()
            .filter(|id| covered.contains(id))
            .collect())
    }
}

/// The purge handler (PL7 Mail, ADR-0115): the platform's plugin purges call it for `mail`; and
/// the step that clears the purge fence when the plugin is enabled again (the gate opens after
/// it). Mail has no search provider and no Files.
fn register_purge(p: &Platform, deps: &OutreachDeps) {
    p.plugin_purges
        .register(Arc::new(wrapt_outreach::MailPluginPurge::new(
            deps.clone(),
            Arc::new(PrivacyHolds {
                privacy: p.privacy.clone(),
                graph: p.graph.clone(),
                db: p.db.clone(),
            }),
        )));
    let for_enable = deps.clone();
    // Keyed by the plugin id (`mail`), not the module namespace (`outreach`).
    p.plugin_gate.on_enable(
        "mail",
        Arc::new(move |started| {
            let deps = for_enable.clone();
            Box::pin(async move {
                let cx = Ctx::system("outreach.enable", deps.clock.clone());
                // Only a fence set before this enable began: a later purge keeps it.
                wrapt_outreach::clear_purge_fence_before(&deps.db, &cx, started)
                    .await
                    .map_err(|e| e.to_string())
            })
        }),
    );
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    late.outreach.set(build(
        app,
        &late.crm.get(),
        &late.loops.get(),
        &late.campaigns.get(),
    ));
}

/// What Mail adds to the shell: its proposal kind `outreach.send` (an agent's mail draft; class
/// outbound_action) and the proposal gate the draft is filed at.
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    let outreach = late.outreach.get();
    parts.proposals(wrapt_outreach::apply_handlers(&outreach));
    parts.bind(move |_, shell| {
        outreach.gate().set(shell.proposals());
    });
}

/// Feeds the module's registration items to the builder. Registered before the shell, which
/// registers the `outreach.send` handler and binds the proposal gate cell.
fn build(
    app: &mut AppBuilder,
    crm_late: &wrapt_crm::LateCrm,
    loops_late: &super::loops::LoopsLate,
    campaigns_late: &wrapt_campaigns::LateCampaigns,
) -> LateOutreach {
    let late = LateOutreach::new();
    app.module(wrapt_outreach_api::MODULE, wrapt_outreach::SCHEMA)
        .migrations(wrapt_outreach::migrator_spec())
        .graph(wrapt_outreach::module_graph());
    for spec in wrapt_outreach::settings() {
        app.setting(spec);
    }
    app.registry_source_with(|db| wrapt_outreach::registry_source(db.clone()));
    let (l, c, o, m) = (
        late.clone(),
        crm_late.clone(),
        loops_late.clone(),
        campaigns_late.clone(),
    );
    app.routes_with(move |p| wrapt_outreach::routes(deps(p, &l, &c, &o, &m)));
    // The recovery of stale `sending` claims, every five minutes. Job factories run in every
    // process role, so the apply handler and the consumers find the dependencies in workers too.
    let (l, c, o, m) = (
        late.clone(),
        crm_late.clone(),
        loops_late.clone(),
        campaigns_late.clone(),
    );
    app.job_kind_with(move |p| {
        let d = deps(p, &l, &c, &o, &m);
        let _ = l.set(d.clone());
        bind_logs(p, &l, &c, &m);
        register_purge(p, &d);
        wrapt_outreach::sweep_job(d)
    });
    app.schedule(wrapt_outreach::sweep_schedule());
    // Existing drafts, send requests and entities take the first project (ADR-0112, PJ6); Outreach
    // is not switchable, so it reports no adoption.
    app.job_kind_with(|p| wrapt_outreach::project_backfill_job(p.graph.clone()));
    app.schedule(wrapt_outreach::project_backfill_schedule());
    // A rejected, withdrawn or expired `outreach.send` proposal closes its draft.
    app.consumer(wrapt_outreach::draft_consumer(late.clone()));
    // A mail that left is logged on the CRM timeline and, for a partner, in its history.
    app.consumer(wrapt_outreach::mail_log_consumer(late.clone()));
    for tool in wrapt_outreach::mcp_tools(late.clone()) {
        app.mcp_tool(tool);
    }
    // Live lists: `collection:outreach`.
    app.collection(CollectionSpec::new(
        wrapt_outreach_api::COLLECTION,
        wrapt_outreach_api::PREFIX,
    ));
    // The C15 handler: send requests and drafts, with the retention rules. The handler also fills
    // the module's late dependencies, which the apply handler and consumers read.
    let (l, c, o, m) = (
        late.clone(),
        crm_late.clone(),
        loops_late.clone(),
        campaigns_late.clone(),
    );
    app.privacy_with(move |p| {
        let _ = l.set(deps(p, &l, &c, &o, &m));
        bind_logs(p, &l, &c, &m);
        wrapt_outreach::privacy_entry(Arc::new(wrapt_outreach::OutreachPrivacy::new(p.db.clone())))
    });
    late
}
