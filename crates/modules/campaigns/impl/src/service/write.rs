//! Create, read, patch and delete of campaigns.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    Campaign, CampaignCreatedV1, CampaignDeletedV1, CampaignPatch, CampaignStatus, CampaignType,
    CampaignUpdatedV1, CampaignsError, CreateCampaign, Direction, FieldChange, GoalModel,
    GoalSetV1, Money, PREFIX, SetGoal, Visibility, WriteOutcome,
};
use wrapt_core::{Ctx, Date, FieldError, Version, id::UserId};
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity};

use super::{
    Failure, Service, in_tx, invalid, is_admin, is_agent, next_version, require_row, role_of,
    unavailable,
};
use crate::agent::{self, Class};
use crate::events::{diff, facets};
use crate::lead_repo;
use crate::repo::{self, CampaignRow, GoalRow, Which};
use crate::slug;

const MAX_NAME: usize = 200;
const MAX_CHANNELS: usize = 20;
const MAX_LINKS: usize = 50;
const MAX_DOC_BYTES: usize = 100_000;
/// The most principals a task (and so a restricted campaign) can have: Tasks' limit.
const MAX_ACL_PRINCIPALS: usize = 100;

pub(crate) fn clean_name(name: &str) -> Result<String, CampaignsError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME {
        return Err(invalid("/name", "The name must be 1 to 200 characters."));
    }
    Ok(name.to_owned())
}

fn clean_channels(channels: &[String]) -> Result<Vec<String>, CampaignsError> {
    let mut out: Vec<String> = Vec::new();
    for c in channels {
        let c = c.trim();
        if c.is_empty() || c.chars().count() > 50 {
            return Err(invalid(
                "/channels",
                "A channel must be 1 to 50 characters.",
            ));
        }
        if !out.iter().any(|o| o == c) {
            out.push(c.to_owned());
        }
    }
    if out.len() > MAX_CHANNELS {
        return Err(invalid("/channels", "At most 20 channels."));
    }
    Ok(out)
}

pub(crate) fn money(m: &Money, pointer: &str) -> Result<(i64, String), CampaignsError> {
    let ok = m.currency.len() == 3 && m.currency.bytes().all(|b| b.is_ascii_uppercase());
    if !ok || m.amount_minor < 0 {
        return Err(invalid(
            pointer,
            "An amount is a non-negative number of minor units with a three-letter currency.",
        ));
    }
    Ok((m.amount_minor, m.currency.clone()))
}

fn clean_audience(a: &str) -> Result<String, CampaignsError> {
    if a.chars().count() > 2000 {
        return Err(invalid(
            "/audience",
            "The audience is at most 2000 characters.",
        ));
    }
    Ok(a.trim().to_owned())
}

fn check_doc(v: &Value, pointer: &str) -> Result<(), CampaignsError> {
    if !v.is_object() || v.to_string().len() > MAX_DOC_BYTES {
        return Err(invalid(
            pointer,
            "The description is a document object under 100 KB.",
        ));
    }
    Ok(())
}

fn clean_links(links: &[wrapt_campaigns_api::CampaignLink]) -> Result<Value, CampaignsError> {
    if links.len() > MAX_LINKS {
        return Err(invalid("/links", "At most 50 links."));
    }
    for l in links {
        let url_ok = (l.url.starts_with("https://") || l.url.starts_with("http://"))
            && l.url.len() <= 2048
            && !l.url.chars().any(char::is_whitespace);
        let title_ok = !l.title.trim().is_empty() && l.title.chars().count() <= 200;
        if !url_ok || !title_ok {
            return Err(invalid(
                "/links",
                "A link needs an http or https address and a title of 1 to 200 characters.",
            ));
        }
    }
    serde_json::to_value(links).map_err(unavailable)
}

fn check_dates(start: Option<Date>, end: Option<Date>) -> Result<(), CampaignsError> {
    match (start, end) {
        (Some(s), Some(e)) if e < s => {
            Err(invalid("/end", "The end date is before the start date."))
        }
        _ => Ok(()),
    }
}

/// The principals of a restricted campaign: the owner and the team.
fn principals(visibility: Visibility, owner: Uuid, team: &[Uuid]) -> Vec<Uuid> {
    if visibility == Visibility::Org {
        return Vec::new();
    }
    let mut p = vec![owner];
    p.extend(team.iter().filter(|t| **t != owner));
    p
}

