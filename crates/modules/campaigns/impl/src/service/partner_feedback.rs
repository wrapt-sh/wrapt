//! Partner feedback (plan 3.8 with amendments A4 and A6): a quote from a partner, routed to a
//! task (`TasksService::create` with the campaign as its plain source) or to a page in the
//! product-feedback space. Both routes are replay-safe: the task has a service-level idempotency
//! key, and the page is looked up by its deterministic title before it is made, under the row
//! lock of the feedback.

use serde_json::json;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignsError, FeedbackRoute, FeedbackToTask, NewFeedback, PartnerChange, PartnerEventKind,
    PartnerFeedback,
};
use wrapt_core::Ctx;

use super::gate::AuditOutcome;
use super::partners::{history, payload, trimmed};
use super::tasks::tasks_error;
use super::write::agent_direct;
use super::{
    Failure, Service, in_tx, invalid, is_agent, require_open, require_row, role_of, unavailable,
};
use crate::partner_repo::{self as prepo, FeedbackRow, PartnerRow};
use crate::ports::{FeedbackPage, PortError};
use crate::repo::{self, CampaignRow};
use crate::settings::PRODUCT_FEEDBACK_SPACE;

const MAX_QUOTE: usize = 2000;
const MAX_SOURCE: usize = 500;
const TITLE_QUOTE_TASK: usize = 80;
const TITLE_QUOTE_PAGE: usize = 60;
const TITLE_OUTLET: usize = 60;

