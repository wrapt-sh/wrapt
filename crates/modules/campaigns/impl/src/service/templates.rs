//! Built-in type templates and the starter tasks a template suggests.

use serde_json::json;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignTemplateEditable, CampaignTemplateGoal, CampaignTemplateInput, CampaignTemplatePatch,
    CampaignType, CampaignsError, FunnelStageKey, GoalSuggestion,
};
use wrapt_core::{Ctx, Version};

use super::write::check_version;
use super::{Failure, Service, in_tx, invalid, is_admin, unavailable};
use crate::repo::{self, CampaignRow, TemplateRow};

const MAX_LABEL: usize = 100;
const MAX_CHANNELS: usize = 20;
const MAX_TASKS: usize = 30;
const MAX_ITEM: usize = 200;

/// A list of short texts checked and trimmed: no blank or overlong entry.
fn clean_list(items: &[String], max: usize, pointer: &str) -> Result<Vec<String>, CampaignsError> {
    if items.len() > max {
        return Err(invalid(pointer, &format!("At most {max} entries.")));
    }
    items
        .iter()
        .enumerate()
        .map(|(n, item)| {
            let item = item.trim();
            if item.is_empty() || item.chars().count() > MAX_ITEM {
                Err(invalid(
                    &format!("{pointer}/{n}"),
                    "Each entry is 1 to 200 characters. Do not enter personal data.",
                ))
            } else {
                Ok(item.to_owned())
            }
        })
        .collect()
}

fn clean_label(label: &str) -> Result<String, CampaignsError> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > MAX_LABEL {
        return Err(invalid("/label", "The label is 1 to 100 characters."));
    }
    Ok(label.to_owned())
}

fn clean_emphasis(e: Option<&str>) -> Result<Option<String>, CampaignsError> {
    match e {
        None => Ok(None),
        Some(key) if FunnelStageKey::parse(key).is_some() => Ok(Some(key.to_owned())),
        Some(_) => Err(invalid(
            "/funnel_emphasis",
            "Use a funnel stage: spend, reach, engagement, leads, qualified, pipeline or won.",
        )),
    }
}

pub(crate) fn template_view(t: &TemplateRow) -> Result<CampaignTemplateEditable, CampaignsError> {
    Ok(CampaignTemplateEditable {
        id: t.id,
        campaign_type: CampaignType::parse(&t.kind).ok_or_else(|| unavailable("template type"))?,
        label: t.label.clone(),
        channels: t.channels.clone(),
        goal_suggestion: t
            .goal_suggestion
            .clone()
            .map(serde_json::from_value::<GoalSuggestion>)
            .transpose()
            .map_err(unavailable)?,
        milestone_tasks: serde_json::from_value(t.milestone_tasks.clone()).map_err(unavailable)?,
        sections: serde_json::from_value(t.sections.clone()).map_err(unavailable)?,
        funnel_emphasis: t.funnel_emphasis.clone(),
        built_in: t.built_in,
        version: t.version,
        updated_at: t.updated_at.unwrap_or(t.created_at),
    })
}