fn graph_acl(row: &CampaignRow) -> Result<Acl, CampaignsError> {
    Ok(Acl {
        visibility: wrapt_authz::Visibility::parse(&row.visibility)
            .ok_or_else(|| unavailable("visibility"))?,
        principals: row.acl_principals.clone(),
        data_class: None,
    })
}

/// A goal body, validated against the catalog by the caller.
pub(crate) fn goal_defaults(g: &SetGoal) -> Result<(GoalModel, Direction, i32), CampaignsError> {
    if !g.target.is_finite() {
        return Err(invalid("/goal/target", "The target must be a number."));
    }
    let window = g.window_days.unwrap_or(30);
    if window != 30 && window != 90 {
        return Err(invalid("/goal/window_days", "The window is 30 or 90 days."));
    }
    if g.lookback_days.is_some_and(|l| !(1..=180).contains(&l)) {
        return Err(CampaignsError::LookbackOutOfRange);
    }
    let bad_curve = g.curve.as_ref().is_some_and(|c| {
        c.weekly_weights.is_empty()
            || c.weekly_weights.len() > 53
            || c.weekly_weights.iter().any(|w| !w.is_finite() || *w < 0.0)
            || c.weekly_weights.iter().all(|w| *w == 0.0)
    });
    if bad_curve {
        return Err(invalid(
            "/goal/curve/weekly_weights",
            "Give one to 53 weights, none negative, at least one above zero.",
        ));
    }
    Ok((
        g.model.unwrap_or(GoalModel::First),
        g.direction.unwrap_or(Direction::Up),
        window,
    ))
}

/// A direct write of an agent (a descriptive edit or a draft) follows its grant's
/// `campaigns:write` policy: only a direct grant writes without review, and the tool layer has
/// already answered `record_only`. Any caller kind may write the direct classes, a loop run
/// included (plan amendment A2). Commitments never come here; they are proposals
/// (`service/gate.rs`).
pub(crate) fn agent_direct(cx: &Ctx) -> Result<(), CampaignsError> {
    match agent::direct_policy(cx)? {
        agent::Direct::Apply => Ok(()),
        agent::Direct::Record => Err(CampaignsError::Forbidden),
    }
}

/// A stale `If-Match` is a version conflict naming the current version.
pub(crate) fn check_version(
    expected: Option<Version>,
    current: Version,
) -> Result<(), CampaignsError> {
    match expected {
        Some(e) if e != current => Err(CampaignsError::VersionConflict { current }),
        _ => Ok(()),
    }
}

/// A creation checked before any row is touched.
#[derive(Clone)]
pub(crate) struct PreparedCreate {
    input: CreateCampaign,
    name: String,
    owner: UserId,
    audience: Option<String>,
    channels: Option<Vec<String>>,
    budget: Option<(i64, String)>,
    explicit_slug: Option<String>,
    #[allow(clippy::type_complexity)]
    goal: Option<(SetGoal, GoalModel, Direction, i32, crate::ports::MetricInfo)>,
    links: Vec<super::links::PreparedLink>,
    /// The project the campaign is created in (ADR-0112).
    project: Uuid,
}

/// A patch checked before any row is touched.
#[derive(Clone)]
pub(crate) struct PreparedPatch {
    patch: CampaignPatch,
    name: Option<String>,
    channels: Option<Vec<String>>,
    audience: Option<String>,
    links: Option<Value>,
    budget: Option<Option<(i64, String)>>,
    team: Option<Vec<Uuid>>,
    not_trackable: Option<Option<String>>,
}