/// The first `n` characters of `text` with each run of whitespace made one space.
fn snippet(text: &str, n: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(n)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// The first eight characters of a feedback id.
fn short(id: Uuid) -> String {
    id.to_string().chars().take(8).collect()
}

/// The last eight hex characters of a feedback id: a UUIDv7 starts with a timestamp, so its
/// first characters collide within about a minute and its last ones do not.
fn tail(id: Uuid) -> String {
    let s = id.simple().to_string();
    s[s.len() - 8..].to_owned()
}

/// The title of the product page: deterministic, so a retry finds the page it made.
fn page_title(campaign: &str, f: &FeedbackRow) -> String {
    format!(
        "Feedback {} ({campaign}/{})",
        snippet(&f.quote, TITLE_QUOTE_PAGE),
        tail(f.id)
    )
}

/// The Markdown of the product page: the quote, where it came from, the partner as `P-n`.
fn page_markdown(campaign: &str, p: &PartnerRow, f: &FeedbackRow) -> String {
    let quote: String = f
        .quote
        .lines()
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = format!("{quote}\n\n");
    if !f.source.is_empty() {
        out.push_str(&format!("Source: {}\n\n", f.source));
    }
    out.push_str(&format!(
        "Partner: {}\n\nCampaign: [[{campaign}]]\n",
        p.person_key.as_deref().unwrap_or("an erased partner")
    ));
    out
}

struct Writable {
    campaign: CampaignRow,
    partner: PartnerRow,
    feedback: FeedbackRow,
}

impl Service {
    async fn feedback_dto(&self, f: &FeedbackRow) -> Result<PartnerFeedback, CampaignsError> {
        let users = self.user_refs([f.created_by]).await?;
        Ok(PartnerFeedback {
            id: f.id,
            partner_id: f.partner_id,
            quote: f.quote.clone(),
            source: f.source.clone(),
            task_key: f.task_key.clone(),
            product_feedback: f.product_feedback,
            product_note_key: f.product_note_key.clone(),
            created_by: users
                .get(&f.created_by)
                .cloned()
                .ok_or_else(|| unavailable("user"))?,
            created_at: f.created_at,
        })
    }

    /// The feedback of a partner as a writer sees it, without locks: used before a side effect
    /// outside the transaction.
    async fn writer_view(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        feedback: Uuid,
    ) -> Result<Writable, Failure> {
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let campaign = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Write, &campaign.guard())?;
        let team = repo::team(&mut tx, campaign.id).await?;
        if !role_of(cx, &campaign, &team).edits() {
            return Err(CampaignsError::Forbidden.into());
        }
        require_open(&campaign)?;
        let partner = prepo::partner(&mut tx, campaign.id, id, false)
            .await?
            .ok_or(CampaignsError::NotFound)?;
        let feedback = prepo::feedback_one(&mut tx, partner.id, feedback, false)
            .await?
            .ok_or(CampaignsError::NotFound)?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(Writable {
            campaign,
            partner,
            feedback,
        })
    }

    async fn feedback_add_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        input: NewFeedback,
    ) -> Result<FeedbackRow, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let quote = trimmed(&input.quote, MAX_QUOTE, "/quote")?;
        if quote.is_empty() {
            return Err(invalid("/quote", "Write what the partner said.").into());
        }
        let source = trimmed(
            input.source.as_deref().unwrap_or_default(),
            MAX_SOURCE,
            "/source",
        )?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key) = (s.clone(), caller.clone(), key.clone());
            let (quote, source) = (quote.clone(), source.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let p = s.locked_partner(tx, &campaign, id).await?;
                let row = FeedbackRow {
                    id: Uuid::now_v7(),
                    partner_id: p.id,
                    quote,
                    source,
                    task_key: None,
                    product_feedback: false,
                    product_note_key: None,
                    created_by: cx.actor().user_id().as_uuid(),
                    created_at: cx.now(),
                };
                prepo::insert_feedback(tx, campaign.id, &row).await?;
                prepo::insert_event(
                    tx,
                    p.id,
                    &history(
                        &cx,
                        PartnerEventKind::Feedback,
                        None,
                        None,
                        "Added feedback",
                    ),
                )
                .await?;
                let mut e = payload(&campaign, &p, PartnerChange::FeedbackAdded);
                e.feedback_id = Some(row.id);
                s.emit_partner(tx, &campaign, &e).await?;
                s.record_effect(tx, &cx, || {
                    crate::agent::feedback_value(&campaign.key(), p.id, &row)
                })
                .await?;
                Ok(row)
            })
        })
        .await
    }

    async fn feedback_delete_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        feedback: Uuid,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            return Err(CampaignsError::AgentUnsupported.into());
        }
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key) = (s.clone(), caller.clone(), key.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let p = s.locked_partner(tx, &campaign, id).await?;
                let f = prepo::feedback_one(tx, p.id, feedback, true)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                prepo::delete_feedback(tx, f.id).await?;
                prepo::insert_event(
                    tx,
                    p.id,
                    &history(
                        &cx,
                        PartnerEventKind::Feedback,
                        None,
                        None,
                        "Removed feedback",
                    ),
                )
                .await
            })
        })
        .await
    }

    async fn feedback_task_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        feedback: Uuid,
        input: FeedbackToTask,
    ) -> Result<FeedbackRow, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let w = self.writer_view(cx, key, id, feedback).await?;
        if w.feedback.task_key.is_some() {
            return Ok(w.feedback);
        }
        let title = match input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            Some(t) if t.chars().count() > 255 => {
                return Err(invalid("/title", "The title is too long.").into());
            }
            Some(t) => t.to_owned(),
            None => {
                let who = if w.partner.outlet.trim().is_empty() {
                    w.partner
                        .person_key
                        .clone()
                        .unwrap_or_else(|| "partner".to_owned())
                } else {
                    snippet(&w.partner.outlet, TITLE_OUTLET)
                };
                format!(
                    "Feedback from {who}: {}",
                    snippet(&w.feedback.quote, TITLE_QUOTE_TASK)
                )
            }
        };
        let campaign_key = w.campaign.key();
        let from = w
            .partner
            .person_key
            .as_ref()
            .map_or_else(|| "a partner".to_owned(), |p| format!("partner {p}"));
        let mut body = json!({
            "title": title,
            "type": "dev",
            "source": {"ref": campaign_key},
            "description_md": format!("Feedback {} from {from}, {campaign_key}", short(w.feedback.id)),
            "idempotency_key": format!("campaigns.feedback_task:{}", w.feedback.id),
        });
        if let Some(o) = body.as_object_mut() {
            if is_agent(cx) {
                // A suggestion for the person the agent acts for, not an assignment.
                o.insert("assignee_hint".into(), json!(cx.actor().user_id()));
            } else {
                o.insert("assignee_id".into(), json!(cx.actor().user_id()));
            }
        }
        let create = serde_json::from_value(body).map_err(unavailable)?;
        let tasks = self.tasks_handle()?;
        // The write into Tasks runs inside a fence hold: a purge waits for it to end.
        let hold = self.hold(cx).await?;
        let task = tasks.create(cx, create).await.map_err(tasks_error)?;
        hold.release().await?;
        self.index_task(cx, &w.campaign, &task).await;
        let (s, caller, key, task_key) = (self.clone(), cx.clone(), key.to_owned(), task.key);
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, task_key) = (s.clone(), caller.clone(), key.clone(), task_key.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let p = s.locked_partner(tx, &campaign, id).await?;
                let mut f = prepo::feedback_one(tx, p.id, feedback, true)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                if f.task_key.is_some() {
                    s.record_effect(tx, &cx, || {
                        crate::agent::feedback_value(&campaign.key(), p.id, &f)
                    })
                    .await?;
                    return Ok(f);
                }
                prepo::set_feedback_task(tx, f.id, &task_key).await?;
                f.task_key = Some(task_key);
                s.routed(
                    tx,
                    &cx,
                    &campaign,
                    &p,
                    &f,
                    (FeedbackRoute::Task, "Made a task from feedback"),
                )
                .await?;
                s.record_effect(tx, &cx, || {
                    crate::agent::feedback_value(&campaign.key(), p.id, &f)
                })
                .await?;
                Ok(f)
            })
        })
        .await
    }

    async fn feedback_product_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        feedback: Uuid,
    ) -> Result<FeedbackRow, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        // One transaction holds the feedback row for the whole route (amendment A6): a second
        // caller waits, then sees the page the first one made.
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key) = (s.clone(), caller.clone(), key.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let p = s.locked_partner(tx, &campaign, id).await?;
                let mut f = prepo::feedback_one(tx, p.id, feedback, true)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                if f.product_note_key.is_some() {
                    s.record_effect(tx, &cx, || {
                        crate::agent::feedback_value(&campaign.key(), p.id, &f)
                    })
                    .await?;
                    return Ok(f);
                }
                let campaign_key = campaign.key();
                let title = page_title(&campaign_key, &f);
                let attached = s
                    .deps
                    .notes
                    .attached(&cx, &campaign_key)
                    .await
                    .map_err(|PortError| unavailable("notes"))?;
                let page = match attached.into_iter().find(|a| a.title == title) {
                    Some(found) => found.key,
                    None => {
                        let configured = s.deps.settings.get(&PRODUCT_FEEDBACK_SPACE);
                        let configured = Some(configured.trim()).filter(|c| !c.is_empty());
                        let space = s
                            .deps
                            .notes
                            .find_space(&cx, configured)
                            .await
                            .map_err(|PortError| unavailable("notes"))?
                            .ok_or(CampaignsError::FeedbackSpaceMissing)?;
                        s.deps
                            .notes
                            .create_page(
                                &cx,
                                FeedbackPage {
                                    space,
                                    title,
                                    markdown: page_markdown(&campaign_key, &p, &f),
                                    attach_to: campaign_key.clone(),
                                    idempotency_key: format!("campaigns.feedback_note:{}", f.id),
                                },
                            )
                            .await
                            .map_err(|PortError| unavailable("notes"))?
                    }
                };
                prepo::set_feedback_note(tx, f.id, &page).await?;
                f.product_feedback = true;
                f.product_note_key = Some(page);
                s.routed(
                    tx,
                    &cx,
                    &campaign,
                    &p,
                    &f,
                    (FeedbackRoute::Product, "Sent feedback to the product space"),
                )
                .await?;
                s.record_effect(tx, &cx, || {
                    crate::agent::feedback_value(&campaign.key(), p.id, &f)
                })
                .await?;
                Ok(f)
            })
        })
        .await
    }

    async fn routed(
        &self,
        tx: &mut wrapt_db::Tx,
        cx: &Ctx,
        campaign: &CampaignRow,
        p: &PartnerRow,
        f: &FeedbackRow,
        (route, detail): (FeedbackRoute, &str),
    ) -> Result<(), Failure> {
        prepo::insert_event(
            tx,
            p.id,
            &history(cx, PartnerEventKind::Feedback, None, None, detail),
        )
        .await?;
        let mut e = payload(campaign, p, PartnerChange::FeedbackRouted);
        e.feedback_id = Some(f.id);
        e.route = Some(route);
        self.emit_partner(tx, campaign, &e).await
    }

    async fn feedback_written(
        &self,
        cx: &Ctx,
        action: &str,
        key: &str,
        done: Result<FeedbackRow, Failure>,
    ) -> Result<PartnerFeedback, CampaignsError> {
        let r = match done {
            Ok(row) => self.feedback_dto(&row).await,
            Err(e) => Err(e.into()),
        };
        self.audit_agent(cx, action, Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    pub(super) async fn add_feedback_impl(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        input: NewFeedback,
    ) -> Result<PartnerFeedback, CampaignsError> {
        let done = self.feedback_add_in(cx, key, id, input).await;
        self.feedback_written(cx, "partner_feedback_add", key, done)
            .await
    }

    pub(super) async fn delete_feedback_impl(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        feedback: Uuid,
    ) -> Result<(), CampaignsError> {
        let r = self
            .feedback_delete_in(cx, key, id, feedback)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(
            cx,
            "partner_feedback_delete",
            Some(key),
            AuditOutcome::plain(&r),
        )
        .await;
        r
    }

    pub(super) async fn feedback_to_task_impl(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        feedback: Uuid,
        input: FeedbackToTask,
    ) -> Result<PartnerFeedback, CampaignsError> {
        let done = self.feedback_task_in(cx, key, id, feedback, input).await;
        self.feedback_written(cx, "partner_feedback_task", key, done)
            .await
    }

    pub(super) async fn feedback_to_product_impl(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        feedback: Uuid,
    ) -> Result<PartnerFeedback, CampaignsError> {
        let done = self.feedback_product_in(cx, key, id, feedback).await;
        self.feedback_written(cx, "partner_feedback_product", key, done)
            .await
    }
}
