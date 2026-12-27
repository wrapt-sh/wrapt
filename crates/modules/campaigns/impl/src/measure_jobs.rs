//! The two daily measurement jobs (plan decisions 16 and 18). Both only read campaigns and raise
//! Inbox items; the little they remember (`campaigns.pacing_state`) keeps an alert from being
//! raised twice. They run as the platform and do nothing while the module is switched off.
//!
//! - `campaigns.readouts_due` raises `campaigns.readout_due` to the owner once per campaign and
//!   window when the window is ready and neither taken nor waived. It also raises one
//!   `campaigns.unmapped_answer` item per day to the owner of every live campaign while the
//!   unmapped-answer queue is not empty: a self-report answer belongs to no campaign, so there is
//!   no one owner to tell, and telling every owner on every answer would be noise.
//! - `campaigns.pacing` evaluates every live campaign that has a goal. It raises
//!   `campaigns.pacing_behind` on the transition into `behind` and resolves it on recovery, and
//!   raises `campaigns.guardrail_breached` when a guardrail starts to breach and resolves it when
//!   it recovers. A goal that cannot be measured right now changes no state.

use std::{sync::Arc, time::Duration};

use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsError, PacingLabel, WindowState};
use wrapt_core::id::UserId;
use wrapt_core::principal::Principal;
use wrapt_core::{Ctx, Timestamp};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_shell_api::{InboxDraft, InboxService, PrimaryAction};

use crate::CampaignsDeps;
use crate::inbox::{
    GUARDRAIL_BREACHED, PACING_BEHIND, READOUT_DUE, UNMAPPED_ANSWER, guardrail_key,
    pacing_behind_key, readout_due_key, unmapped_key,
};
use crate::jobs::today;
use crate::lead_repo::{self, PacingState};
use crate::repo;
use crate::service::windows_of;
use crate::service::{Failure, Service, in_tx};

/// Raises `campaigns.readout_due` for ready windows.
pub const READOUTS_DUE: &str = "campaigns.readouts_due";
/// Evaluates pacing and guardrails of live campaigns.
pub const PACING: &str = "campaigns.pacing";

/// A campaign the daily jobs look at.
struct Target {
    id: Uuid,
    key: String,
    owner: Uuid,
}

fn draft(
    type_id: &str,
    owner: Uuid,
    subject: Option<&str>,
    source: &str,
    title: String,
    dedupe: String,
) -> Result<InboxDraft, CampaignsError> {
    Ok(InboxDraft {
        project_id: None,
        type_id: type_id.to_owned(),
        recipients: vec![UserId::from_uuid(owner)],
        subject_ref: subject
            .map(|s| s.parse().map_err(|_| CampaignsError::Unavailable))
            .transpose()?,
        source_ref: Some(source.to_owned()),
        title,
        body_md: String::new(),
        due_at: None,
        group_vars: Default::default(),
        primary_action: PrimaryAction::Open,
        dedupe_key: Some(dedupe),
        test: false,
    })
}

fn window_label(key: &str) -> &'static str {
    match key {
        "launch_30" => "30 days after launch",
        "launch_90" => "90 days after launch",
        "stop_30" => "30 days after the stop",
        "stop_90" => "90 days after the stop",
        _ => "window",
    }
}