impl Service {
    pub(crate) async fn get_in(&self, cx: &Ctx, key: &str) -> Result<Campaign, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        self.campaign_view(&mut tx, cx, &row).await
    }

    pub(crate) async fn create_in(
        &self,
        cx: &Ctx,
        input: CreateCampaign,
    ) -> Result<Campaign, Failure> {
        self.module_access(cx, Action::Write)?;
        if is_agent(cx) {
            if agent::commitment_in_create(&input) {
                return Err(CampaignsError::CommitmentInCreate.into());
            }
            agent_direct(cx)?;
        }
        let prepared = Arc::new(self.prep_create(cx, input).await?);
        let (s, caller) = (self.clone(), cx.clone());
        let (campaign, row, seeds) = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, prepared) = (s.clone(), caller.clone(), prepared.clone());
            Box::pin(async move {
                let made = s.create_prepared_tx(tx, &cx, &prepared).await?;
                s.record_effect(tx, &cx, || agent::applied_value(&made.0))
                    .await?;
                Ok(made)
            })
        })
        .await?;
        if !seeds.is_empty() {
            self.seed_tasks(cx, &row, &seeds).await;
        }
        Ok(campaign)
    }

    /// Checks a creation before any row is touched: links, name, owner, dates, budget, audience,
    /// channels, description, slug and the goal's metric (read as `cx`).
    pub(crate) async fn prep_create(
        &self,
        cx: &Ctx,
        input: CreateCampaign,
    ) -> Result<PreparedCreate, Failure> {
        let project = self
            .for_create(input.project.as_deref())
            .project(cx, true)
            .await?;
        self.project_writable(cx, Some(project)).await?;
        let links = input
            .links
            .iter()
            .flatten()
            .map(|l| self.prep_link(l))
            .collect::<Result<Vec<_>, _>>()?;
        if links.len() > 20 {
            return Err(invalid("/links", "At most 20 tracked links at creation.").into());
        }
        let name = clean_name(&input.name)?;
        let owner = input
            .owner
            .unwrap_or_else(|| UserId::from_uuid(cx.actor().user_id().as_uuid()));
        self.check_user(owner, "/owner").await?;
        check_dates(input.start, input.end)?;
        let budget = input
            .budget_planned
            .as_ref()
            .map(|m| money(m, "/budget_planned"))
            .transpose()?;
        if let Some((_, currency)) = &budget {
            self.require_company_currency(Some(project), currency, "/budget_planned/currency")
                .await?;
        }
        let audience = input.audience.as_deref().map(clean_audience).transpose()?;
        let channels = input.channels.as_deref().map(clean_channels).transpose()?;
        if let Some(d) = &input.description {
            check_doc(d, "/description")?;
        }
        let explicit_slug = match &input.slug {
            Some(s) if slug::valid(s) => Some(s.clone()),
            Some(_) => {
                return Err(invalid(
                    "/slug",
                    "The slug is 3 to 40 characters of a-z, 0-9 and hyphens.",
                )
                .into());
            }
            None => None,
        };
        let goal = match &input.goal {
            Some(g) => {
                let (model, direction, window) = goal_defaults(g)?;
                let metric = self
                    .deps
                    .metrics
                    .metric(cx, &g.metric_key)
                    .await
                    .map_err(unavailable)?
                    .ok_or(CampaignsError::UnknownMetric)?;
                self.check_measurable(cx, &metric).await?;
                Some((g.clone(), model, direction, window, metric))
            }
            None => None,
        };
        Ok(PreparedCreate {
            input,
            name,
            owner,
            audience,
            channels,
            budget,
            explicit_slug,
            goal,
            links,
            project,
        })
    }

    /// Creates the draft in the caller's transaction.
    pub(crate) async fn create_prepared_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        p: &PreparedCreate,
    ) -> Result<(Campaign, CampaignRow, Vec<String>), Failure> {
        if let Some((_, currency)) = &p.budget {
            lead_repo::lock_money_shared(tx, Some(p.project)).await?;
            self.require_company_currency(Some(p.project), currency, "/budget_planned/currency")
                .await?;
        }
        self.create_tx(
            tx,
            cx,
            &p.input,
            p.name.clone(),
            p.owner,
            p.audience.clone(),
            p.channels.clone(),
            p.budget.clone(),
            p.explicit_slug.clone(),
            p.goal.clone(),
            &p.links,
            p.project,
        )
        .await
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    async fn create_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: &CreateCampaign,
        name: String,
        owner: UserId,
        audience: Option<String>,
        channels: Option<Vec<String>>,
        budget: Option<(i64, String)>,
        explicit_slug: Option<String>,
        goal: Option<(SetGoal, GoalModel, Direction, i32, crate::ports::MetricInfo)>,
        links: &[super::links::PreparedLink],
        project: Uuid,
    ) -> Result<(Campaign, CampaignRow, Vec<String>), Failure> {
        let template = match input.template_id {
            Some(id) => Some(
                repo::template(tx, id)
                    .await?
                    .ok_or_else(|| invalid("/template_id", "The template does not exist."))?,
            ),
            None => None,
        };
        let kind = input
            .campaign_type
            .or_else(|| template.as_ref().and_then(|t| CampaignType::parse(&t.kind)))
            .unwrap_or(CampaignType::Other);
        // Starter tasks come from the chosen template, else from the built-in one of the type.
        let seeds = if input.seed_tasks == Some(true) {
            let source = match &template {
                Some(t) => Some(t.clone()),
                None => repo::built_in_template(tx, kind.as_str()).await?,
            };
            source
                .map(|t| serde_json::from_value::<Vec<String>>(t.milestone_tasks))
                .transpose()
                .map_err(unavailable)?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let channels = match (channels, &template) {
            (Some(c), _) => c,
            (None, Some(t)) => t.channels.clone(),
            (None, None) => Vec::new(),
        };
        let chosen_slug = if let Some(s) = explicit_slug {
            if repo::slug_taken(tx, project, &s, None).await? {
                return Err(CampaignsError::SlugTaken.into());
            }
            s
        } else {
            let base = slug::derive(&name);
            let mut n = 1;
            loop {
                let candidate = slug::candidate(&base, n);
                // The old unique index on the slug stays until PJ8, so a derived slug also avoids
                // the other projects' (an explicit one is the caller's to choose).
                if !repo::slug_taken(tx, project, &candidate, None).await?
                    && !repo::slug_taken_anywhere(tx, &candidate).await?
                {
                    break candidate;
                }
                n += 1;
                if n > 200 {
                    return Err(CampaignsError::SlugTaken.into());
                }
            }
        };
        let visibility = input.visibility.unwrap_or(Visibility::Org);
        let id = Uuid::now_v7();
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let me = cx.actor().user_id().as_uuid();
        let mut row = CampaignRow {
            id,
            number: 0,
            version: Version::INITIAL,
            slug: chosen_slug,
            name,
            kind: kind.as_str().to_owned(),
            status: CampaignStatus::Draft.as_str().to_owned(),
            owner_id: owner.as_uuid(),
            visibility: visibility.as_str().to_owned(),
            acl_principals: principals(visibility, owner.as_uuid(), &[]),
            data_class: None,
            start_date: input.start,
            end_date: input.end,
            budget_planned_minor: budget.as_ref().map(|b| b.0),
            budget_currency: budget.map(|b| b.1),
            audience: audience.unwrap_or_default(),
            channels,
            description: input.description.clone(),
            links: json!([]),
            template_id: template.as_ref().map(|t| t.id),
            launched_at: None,
            stopped_at: None,
            stop_reason: None,
            stop_note: None,
            stop_by: None,
            paused_note: None,
            closed_at: None,
            completed_at: None,
            verdict: None,
            not_trackable_reason: None,
            stop_cancel_pending: false,
            created_at: cx.now(),
            created_by: me,
            created_via: actor.clone(),
            updated_at: cx.now(),
            updated_by: me,
            updated_via: actor,
            deleted_at: None,
            project_id: Some(project),
        };
        let key = self
            .deps
            .graph
            .register_entity_in_project(
                tx,
                NewEntity {
                    id,
                    prefix: PREFIX,
                    title: row.name.clone(),
                    chip_state: Some(row.status.clone()),
                    acl: graph_acl(&row)?,
                },
                Some(project),
            )
            .await?;
        row.number = i64::try_from(key.number()).map_err(unavailable)?;
        repo::insert_campaign(tx, &row).await?;
        let payload = CampaignCreatedV1 {
            number: row.number,
            slug: row.slug.clone(),
            name: row.name.clone(),
            campaign_type: kind,
            status: CampaignStatus::Draft,
            owner_id: row.owner_id,
            visibility,
            start: row.start_date.map(|d| d.to_string()),
            end: row.end_date.map(|d| d.to_string()),
            channels: row.channels.clone(),
            budget_planned_minor: row.budget_planned_minor,
            budget_currency: row.budget_currency.clone(),
            template_id: row.template_id,
        };
        self.emit(
            tx,
            "campaigns.campaign.created",
            &row,
            &payload,
            facets(&row.status, &row.kind),
        )
        .await?;
        if let Some((g, model, direction, window, _metric)) = goal {
            let goal_row = GoalRow {
                version: 1,
                metric_key: g.metric_key.clone(),
                metric_version: None,
                model: model.as_str().to_owned(),
                target: g.target,
                direction: direction.as_str().to_owned(),
                due_date: g.due_date,
                window_days: window,
                lookback_days: self.lookback_of(g.lookback_days),
                curve: g.curve.as_ref().and_then(|c| serde_json::to_value(c).ok()),
                secondary: json!(g.secondary.clone().unwrap_or_default()),
                guardrails: json!(g.guardrails.clone().unwrap_or_default()),
                set_by: me,
                reason: g.reason.clone(),
                set_at: cx.now(),
            };
            repo::insert_goal(tx, id, &goal_row).await?;
            self.emit(
                tx,
                "campaigns.goal.set",
                &row,
                &GoalSetV1 {
                    version: 1,
                    metric_key: g.metric_key,
                    model,
                    target: g.target,
                    due_date: g.due_date.to_string(),
                },
                facets(&row.status, &row.kind),
            )
            .await?;
        }
        for link in links {
            self.insert_prepared_link(tx, cx, &row, link).await?;
        }
        let view = self.campaign_view(tx, cx, &row).await?;
        Ok((view, row, seeds))
    }

    pub(crate) async fn prep_patch(
        &self,
        patch: &CampaignPatch,
    ) -> Result<PreparedPatch, CampaignsError> {
        let name = patch.name.as_deref().map(clean_name).transpose()?;
        let channels = patch.channels.as_deref().map(clean_channels).transpose()?;
        let audience = patch.audience.as_deref().map(clean_audience).transpose()?;
        let links = patch.links.as_deref().map(clean_links).transpose()?;
        let budget = match &patch.budget_planned {
            // The currency is checked against the campaign's project where the budget is stored
            // (`update_tx`), under the project's money lock.
            Some(Some(m)) => Some(Some(money(m, "/budget_planned")?)),
            Some(None) => Some(None),
            None => None,
        };
        if let Some(Some(d)) = &patch.description {
            check_doc(d, "/description")?;
        }
        if let Some(owner) = patch.owner {
            self.check_user(owner, "/owner").await?;
        }
        let team = match &patch.team {
            Some(ids) => {
                let mut out: Vec<Uuid> = Vec::new();
                for id in ids {
                    self.check_user(*id, "/team").await?;
                    if !out.contains(&id.as_uuid()) {
                        out.push(id.as_uuid());
                    }
                }
                Some(out)
            }
            None => None,
        };
        if let Some(Some(r)) = &patch.not_trackable_reason
            && r.chars().count() > 500
        {
            return Err(invalid(
                "/not_trackable_reason",
                "The reason is at most 500 characters.",
            ));
        }
        let not_trackable = patch.not_trackable_reason.as_ref().map(|r| {
            r.as_ref()
                .map(|r| r.trim().to_owned())
                .filter(|r| !r.is_empty())
        });
        if let Some(s) = &patch.slug
            && !slug::valid(s)
        {
            return Err(invalid(
                "/slug",
                "The slug is 3 to 40 characters of a-z, 0-9 and hyphens.",
            ));
        }
        Ok(PreparedPatch {
            patch: patch.clone(),
            name,
            channels,
            audience,
            links,
            budget,
            team,
            not_trackable,
        })
    }

    pub(crate) async fn update_in(
        &self,
        cx: &Ctx,
        key: &str,
        patch: CampaignPatch,
        expected: Option<Version>,
    ) -> Result<WriteOutcome<Campaign>, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let prepared = self.prep_patch(&patch).await?;
        if is_agent(cx) {
            if expected.is_none() {
                return Err(CampaignsError::PreconditionRequired.into());
            }
            // A commitment is a proposal whatever the grant says: it goes
            // through the gate and nothing changes until a person approves it.
            if agent::classify_patch(&patch) == Class::Proposal {
                let proposal = self
                    .propose_commitment(cx, key, Some(&patch), None, expected)
                    .await?;
                return Ok(WriteOutcome::Proposed(proposal));
            }
            agent_direct(cx)?;
        }
        let (s, caller) = (self.clone(), cx.clone());
        let applied = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx) = (s.clone(), caller.clone());
            let prepared = PreparedPatch {
                patch: prepared.patch.clone(),
                name: prepared.name.clone(),
                channels: prepared.channels.clone(),
                audience: prepared.audience.clone(),
                links: prepared.links.clone(),
                budget: prepared.budget.clone(),
                team: prepared.team.clone(),
                not_trackable: prepared.not_trackable.clone(),
            };
            Box::pin(async move {
                let c = s.update_tx(tx, &cx, which, prepared, expected).await?;
                s.record_effect(tx, &cx, || agent::applied_value(&c))
                    .await?;
                Ok(c)
            })
        })
        .await?;
        Ok(WriteOutcome::Applied(applied))
    }

    pub(crate) async fn update_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        p: PreparedPatch,
        expected: Option<Version>,
    ) -> Result<Campaign, Failure> {
        let old = repo::read_campaign(tx, cx.principal(), which, true).await?;
        require_row(cx, Action::Write, &old.guard())?;
        self.project_writable(cx, old.guard().project).await?;
        let old_team = repo::team(tx, old.id).await?;
        if !role_of(cx, &old, &old_team).edits() {
            return Err(CampaignsError::Forbidden.into());
        }
        let status = CampaignStatus::parse(&old.status).ok_or_else(|| unavailable("status"))?;
        if crate::lifecycle::closed_refuses(status, None)
            && !self.budget_alignment(cx, &old, &p.patch).await?
        {
            return Err(CampaignsError::Closed.into());
        }
        check_version(expected, old.version)?;
        let mut r = old.clone();
        let patch = &p.patch;
        if let Some(name) = p.name {
            r.name = name;
        }
        if let Some(kind) = patch.campaign_type {
            if status != CampaignStatus::Draft {
                return Err(invalid(
                    "/type",
                    "The type can change only while the campaign is a draft.",
                )
                .into());
            }
            r.kind = kind.as_str().to_owned();
        }
        if let Some(owner) = patch.owner {
            r.owner_id = owner.as_uuid();
        }
        let team = p.team.map_or(old_team.clone(), |t| {
            t.into_iter().filter(|u| *u != r.owner_id).collect()
        });
        if let Some(start) = patch.start {
            r.start_date = start;
        }
        if let Some(end) = patch.end {
            r.end_date = end;
        }
        check_dates(r.start_date, r.end_date)?;
        if let Some(Some((_, currency))) = &p.budget {
            let project = old.guard().project;
            lead_repo::lock_money_shared(tx, project).await?;
            self.require_company_currency(project, currency, "/budget_planned/currency")
                .await?;
        }
        if let Some(b) = p.budget {
            r.budget_planned_minor = b.as_ref().map(|b| b.0);
            r.budget_currency = b.map(|b| b.1);
        }
        if let Some(a) = p.audience {
            r.audience = a;
        }
        if let Some(c) = p.channels {
            r.channels = c;
        }
        if let Some(d) = &patch.description {
            r.description.clone_from(d);
        }
        if let Some(l) = p.links {
            r.links = l;
        }
        if let Some(v) = patch.visibility {
            r.visibility = v.as_str().to_owned();
        }
        if let Some(n) = p.not_trackable {
            r.not_trackable_reason = n;
        }
        if let Some(s) = &patch.slug
            && *s != old.slug
        {
            if slug::locked(status, repo::had_tracked_link(tx, old.id).await?) {
                return Err(CampaignsError::SlugLocked.into());
            }
            if repo::slug_taken(tx, repo::project_of(old.project_id), s, Some(old.id)).await? {
                return Err(CampaignsError::SlugTaken.into());
            }
            r.slug.clone_from(s);
        }
        let vis = Visibility::parse(&r.visibility).ok_or_else(|| unavailable("visibility"))?;
        r.acl_principals = principals(vis, r.owner_id, &team);
        // The tasks of the campaign take this list, and Tasks holds at most 100 principals:
        // refuse here what the propagation could never apply.
        if r.acl_principals.len() > MAX_ACL_PRINCIPALS {
            return Err(CampaignsError::Invalid(vec![FieldError::new(
                "/team",
                "acl_too_large",
                "A restricted campaign has at most 100 people, the owner included.",
            )])
            .into());
        }

        let mut changes: BTreeMap<String, FieldChange> = BTreeMap::new();
        diff(&mut changes, "name", &old.name, &r.name)?;
        diff(&mut changes, "type", &old.kind, &r.kind)?;
        diff(&mut changes, "owner", &old.owner_id, &r.owner_id)?;
        diff(&mut changes, "team", &old_team, &team)?;
        diff(&mut changes, "start", &old.start_date, &r.start_date)?;
        diff(&mut changes, "end", &old.end_date, &r.end_date)?;
        diff(
            &mut changes,
            "budget_planned",
            &(old.budget_planned_minor, &old.budget_currency),
            &(r.budget_planned_minor, &r.budget_currency),
        )?;
        diff(&mut changes, "audience", &old.audience, &r.audience)?;
        diff(&mut changes, "channels", &old.channels, &r.channels)?;
        // The description is a large document: the event carries its sizes, not its content.
        let description_changed = old.description != r.description;
        let doc_bytes =
            |d: &Option<serde_json::Value>| d.as_ref().map_or(0, |v| v.to_string().len() as u64);
        diff(&mut changes, "links", &old.links, &r.links)?;
        diff(&mut changes, "visibility", &old.visibility, &r.visibility)?;
        diff(&mut changes, "slug", &old.slug, &r.slug)?;
        diff(
            &mut changes,
            "not_trackable_reason",
            &old.not_trackable_reason,
            &r.not_trackable_reason,
        )?;
        if changes.is_empty() && !description_changed {
            return self.campaign_view(tx, cx, &old).await;
        }
        r.version = next_version(old.version)?;
        r.updated_at = cx.now();
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_campaign(tx, &r).await?;
        if changes.contains_key("team") || changes.contains_key("owner") {
            repo::replace_team(tx, r.id, &team, cx.now(), cx.actor().user_id().as_uuid()).await?;
        }
        let acl_changed = r.visibility != old.visibility || r.acl_principals != old.acl_principals;
        if acl_changed {
            // A3: the campaign's tasks follow its access; the job copies it onto them.
            let generation = repo::bump_acl_generation(tx, r.id).await?;
            self.enqueue_acl_job(tx, &r, generation, None).await?;
        }
        if changes.contains_key("name") || acl_changed {
            self.deps
                .graph
                .update_entity(
                    tx,
                    r.id,
                    EntityMetaPatch {
                        title: changes.contains_key("name").then(|| r.name.clone()),
                        chip_state: None,
                        acl: acl_changed.then(|| graph_acl(&r)).transpose()?,
                    },
                )
                .await?;
        }
        self.emit(
            tx,
            "campaigns.campaign.updated",
            &r,
            &CampaignUpdatedV1 {
                changes,
                description_changed,
                description_bytes_before: doc_bytes(&old.description),
                description_bytes_after: doc_bytes(&r.description),
            },
            facets(&r.status, &r.kind),
        )
        .await?;
        self.campaign_view(tx, cx, &r).await
    }

    pub(crate) async fn delete_in(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            return Err(CampaignsError::AgentUnsupported.into());
        }
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx) = (s.clone(), caller.clone());
            Box::pin(async move {
                let old = repo::read_campaign(tx, cx.principal(), which, true).await?;
                require_row(&cx, Action::Write, &old.guard())?;
                s.project_writable(&cx, old.guard().project).await?;
                if !is_admin(&cx) {
                    return Err(CampaignsError::NotAdmin.into());
                }
                check_version(expected, old.version)?;
                let mut r = old.clone();
                r.version = next_version(old.version)?;
                r.deleted_at = Some(cx.now());
                r.updated_at = cx.now();
                r.updated_by = cx.actor().user_id().as_uuid();
                r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
                repo::save_campaign(tx, &r).await?;
                s.deps.graph.delete(tx, r.id).await?;
                s.emit(
                    tx,
                    "campaigns.campaign.deleted",
                    &r,
                    &CampaignDeletedV1 {},
                    facets(&r.status, &r.kind),
                )
                .await?;
                Ok(())
            })
        })
        .await
    }
}
