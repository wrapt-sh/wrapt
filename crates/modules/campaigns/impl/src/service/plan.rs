//! The checks and the draft of a campaign plan (plan decision D8, amendment A1): what an agent's
//! `plan` object must satisfy before it is filed, and when it is approved. Nothing here writes.

use serde_json::{Value, json};
use wrapt_campaigns_api::{CampaignPlan, CreateCampaign};
use wrapt_core::Ctx;

use super::write::PreparedCreate;
use super::{Failure, Service, invalid};
use crate::windows::date_of;

/// The most seed tasks, tracked links and messages one plan carries.
pub(crate) const MAX_TASKS: usize = 30;
pub(crate) const MAX_LINKS: usize = 20;
pub(crate) const MAX_MESSAGES: usize = 30;
const MAX_MESSAGE: usize = 2000;
const MAX_MEASUREMENT: usize = 4000;

fn paragraph(text: &str) -> Value {
    json!({"type": "paragraph", "content": [{"type": "text", "text": text}]})
}

/// The description of the draft: the plan's own document with the messages and the measurement
/// plan appended as paragraphs (the draft has no other place for them).
pub(crate) fn description_of(plan: &CampaignPlan) -> Option<Value> {
    let mut extra: Vec<Value> = Vec::new();
    for m in plan.messages.iter().flatten() {
        extra.push(paragraph(&format!("Message for {}: {}", m.channel, m.text)));
    }
    if let Some(t) = plan
        .measurement_plan
        .as_deref()
        .filter(|t| !t.trim().is_empty())
    {
        extra.push(paragraph(&format!("Measurement plan: {t}")));
    }
    match (&plan.description, extra.is_empty()) {
        (None, true) => None,
        (Some(d), true) => Some(d.clone()),
        (d, false) => {
            let mut doc = d
                .clone()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({"type": "doc", "content": []}));
            if let Some(content) = doc.get_mut("content").and_then(Value::as_array_mut) {
                content.extend(extra);
            } else {
                doc["content"] = Value::Array(extra);
            }
            Some(doc)
        }
    }
}

/// The creation the plan stands for: seed tasks are made apart, through Tasks.
pub(crate) fn create_of(plan: &CampaignPlan) -> CreateCampaign {
    CreateCampaign {
        name: plan.name.clone(),
        campaign_type: plan.campaign_type,
        owner: plan.owner,
        start: plan.start,
        end: plan.end,
        budget_planned: plan.budget_planned.clone(),
        audience: plan.audience.clone(),
        channels: plan.channels.clone(),
        slug: None,
        description: description_of(plan),
        visibility: plan.visibility,
        template_id: None,
        goal: plan.goal.clone(),
        links: plan.links.clone(),
        seed_tasks: None,
        project: plan.project.clone(),
    }
}

impl Service {
    /// Checks a plan without writing: sizes, dates not in the past, the people, the goal's metric
    /// (read as `cx`) and everything a draft creation checks.
    pub(crate) async fn check_plan(
        &self,
        cx: &Ctx,
        plan: &CampaignPlan,
    ) -> Result<PreparedCreate, Failure> {
        let tasks = plan.tasks.as_deref().unwrap_or_default();
        if tasks.len() > MAX_TASKS {
            return Err(invalid("/tasks", "At most 30 tasks in a plan.").into());
        }
        if plan.links.as_deref().unwrap_or_default().len() > MAX_LINKS {
            return Err(invalid("/links", "At most 20 tracked links in a plan.").into());
        }
        let messages = plan.messages.as_deref().unwrap_or_default();
        if messages.len() > MAX_MESSAGES {
            return Err(invalid("/messages", "At most 30 messages in a plan.").into());
        }
        for m in messages {
            if m.channel.trim().is_empty()
                || m.channel.chars().count() > 50
                || m.text.trim().is_empty()
                || m.text.chars().count() > MAX_MESSAGE
            {
                return Err(invalid(
                    "/messages",
                    "A message needs a channel and a text of at most 2000 characters.",
                )
                .into());
            }
        }
        if plan
            .measurement_plan
            .as_deref()
            .is_some_and(|t| t.chars().count() > MAX_MEASUREMENT)
        {
            return Err(invalid(
                "/measurement_plan",
                "The measurement plan is at most 4000 characters.",
            )
            .into());
        }
        let today = date_of(cx.now());
        for (pointer, date) in [
            ("/start", plan.start),
            ("/end", plan.end),
            ("/goal/due_date", plan.goal.as_ref().map(|g| g.due_date)),
        ] {
            if date.is_some_and(|d| d < today) {
                return Err(invalid(pointer, "The date is in the past.").into());
            }
        }
        for t in tasks {
            if t.due_date.is_some_and(|d| d < today) {
                return Err(invalid("/tasks", "A task's due date is in the past.").into());
            }
            let title = t.title.trim();
            if title.is_empty() || title.chars().count() > 255 {
                return Err(invalid("/tasks", "A task title is 1 to 255 characters.").into());
            }
            // The same bound as `create_task_for`, so no campaign exists when a task would fail.
            if t.description
                .as_deref()
                .is_some_and(|d| d.trim().chars().count() > super::tasks::MAX_DESCRIPTION)
            {
                return Err(
                    invalid("/tasks", "A task description is at most 4000 characters.").into(),
                );
            }
            if let Some(a) = t.assignee_id {
                self.check_user(a, "/tasks").await?;
            }
        }
        // An unknown owner, metric, bad link or budget is refused here, with no row touched.
        self.prep_create(cx, create_of(plan)).await
    }
}