fn strings(state: Option<&Value>, field: &str) -> Vec<String> {
    state
        .and_then(|g| g.get(field))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

impl Service {
    fn inbox(&self) -> Result<Arc<dyn InboxService>, Failure> {
        self.deps
            .inbox
            .get()
            .cloned()
            .ok_or_else(|| CampaignsError::Unavailable.into())
    }

    /// The campaigns in `statuses`, oldest first.
    async fn targets(&self, cx: &Ctx, statuses: &[&str]) -> Result<Vec<Target>, Failure> {
        let statuses: Vec<String> = statuses.iter().map(|s| (*s).to_owned()).collect();
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(
            "SELECT id, number, owner_id FROM campaigns.campaign \
             WHERE deleted_at IS NULL AND archived_at IS NULL AND status = ANY($1) \
             ORDER BY number",
        )
        .bind(statuses)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await.map_err(Failure::from)?;
        rows.iter()
            .map(|r| {
                let number: i64 = r.try_get("number")?;
                Ok(Target {
                    id: r.try_get("id")?,
                    key: format!("{}-{number}", wrapt_campaigns_api::PREFIX.as_str()),
                    owner: r.try_get("owner_id")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(Into::into)
    }

    fn jobs_on(&self, cx: &Ctx) -> bool {
        self.deps.settings.is_on(&crate::ENABLED, cx.principal())
    }

    /// Announces every ready, untaken window once; returns how many items were raised.
    pub(crate) async fn run_readouts_due(&self, cx: &Ctx) -> Result<usize, Failure> {
        if !self.jobs_on(cx) {
            return Ok(0);
        }
        let inbox = self.inbox()?;
        let today = today(self.deps.clock.as_ref()).ok_or(CampaignsError::Unavailable)?;
        let mut raised = 0;
        let started = ["live", "paused", "stopped", "completed", "measuring"];
        for t in self.targets(cx, &started).await? {
            let Some(which) = repo::parse_key(&t.key) else {
                continue;
            };
            let mut tx = self.begin(cx).await?;
            let row = match repo::read_campaign(&mut tx, &Principal::system(), which, false).await {
                Ok(row) => row,
                Err(Failure::Error(CampaignsError::NotFound)) => {
                    tx.rollback().await.map_err(Failure::from)?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let rows = repo::readouts(&mut tx, row.id).await?;
            let state = lead_repo::pacing_state(&mut tx, row.id).await?;
            tx.rollback().await.map_err(Failure::from)?;
            let mut state = state.unwrap_or(PacingState {
                label: "no_data".to_owned(),
                alerted_at: None,
                guardrail: json!({}),
            });
            let mut announced = strings(Some(&state.guardrail), "readouts");
            let mut changed = false;
            for w in windows_of(&row, &rows, today) {
                if w.state != WindowState::Ready {
                    continue;
                }
                // The base date is part of the mark: a window whose base moved is a new reason.
                let mark = format!("{}:{}", w.key.as_str(), w.from);
                if announced.contains(&mark) {
                    continue;
                }
                inbox
                    .raise(
                        cx,
                        draft(
                            READOUT_DUE,
                            t.owner,
                            Some(&t.key),
                            READOUTS_DUE,
                            format!(
                                "The readout of {} for {} is ready",
                                t.key,
                                window_label(w.key.as_str())
                            ),
                            readout_due_key(t.id, w.key.as_str()),
                        )?,
                    )
                    .await
                    .map_err(|_| CampaignsError::Unavailable)?;
                announced.push(mark);
                changed = true;
                raised += 1;
            }
            if changed {
                state.guardrail = match state.guardrail {
                    Value::Object(mut m) => {
                        m.insert("readouts".to_owned(), json!(announced));
                        Value::Object(m)
                    }
                    _ => json!({"readouts": announced}),
                };
                let id = t.id;
                in_tx(&self.deps.db, cx, move |tx| {
                    let state = state.clone();
                    Box::pin(async move { lead_repo::save_pacing_state(tx, id, &state).await })
                })
                .await?;
            }
        }
        raised += self.raise_unmapped(cx, inbox.as_ref()).await?;
        Ok(raised)
    }

    /// One item per owner of a live campaign while answers wait in the unmapped queue.
    async fn raise_unmapped(&self, cx: &Ctx, inbox: &dyn InboxService) -> Result<usize, Failure> {
        let mut tx = self.begin(cx).await?;
        let open = lead_repo::unmapped_open(&mut tx).await?;
        tx.rollback().await.map_err(Failure::from)?;
        if open.is_empty() {
            return Ok(0);
        }
        let mut owners: Vec<Uuid> = self
            .targets(cx, &["live"])
            .await?
            .into_iter()
            .map(|t| t.owner)
            .collect();
        owners.sort_unstable();
        owners.dedup();
        let title = format!(
            "{} self-reported answer{} match no campaign",
            open.len(),
            if open.len() == 1 { "" } else { "s" }
        );
        for owner in &owners {
            inbox
                .raise(
                    cx,
                    draft(
                        UNMAPPED_ANSWER,
                        *owner,
                        None,
                        READOUTS_DUE,
                        title.clone(),
                        unmapped_key(*owner),
                    )?,
                )
                .await
                .map_err(|_| CampaignsError::Unavailable)?;
        }
        Ok(owners.len())
    }

    /// Evaluates every live campaign with a goal; returns how many alerts were raised.
    pub(crate) async fn run_pacing(&self, cx: &Ctx) -> Result<usize, Failure> {
        if !self.jobs_on(cx) {
            return Ok(0);
        }
        let inbox = self.inbox()?;
        let now = self.deps.clock.now();
        let mut raised = 0;
        let mut failed = false;
        for t in self.targets(cx, &["live"]).await? {
            match self.pace_one(cx, inbox.as_ref(), &t, now).await {
                Ok(n) => raised += n,
                // One campaign's failure must not hide the others' alerts; the run retries.
                Err(_) => failed = true,
            }
        }
        if failed {
            return Err(CampaignsError::Unavailable.into());
        }
        Ok(raised)
    }

    async fn pace_one(
        &self,
        cx: &Ctx,
        inbox: &dyn InboxService,
        t: &Target,
        now: Timestamp,
    ) -> Result<usize, Failure> {
        let Some(check) = self.pacing_check(cx, &t.key).await? else {
            return Ok(0);
        };
        let id = t.id;
        let before = in_tx(&self.deps.db, cx, move |tx| {
            Box::pin(async move { lead_repo::pacing_state(tx, id).await })
        })
        .await?;
        let was_behind = before.as_ref().is_some_and(|s| s.label == "behind");
        let was_breached = strings(before.as_ref().map(|s| &s.guardrail), "breached");
        let mut raised = 0;
        let behind = check.label == PacingLabel::Behind;
        let mut alerted_at = before.as_ref().and_then(|s| s.alerted_at);
        if behind && !was_behind {
            inbox
                .raise(
                    cx,
                    draft(
                        PACING_BEHIND,
                        t.owner,
                        Some(&t.key),
                        PACING,
                        format!("{} is behind its goal pace", t.key),
                        pacing_behind_key(t.id),
                    )?,
                )
                .await
                .map_err(|_| CampaignsError::Unavailable)?;
            alerted_at = Some(now);
            raised += 1;
        } else if was_behind && !behind {
            inbox
                .resolve(cx, PACING_BEHIND, &pacing_behind_key(t.id))
                .await
                .map_err(|_| CampaignsError::Unavailable)?;
        }
        // A guardrail whose figures are unknown keeps its last state.
        let mut breached: Vec<String> = Vec::new();
        for g in &check.guardrails {
            let unknown = g.current.is_none() || g.baseline.is_none();
            let was = was_breached.contains(&g.metric_key);
            if g.breached || (unknown && was) {
                breached.push(g.metric_key.clone());
            }
            if g.breached && !was {
                inbox
                    .raise(
                        cx,
                        draft(
                            GUARDRAIL_BREACHED,
                            t.owner,
                            Some(&t.key),
                            PACING,
                            format!("A guardrail of {} is breached: {}", t.key, g.metric_key),
                            guardrail_key(t.id, &g.metric_key),
                        )?,
                    )
                    .await
                    .map_err(|_| CampaignsError::Unavailable)?;
                raised += 1;
            }
        }
        for old in &was_breached {
            if !breached.contains(old) {
                inbox
                    .resolve(cx, GUARDRAIL_BREACHED, &guardrail_key(t.id, old))
                    .await
                    .map_err(|_| CampaignsError::Unavailable)?;
            }
        }
        let mut guardrail = before
            .as_ref()
            .and_then(|s| s.guardrail.as_object().cloned())
            .unwrap_or_default();
        guardrail.insert("breached".to_owned(), json!(breached));
        let state = PacingState {
            label: check.label.as_str().to_owned(),
            alerted_at,
            guardrail: Value::Object(guardrail),
        };
        in_tx(&self.deps.db, cx, move |tx| {
            let state = state.clone();
            Box::pin(async move { lead_repo::save_pacing_state(tx, id, &state).await })
        })
        .await?;
        Ok(raised)
    }
}

struct Daily {
    service: Service,
    kind: &'static str,
}

impl JobHandler for Daily {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(self.kind, self.service.deps.clock.clone());
            crate::fence::snooze_if_set(&self.service.deps.db, &cx).await?;
            let work = async {
                if self.kind == READOUTS_DUE {
                    self.service.run_readouts_due(&cx).await
                } else {
                    self.service.run_pacing(&cx).await
                }
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => result
                    .map(|_| ())
                    .map_err(|_| JobError::retryable("the measurement alerts could not be raised")),
            }
        })
    }
}

fn daily(deps: CampaignsDeps, kind: &'static str) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Daily {
            service: Service::new(deps),
            kind,
        }),
    )
}

/// `campaigns.readouts_due`.
#[must_use]
pub fn readouts_due_job(deps: CampaignsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    daily(deps, READOUTS_DUE)
}

/// `campaigns.pacing`.
#[must_use]
pub fn pacing_job(deps: CampaignsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    daily(deps, PACING)
}

fn schedule(kind: &'static str, cron: &'static str) -> StaticSchedule {
    StaticSchedule {
        name: kind,
        cron,
        timezone: "UTC",
        kind,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// The daily schedule of the readout reminders: `10 7 * * *` UTC.
#[must_use]
pub fn readouts_due_schedule() -> StaticSchedule {
    schedule(READOUTS_DUE, "10 7 * * *")
}

/// The daily schedule of the pacing run: `20 7 * * *` UTC.
#[must_use]
pub fn pacing_schedule() -> StaticSchedule {
    schedule(PACING, "20 7 * * *")
}