impl Service {
    pub(crate) async fn templates_in(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<CampaignTemplateEditable>, Failure> {
        self.module_access(cx, Action::Read)?;
        // Templates are the company's, not a project's; the request still names a project the
        // caller reaches with the module on (ADR-0112).
        self.collection(cx).await?;
        let mut tx = self.begin_read(cx).await?;
        let rows = repo::templates(&mut tx).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let mut out = rows
            .iter()
            .map(template_view)
            .collect::<Result<Vec<_>, _>>()?;
        for t in &mut out {
            if let Some(goal) = t.goal_suggestion.as_mut() {
                goal.measurable = self.suggestion_measurable(cx, &goal.metric_key).await;
            }
        }
        // The rows come built-in first; the sort is stable, so that order holds within a type.
        out.sort_by_key(|t| {
            CampaignType::ALL
                .iter()
                .position(|k| *k == t.campaign_type)
                .unwrap_or(usize::MAX)
        });
        Ok(out)
    }

    /// The goal a template suggests: the metric must be in the catalog; its name is the label.
    async fn goal_json(
        &self,
        cx: &Ctx,
        goal: &CampaignTemplateGoal,
    ) -> Result<serde_json::Value, Failure> {
        let metric = self
            .deps
            .metrics
            .metric(cx, &goal.metric_key)
            .await
            .map_err(unavailable)?
            .ok_or(CampaignsError::UnknownMetric)?;
        Ok(json!({"metric_key": metric.key, "label": metric.name}))
    }

    /// The view of a stored template, its suggestion marked measurable or not.
    async fn template_out(
        &self,
        cx: &Ctx,
        row: &TemplateRow,
    ) -> Result<CampaignTemplateEditable, Failure> {
        let mut out = template_view(row)?;
        if let Some(goal) = out.goal_suggestion.as_mut() {
            goal.measurable = self.suggestion_measurable(cx, &goal.metric_key).await;
        }
        Ok(out)
    }

    fn require_template_admin(&self, cx: &Ctx) -> Result<(), CampaignsError> {
        if is_admin(cx) {
            Ok(())
        } else {
            Err(CampaignsError::NotAdmin)
        }
    }

    pub(crate) async fn create_template_in(
        &self,
        cx: &Ctx,
        input: CampaignTemplateInput,
    ) -> Result<CampaignTemplateEditable, Failure> {
        self.enabled(cx)?;
        self.require_template_admin(cx)?;
        let label = clean_label(&input.label)?;
        let channels = clean_list(&input.channels, MAX_CHANNELS, "/channels")?;
        let tasks = clean_list(&input.milestone_tasks, MAX_TASKS, "/milestone_tasks")?;
        let sections = clean_list(&input.sections, usize::MAX, "/sections")?;
        let emphasis = clean_emphasis(input.funnel_emphasis.as_deref())?;
        let goal = match &input.goal_suggestion {
            Some(g) => Some(self.goal_json(cx, g).await?),
            None => None,
        };
        let row = TemplateRow {
            id: Uuid::now_v7(),
            kind: input.campaign_type.as_str().to_owned(),
            label,
            channels,
            goal_suggestion: goal,
            milestone_tasks: json!(tasks),
            sections: json!(sections),
            built_in: false,
            funnel_emphasis: emphasis,
            version: 1,
            created_at: cx.now(),
            updated_at: Some(cx.now()),
        };
        let by = cx.actor().user_id().as_uuid();
        let stored = row.clone();
        in_tx(&self.deps.db, cx, move |tx| {
            let stored = stored.clone();
            Box::pin(async move { repo::insert_template(tx, &stored, by).await })
        })
        .await?;
        tracing::info!(template = %row.id, "a campaign template was created");
        self.template_out(cx, &row).await
    }

    pub(crate) async fn update_template_in(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: CampaignTemplatePatch,
        expected: Option<Version>,
    ) -> Result<CampaignTemplateEditable, Failure> {
        self.enabled(cx)?;
        self.require_template_admin(cx)?;
        // The checks that need no row come first; the catalog lookup runs outside the lock.
        let label = patch.label.as_deref().map(clean_label).transpose()?;
        let channels = patch
            .channels
            .as_deref()
            .map(|c| clean_list(c, MAX_CHANNELS, "/channels"))
            .transpose()?;
        let tasks = patch
            .milestone_tasks
            .as_deref()
            .map(|t| clean_list(t, MAX_TASKS, "/milestone_tasks"))
            .transpose()?;
        let sections = patch
            .sections
            .as_deref()
            .map(|s| clean_list(s, usize::MAX, "/sections"))
            .transpose()?;
        let emphasis = match &patch.funnel_emphasis {
            Some(e) => Some(clean_emphasis(e.as_deref())?),
            None => None,
        };
        let goal = match &patch.goal_suggestion {
            Some(Some(g)) => Some(Some(self.goal_json(cx, g).await?)),
            Some(None) => Some(None),
            None => None,
        };
        let kind = patch.campaign_type;
        let (at, by) = (cx.now(), cx.actor().user_id().as_uuid());
        let saved = in_tx(&self.deps.db, cx, move |tx| {
            let (label, channels, tasks, sections, emphasis, goal) = (
                label.clone(),
                channels.clone(),
                tasks.clone(),
                sections.clone(),
                emphasis.clone(),
                goal.clone(),
            );
            Box::pin(async move {
                let mut row = repo::template_for_update(tx, id)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                if kind.is_some_and(|k| k.as_str() != row.kind) {
                    return Err(invalid("/type", "The type of a template cannot change.").into());
                }
                let current = Version::try_from(i64::from(row.version)).map_err(unavailable)?;
                check_version(expected, current)?;
                if let Some(label) = label {
                    row.label = label;
                }
                if let Some(channels) = channels {
                    row.channels = channels;
                }
                if let Some(tasks) = tasks {
                    row.milestone_tasks = json!(tasks);
                }
                if let Some(sections) = sections {
                    row.sections = json!(sections);
                }
                if let Some(emphasis) = emphasis {
                    row.funnel_emphasis = emphasis;
                }
                if let Some(goal) = goal {
                    row.goal_suggestion = goal;
                }
                row.version = row
                    .version
                    .checked_add(1)
                    .ok_or_else(|| unavailable("version"))?;
                row.updated_at = Some(at);
                repo::save_template(tx, &row, at, by).await?;
                Ok(row)
            })
        })
        .await?;
        tracing::info!(template = %saved.id, "a campaign template was edited");
        self.template_out(cx, &saved).await
    }

    pub(crate) async fn delete_template_in(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        self.require_template_admin(cx)?;
        in_tx(&self.deps.db, cx, move |tx| {
            Box::pin(async move {
                let row = repo::template_for_update(tx, id)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                let current = Version::try_from(i64::from(row.version)).map_err(unavailable)?;
                check_version(expected, current)?;
                if row.built_in {
                    return Err(CampaignsError::TemplateBuiltIn.into());
                }
                if repo::template_in_use(tx, id).await? {
                    return Err(CampaignsError::TemplateInUse.into());
                }
                repo::delete_template(tx, id).await
            })
        })
        .await?;
        tracing::info!(template = %id, "a campaign template was deleted");
        Ok(())
    }

    /// Whether a template's suggested metric can be a goal now: it is in the catalog and has the
    /// attribution shape. A lookup that fails counts as not measurable, so the dialog leaves the
    /// goal for after the draft exists.
    async fn suggestion_measurable(&self, cx: &Ctx, key: &str) -> bool {
        match self.deps.metrics.metric(cx, key).await {
            Ok(Some(metric)) => self.check_measurable(cx, &metric).await.is_ok(),
            _ => false,
        }
    }

    /// Creates the template's suggested tasks for a campaign that was just committed. Each is a
    /// suggestion with the campaign as its source and, being a marketing task, the campaign slug
    /// in `custom.campaign`. A task that cannot be created is logged and skipped: the campaign
    /// exists, and the idempotency key keeps a retry from duplicating the others.
    pub(crate) async fn seed_tasks(&self, cx: &Ctx, row: &CampaignRow, titles: &[String]) {
        // Without Tasks there are no starter tasks: the campaign exists and is complete.
        let Some(tasks) = self.deps.tasks.get() else {
            tracing::info!("starter tasks skipped: the tasks module is not enabled");
            return;
        };
        for (n, title) in titles.iter().enumerate() {
            let input = json!({
                "mode": "suggest",
                "title": title,
                "type": "mkt",
                "project": crate::repo::project_of(row.project_id).to_string(),
                "source": {"ref": row.key()},
                "custom": {"campaign": row.slug},
                "idempotency_key": format!("campaigns.seed:{}:{n}", row.id),
            });
            match serde_json::from_value(input) {
                Ok(create) => match tasks.create(cx, create).await {
                    Ok(task) => self.index_task(cx, row, &task).await,
                    Err(_) => tracing::warn!("a starter task could not be created"),
                },
                Err(_) => tracing::warn!("a starter task was malformed"),
            }
        }
    }
}
