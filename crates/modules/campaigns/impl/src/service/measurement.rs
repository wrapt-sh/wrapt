//! Measuring a campaign (CM3a, plan decisions 3, 4, 11, 13, 14 and 16): goal progress through
//! the evaluator, the retraction correction through the touch reader, pacing, the figures from
//! the lead list, coverage, secondary metrics and guardrails, impact and the funnel. Every
//! analytics failure degrades the figure to "unknown"; a measurement never fails because a
//! dependency did. Ports are called outside any transaction.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignsError, Coverage, CoverageEvents, CoveragePersons, CurveKind, Direction, Funnel,
    FunnelLink, FunnelStage, FunnelStageKey, GoalCurve, GoalModel, GoalProgress, GoalState,
    GuardrailMetric, Impact, Measurement, Money, Pacing, PacingThresholds, PipelinePerSpend,
    SecondaryMetric, VerdictComputed, Views, WindowKey,
};
use wrapt_core::{Ctx, Timestamp};

use super::{Failure, Service, require_row};
use crate::funnel as funnel_rules;
use crate::lead_repo::{self, LeadRow};
use crate::leads::{self, Totals};
use crate::measure;
use crate::pacing::{self, Curve, PacingInput, Thresholds};
use crate::ports::{ConversionFigures, GoalInput, TouchedPerson};
use crate::repo::{self, CampaignRow, GoalRow, LinkRow};
use crate::settings::{GUARDRAIL_TOLERANCE_PCT, PACING_AHEAD_PCT, PACING_BEHIND_PCT};
use crate::verdict;
use crate::windows::date_of;

const NOTE: &str = "influenced counts are not additive across campaigns";

/// What a measurement reads from the database, in one short transaction.
pub(crate) struct Inputs {
    pub(crate) row: CampaignRow,
    pub(crate) goal: Option<GoalRow>,
    pub(crate) leads: Vec<LeadRow>,
    pub(crate) pauses: Vec<(Timestamp, Option<Timestamp>)>,
    pub(crate) annotation: Option<Uuid>,
    pub(crate) spend: Vec<Money>,
    pub(crate) links: Vec<LinkRow>,
}

/// The value of a goal over a range, corrected for retractions.
pub(crate) struct GoalEval {
    pub(crate) raw: Option<f64>,
    pub(crate) value: Option<f64>,
    pub(crate) data_through: Option<Timestamp>,
    pub(crate) reason: Option<String>,
    pub(crate) touched: Option<Vec<TouchedPerson>>,
    pub(crate) corrections: i64,
    pub(crate) conversions: Option<ConversionFigures>,
}

/// The goal side of a measurement: what the headline, pacing and the snapshot share.
pub(crate) struct GoalPart {
    pub(crate) progress: Option<GoalProgress>,
    pub(crate) pacing: Option<Pacing>,
    pub(crate) eval: Option<GoalEval>,
    pub(crate) totals: Totals,
}

/// The state the pacing job compares with what it last saw.
pub(crate) struct PacingCheck {
    pub(crate) label: wrapt_campaigns_api::PacingLabel,
    pub(crate) guardrails: Vec<GuardrailMetric>,
}

/// The numbers a readout freezes.
#[derive(Clone)]
pub(crate) struct Frozen {
    pub(crate) numbers: Value,
    pub(crate) data_through: Option<Timestamp>,
    pub(crate) draft_verdict: Option<Value>,
}

#[derive(Deserialize)]
struct SideEntry {
    metric_key: String,
    #[serde(default)]
    metric_version: Option<i32>,
    #[serde(default)]
    direction: Option<Direction>,
    #[serde(default)]
    tolerance_pct: Option<f64>,
}

fn entries(v: &Value) -> Vec<SideEntry> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| serde_json::from_value::<SideEntry>(e.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn model_of(goal: &GoalRow) -> GoalModel {
    GoalModel::parse(&goal.model).unwrap_or(GoalModel::First)
}

fn lookback(goal: &GoalRow) -> u32 {
    u32::try_from(goal.lookback_days)
        .unwrap_or(90)
        .clamp(1, 180)
}

impl Service {
    /// Reads what a measurement needs and checks the caller may read the campaign.
    pub(crate) async fn load_inputs(&self, cx: &Ctx, key: &str) -> Result<Inputs, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        let goal = repo::current_goal(&mut tx, row.id).await?;
        let leads = lead_repo::lead_rows(&mut tx, row.id).await?;
        let pauses = lead_repo::pauses(&mut tx, row.id).await?;
        let annotation = lead_repo::annotation_id(&mut tx, row.id).await?;
        // Only the company currency counts; rows in another one are left out, never converted.
        let spend = super::spend::company_spend(
            repo::spend_totals(&mut tx, row.id).await?,
            &self.company_currency(row.guard().project).await?,
        )
        .into_iter()
        .collect();
        let links = repo::links(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(Inputs {
            row,
            goal,
            leads,
            pauses,
            annotation,
            spend,
            links,
        })
    }

    fn goal_input(inp: &Inputs, goal: &GoalRow, from: Timestamp, to: Timestamp) -> GoalInput {
        GoalInput {
            slug: inp.row.slug.clone(),
            metric_key: goal.metric_key.clone(),
            metric_version: goal.metric_version,
            model: model_of(goal),
            from,
            to,
            lookback_days: lookback(goal),
        }
    }

    /// The goal's value over `from..to`, less the people whose automatic link was retracted.
    pub(crate) async fn eval_goal(
        &self,
        cx: &Ctx,
        inp: &Inputs,
        goal: &GoalRow,
        from: Timestamp,
        to: Timestamp,
    ) -> GoalEval {
        let input = Self::goal_input(inp, goal, from, to);
        let model = model_of(goal);
        let mut out = GoalEval {
            raw: None,
            value: None,
            data_through: None,
            reason: None,
            touched: None,
            corrections: 0,
            conversions: None,
        };
        match self.deps.evaluator.evaluate(cx, &input).await {
            Err(_) => {
                out.reason = Some("unavailable".to_owned());
                return out;
            }
            Ok(v) => {
                out.raw = v.value;
                out.data_through = v.data_through;
                out.reason = v.unmeasured_reason;
                out.conversions = v.conversions;
            }
        }
        if out.reason.is_some() || model == GoalModel::Observational {
            out.value = out.raw;
            return out;
        }
        // The membership read serves the retraction correction, the lead list and the coverage.
        let suppressed = measure::suppressed_people(&inp.leads);
        match self.deps.touches.persons_touched(cx, &input).await {
            Ok(people) => {
                out.corrections = measure::correction(model, &people, &suppressed);
                out.touched = Some(people);
            }
            // A retraction that cannot be corrected would leave the raw value standing as a
            // measured one: no value, so no computed verdict (the closer must say `met`).
            Err(_) if !suppressed.is_empty() => {
                out.reason = Some("membership_unavailable".to_owned());
                return out;
            }
            Err(_) => {}
        }
        let taken = f64::from(i32::try_from(out.corrections).unwrap_or(i32::MAX));
        out.value = out.raw.map(|v| (v - taken).max(0.0));
        out
    }

    fn curve_of(goal: &GoalRow) -> (Curve, CurveKind) {
        match goal
            .curve
            .clone()
            .and_then(|c| serde_json::from_value::<GoalCurve>(c).ok())
        {
            Some(c) if !c.weekly_weights.is_empty() => {
                (Curve::Weekly(c.weekly_weights), CurveKind::Weekly)
            }
            _ => (Curve::Linear, CurveKind::Linear),
        }
    }

    fn pacing_of(
        &self,
        inp: &Inputs,
        goal: &GoalRow,
        current: Option<f64>,
        now: Timestamp,
    ) -> Option<Pacing> {
        let launched = inp.row.launched_at?;
        let (curve, kind) = Self::curve_of(goal);
        let thresholds = Thresholds {
            ahead_pct: f64::from(self.deps.settings.get(&PACING_AHEAD_PCT)),
            behind_pct: f64::from(self.deps.settings.get(&PACING_BEHIND_PCT)),
        };
        let paused: Vec<(i64, Option<i64>)> = inp
            .pauses
            .iter()
            .map(|(from, to)| {
                (
                    measure::day_number(date_of(*from)),
                    to.map(|t| measure::day_number(date_of(t))),
                )
            })
            .collect();
        let r = pacing::pace(&PacingInput {
            launched: measure::day_number(date_of(launched)),
            due: measure::day_number(goal.due_date),
            today: measure::day_number(date_of(now)),
            paused: &paused,
            target: goal.target,
            current,
            direction: Direction::parse(&goal.direction).unwrap_or(Direction::Up),
            curve: &curve,
            thresholds,
        });
        Some(Pacing {
            label: r.label,
            expected_today: r.expected_today,
            current: r.current,
            ratio: r.ratio,
            forecast: r.forecast,
            forecast_label: "projection".to_owned(),
            thresholds: PacingThresholds {
                ahead_pct: thresholds.ahead_pct,
                behind_pct: thresholds.behind_pct,
            },
            curve: kind,
            paused_days: r.paused_days,
        })
    }

    /// Goal progress, pacing and the lead totals; never fails on a dependency.
    pub(crate) async fn goal_part(&self, cx: &Ctx, inp: &Inputs) -> GoalPart {
        self.goal_part_to(cx, inp, cx.now()).await
    }

    /// [`Service::goal_part`] over the launch to `now`: a readout window's snapshot ends at the
    /// window's end, not today (plan decision 11).
    pub(crate) async fn goal_part_to(&self, cx: &Ctx, inp: &Inputs, now: Timestamp) -> GoalPart {
        let links = measure::links_in(&inp.leads);
        let Some(goal) = &inp.goal else {
            return GoalPart {
                progress: None,
                pacing: None,
                eval: None,
                totals: leads::totals(&[], &links),
            };
        };
        let name = match self.deps.metrics.metric(cx, &goal.metric_key).await {
            Ok(Some(m)) => m.name,
            _ => goal.metric_key.clone(),
        };
        let model = model_of(goal);
        let eval = match inp.row.launched_at {
            Some(launched) => Some(self.eval_goal(cx, inp, goal, launched, now).await),
            None => None,
        };
        let (state, reason) = match &eval {
            None => (GoalState::Unmeasured, Some("not_launched".to_owned())),
            Some(e) if e.reason.is_some() => (GoalState::Unmeasured, e.reason.clone()),
            Some(_) => (GoalState::Measured, None),
        };
        let current = eval.as_ref().and_then(|e| e.value);
        let pacing = (state == GoalState::Measured)
            .then(|| self.pacing_of(inp, goal, current, now))
            .flatten();
        let touched = eval
            .as_ref()
            .and_then(|e| e.touched.as_deref())
            .map(measure::touched_in)
            .unwrap_or_default();
        GoalPart {
            progress: Some(GoalProgress {
                metric_key: goal.metric_key.clone(),
                metric_name: name,
                metric_version: goal.metric_version,
                model,
                target: goal.target,
                direction: Direction::parse(&goal.direction).unwrap_or(Direction::Up),
                due_date: goal.due_date,
                window_days: goal.window_days,
                lookback_days: goal.lookback_days,
                current: if state == GoalState::Measured {
                    current
                } else {
                    None
                },
                state,
                unmeasured_reason: reason,
                label: (model == GoalModel::Observational).then(|| "not attributed".to_owned()),
            }),
            pacing,
            eval,
            totals: leads::totals(&touched, &links),
        }
    }

    fn views_of(t: &Totals) -> Views {
        Views {
            sourced: t.sourced,
            influenced: t.influenced,
            last_non_direct: t.last_non_direct,
            also_linked: t.also_linked,
            no_crm_person: t.no_crm_person,
            note: NOTE.to_owned(),
        }
    }

    fn coverage_of(inp: &Inputs, part: &GoalPart) -> Coverage {
        let model = inp.goal.as_ref().map(model_of);
        let suppressed = measure::suppressed_people(&inp.leads);
        let here = match (&part.eval, model) {
            (Some(e), Some(m)) if m != GoalModel::Observational => e
                .touched
                .as_deref()
                .map(|p| measure::listed(GoalModel::Influenced, p, &suppressed)),
            _ => None,
        };
        let conv = part.eval.as_ref().and_then(|e| e.conversions);
        let known = here.is_some() && conv.is_some();
        let (here_n, c) = (here.unwrap_or(0), conv.unwrap_or_default());
        let reconcilable = match (&part.eval, model) {
            (Some(e), Some(m)) if m != GoalModel::Observational => {
                match (e.raw, e.touched.as_deref()) {
                    (Some(raw), Some(p)) => {
                        // The aggregate counts the retracted people; the list does not.
                        let all = measure::listed(m, p, &std::collections::BTreeSet::new());
                        i32::try_from(all).is_ok_and(|a| (raw - f64::from(a)).abs() < 0.5)
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        Coverage {
            persons: CoveragePersons {
                attributed_here: here_n,
                attributed_elsewhere: (c.persons_tracked - here_n).max(0),
                converted_no_tracked_touch: (c.persons_converted - c.persons_tracked).max(0),
            },
            events: CoverageEvents {
                all_conversions: c.events_all,
                by_consented: c.events_consented,
            },
            reconcilable,
            label: (!known && model.is_some_and(|m| m != GoalModel::Observational))
                .then(|| "coverage unknown".to_owned()),
        }
    }

    async fn side_metrics(
        &self,
        cx: &Ctx,
        inp: &Inputs,
        goal: &GoalRow,
        now: Timestamp,
    ) -> (Vec<SecondaryMetric>, Vec<GuardrailMetric>) {
        let Some(launched) = inp.row.launched_at else {
            return (Vec::new(), Vec::new());
        };
        let before = measure::plus_days(launched, -measure::BASELINE_DAYS);
        let default_tol = f64::from(self.deps.settings.get(&GUARDRAIL_TOLERANCE_PCT));
        let rates = |key: String, version: Option<i32>| async move {
            let info = self.deps.metrics.metric(cx, &key).await.ok()??;
            let v = version.unwrap_or(info.version);
            let current = self
                .deps
                .evaluator
                .metric_rate(cx, &key, v, launched, now)
                .await
                .ok()
                .flatten();
            let baseline = self
                .deps
                .evaluator
                .metric_rate(cx, &key, v, before, launched)
                .await
                .ok()
                .flatten();
            Some((info.name, v, current, baseline))
        };
        let mut secondary = Vec::new();
        for e in entries(&goal.secondary) {
            if let Some((name, version, current, baseline)) =
                rates(e.metric_key.clone(), e.metric_version).await
            {
                secondary.push(SecondaryMetric {
                    metric_key: e.metric_key,
                    name,
                    version,
                    current,
                    baseline,
                });
            }
        }
        let mut guardrails = Vec::new();
        for e in entries(&goal.guardrails) {
            let tolerance_pct = e.tolerance_pct.unwrap_or(default_tol);
            // A guardrail whose lookup fails is still configured: it stays, state unknown, so
            // the pacing job neither raises nor clears on it.
            let (name, version, current, baseline) =
                match rates(e.metric_key.clone(), e.metric_version).await {
                    Some(r) => r,
                    None => (
                        e.metric_key.clone(),
                        e.metric_version.unwrap_or_default(),
                        None,
                        None,
                    ),
                };
            guardrails.push(GuardrailMetric {
                breached: measure::guardrail_breached(
                    e.direction.unwrap_or(Direction::Up),
                    current,
                    baseline,
                    tolerance_pct,
                ),
                metric_key: e.metric_key,
                name,
                version,
                current,
                baseline,
                tolerance_pct,
            });
        }
        (secondary, guardrails)
    }

    async fn impact_of(&self, cx: &Ctx, inp: &Inputs, goal: &GoalRow) -> Option<Impact> {
        let annotation_id = inp.annotation?;
        let figures = self
            .deps
            .impact
            .impact(cx, annotation_id, &goal.metric_key)
            .await
            .ok()??;
        let f = measure::impact_for_pin(figures, goal.metric_version);
        Some(Impact {
            annotation_id,
            method: "pre/post (observational)".to_owned(),
            estimate: f.estimate,
            ci_low: f.ci_low,
            ci_high: f.ci_high,
            status: f.status,
            flags: f.flags,
            metric_version: f.metric_version,
        })
    }

    /// The whole measurement of already-read inputs.
    pub(crate) async fn measure_all(&self, cx: &Ctx, inp: &Inputs, part: &GoalPart) -> Measurement {
        self.measure_all_to(cx, inp, part, cx.now()).await
    }

    /// [`Service::measure_all`] with the rates counted up to `to`.
    pub(crate) async fn measure_all_to(
        &self,
        cx: &Ctx,
        inp: &Inputs,
        part: &GoalPart,
        to: Timestamp,
    ) -> Measurement {
        let now = cx.now();
        let (secondary, guardrails, impact) = match &inp.goal {
            Some(g) => {
                let (s, r) = self.side_metrics(cx, inp, g, to).await;
                (s, r, self.impact_of(cx, inp, g).await)
            }
            None => (Vec::new(), Vec::new(), None),
        };
        Measurement {
            as_of: now,
            data_through: part.eval.as_ref().and_then(|e| e.data_through),
            goal: part.progress.clone(),
            pacing: part.pacing.clone(),
            views: Self::views_of(&part.totals),
            coverage: Self::coverage_of(inp, part),
            corrections: part.eval.as_ref().map_or(0, |e| e.corrections),
            impact,
            secondary,
            guardrails,
        }
    }

    pub(crate) async fn measurement_in(&self, cx: &Ctx, key: &str) -> Result<Measurement, Failure> {
        let inp = self.load_inputs(cx, key).await?;
        let part = self.goal_part(cx, &inp).await;
        Ok(self.measure_all(cx, &inp, &part).await)
    }

    /// What the daily pacing job needs: the pacing label and the guardrails. `None` when the
    /// campaign has no goal or the goal could not be measured now: an unknown is never a state
    /// change, so a failing dependency neither raises nor clears an alert.
    pub(crate) async fn pacing_check(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<PacingCheck>, Failure> {
        let inp = self.load_inputs(cx, key).await?;
        let Some(goal) = &inp.goal else {
            return Ok(None);
        };
        let part = self.goal_part(cx, &inp).await;
        let measured = part
            .progress
            .as_ref()
            .is_some_and(|p| p.state == GoalState::Measured);
        let Some(pacing) = part.pacing.filter(|_| measured) else {
            return Ok(None);
        };
        let (_, guardrails) = self.side_metrics(cx, &inp, goal, cx.now()).await;
        Ok(Some(PacingCheck {
            label: pacing.label,
            guardrails,
        }))
    }

    pub(crate) async fn pacing_in(&self, cx: &Ctx, key: &str) -> Result<Option<Pacing>, Failure> {
        let inp = self.load_inputs(cx, key).await?;
        Ok(self.goal_part(cx, &inp).await.pacing)
    }

    /// The computed verdict of the goal over `from..to`; `None` when it cannot be measured.
    pub(crate) async fn computed_over(
        &self,
        cx: &Ctx,
        inp: &Inputs,
        from: Timestamp,
        to: Timestamp,
    ) -> Option<VerdictComputed> {
        let goal = inp.goal.as_ref()?;
        let e = self.eval_goal(cx, inp, goal, from, to).await;
        let value = e.value.filter(|_| e.reason.is_none())?;
        let direction = Direction::parse(&goal.direction).unwrap_or(Direction::Up);
        Some(VerdictComputed {
            value,
            target: goal.target,
            direction,
            met: verdict::computed_met(Some(value), goal.target, direction)?,
            data_through: e.data_through,
            metric_version: goal.metric_version,
            model: model_of(goal),
        })
    }

    /// The verdict a close computes: the goal over the launch window of its own length, capped
    /// at today and never at the stop.
    pub(crate) async fn computed_for_close(&self, cx: &Ctx, key: &str) -> Option<VerdictComputed> {
        let inp = self.load_inputs(cx, key).await.ok()?;
        let goal = inp.goal.as_ref()?;
        let window = if goal.window_days == 90 {
            WindowKey::Launch90
        } else {
            WindowKey::Launch30
        };
        let (from, to) = measure::window_bounds(inp.row.launched_at, None, window, cx.now())?;
        self.computed_over(cx, &inp, from, to).await
    }

    /// Everything a readout freezes: the measurement, the funnel, the spend, the metric versions
    /// and a verdict drafted over the window's own range.
    pub(crate) async fn freeze(
        &self,
        cx: &Ctx,
        key: &str,
        window: WindowKey,
    ) -> Result<Frozen, Failure> {
        let inp = self.load_inputs(cx, key).await?;
        let end = inp.row.stopped_at.or(inp.row.completed_at);
        let bounds = measure::window_bounds(inp.row.launched_at, end, window, cx.now());
        // Every figure of the snapshot ends where the window does.
        let to = bounds.map_or(cx.now(), |(_, to)| to);
        let part = self.goal_part_to(cx, &inp, to).await;
        let m = self.measure_all_to(cx, &inp, &part, to).await;
        let funnel = self.funnel_of(cx, &inp, &part, to).await;
        let draft = match bounds {
            Some((from, to)) => self.computed_over(cx, &inp, from, to).await,
            None => None,
        };
        let versions = json!({
            "goal": inp.goal.as_ref().map(|g| json!({"metric_key": g.metric_key, "version": g.metric_version})),
            "secondary": m.secondary.iter().map(|s| json!({"metric_key": s.metric_key, "version": s.version})).collect::<Vec<_>>(),
            "guardrails": m.guardrails.iter().map(|s| json!({"metric_key": s.metric_key, "version": s.version})).collect::<Vec<_>>(),
        });
        let numbers = json!({
            "goal": m.goal, "pacing": m.pacing, "funnel": funnel, "views": m.views,
            "coverage": m.coverage, "spend": inp.spend, "secondary": m.secondary,
            "guardrails": m.guardrails, "impact": m.impact, "corrections": m.corrections,
            "metric_versions": versions, "data_through": m.data_through, "as_of": m.as_of,
        });
        Ok(Frozen {
            numbers,
            data_through: m.data_through,
            draft_verdict: draft.map(|c| json!({"met": c.met, "computed": c})),
        })
    }

    pub(crate) async fn funnel_in(&self, cx: &Ctx, key: &str) -> Result<Funnel, Failure> {
        let inp = self.load_inputs(cx, key).await?;
        let part = self.goal_part(cx, &inp).await;
        Ok(self.funnel_of(cx, &inp, &part, cx.now()).await)
    }

    /// The companies whose deals the funnel counts: those of the effective lead set (the tracked
    /// people not suppressed, and the people linked by evidence), asked of the CRM, plus the
    /// companies given with a link.
    pub(crate) async fn funnel_companies(
        &self,
        cx: &Ctx,
        inp: &Inputs,
        part: &GoalPart,
    ) -> Vec<String> {
        let suppressed = measure::suppressed_people(&inp.leads);
        let mut persons: std::collections::BTreeSet<String> = part
            .eval
            .as_ref()
            .and_then(|e| e.touched.as_deref())
            .unwrap_or_default()
            .iter()
            .filter_map(|p| p.person_key.clone())
            .filter(|k| !suppressed.contains(k))
            .collect();
        let mut companies: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for l in inp.leads.iter().filter(|l| l.retracted_at.is_none()) {
            persons.insert(l.person_key.clone());
            if let Some(c) = &l.company_key {
                companies.insert(c.clone());
            }
        }
        for key in &persons {
            if let Ok(Some(c)) = self.deps.keys.person_company(cx, key).await {
                companies.insert(c);
            }
        }
        companies.into_iter().collect()
    }

    /// The funnel: spend, reach, engagement, leads, qualified, pipeline and won, with cost per
    /// stage and pipeline per spend. A source that fails makes its stages unavailable.
    pub(crate) async fn funnel_of(
        &self,
        cx: &Ctx,
        inp: &Inputs,
        part: &GoalPart,
        now: Timestamp,
    ) -> Funnel {
        let leads = part.totals.leads;
        let from = inp.row.launched_at.unwrap_or(now);
        let sessions = self
            .deps
            .funnel
            .sessions(cx, &inp.row.slug, from, now)
            .await
            .ok();
        let companies = self.funnel_companies(cx, inp, part).await;
        let deals = self.deps.funnel.deals(cx, &companies, from).await.ok();
        let spend = &inp.spend;

        let costed = |key: FunnelStageKey, count: Option<i64>| {
            let (cost_per, cost_reason) = match funnel_rules::cost_per(spend, count) {
                Ok(m) => (Some(m), None),
                Err(r) => (None, Some(r.as_str().to_owned())),
            };
            FunnelStage {
                key,
                count,
                amount: None,
                cost_per,
                cost_reason,
                available: true,
                unavailable_reason: None,
            }
        };
        let missing = |key: FunnelStageKey, why: &str| FunnelStage {
            key,
            count: None,
            amount: None,
            cost_per: None,
            cost_reason: None,
            available: false,
            unavailable_reason: Some(why.to_owned()),
        };

        let mut stages = Vec::with_capacity(7);
        stages.push(FunnelStage {
            key: FunnelStageKey::Spend,
            count: None,
            amount: (!spend.is_empty()).then(|| spend.clone()),
            cost_per: None,
            cost_reason: None,
            available: !spend.is_empty(),
            unavailable_reason: spend.is_empty().then(|| "no_spend".to_owned()),
        });
        match &sessions {
            Some(s) => {
                stages.push(costed(FunnelStageKey::Reach, Some(s.total)));
                stages.push(match s.engaged {
                    Some(n) => costed(FunnelStageKey::Engagement, Some(n)),
                    None => missing(FunnelStageKey::Engagement, "not_available"),
                });
            }
            None => {
                stages.push(missing(FunnelStageKey::Reach, "unavailable"));
                stages.push(missing(FunnelStageKey::Engagement, "unavailable"));
            }
        }
        stages.push(costed(FunnelStageKey::Leads, Some(leads)));
        let pipeline_per_spend = match &deals {
            Some(d) => {
                stages.push(costed(FunnelStageKey::Qualified, Some(d.qualified)));
                stages.push(FunnelStage {
                    key: FunnelStageKey::Pipeline,
                    count: None,
                    amount: Some(d.pipeline.clone()),
                    cost_per: None,
                    cost_reason: None,
                    available: true,
                    unavailable_reason: None,
                });
                let mut won = costed(FunnelStageKey::Won, Some(d.won));
                // Counts only without `dc:revenue`: a hidden or absent revenue gives no amount.
                if let crate::ports::RevenueState::Known { won_value, .. } = &d.revenue {
                    won.amount = Some(won_value.clone());
                }
                stages.push(won);
                let p = funnel_rules::pipeline_per_spend(spend, &d.pipeline);
                PipelinePerSpend {
                    ratio: p.ratio,
                    currency: p.currency,
                    reason: p.reason.map(|r| r.as_str().to_owned()),
                }
            }
            None => {
                stages.push(missing(FunnelStageKey::Qualified, "unavailable"));
                stages.push(missing(FunnelStageKey::Pipeline, "unavailable"));
                stages.push(missing(FunnelStageKey::Won, "unavailable"));
                PipelinePerSpend {
                    ratio: None,
                    currency: None,
                    reason: Some("unavailable".to_owned()),
                }
            }
        };
        // Without a split (the adapter has none, or the read failed) there are no rows: a zero
        // would claim a measurement nobody made.
        let split = sessions.as_ref().is_some_and(|s| !s.per_code.is_empty());
        let per_link = inp
            .links
            .iter()
            .filter(|_| split)
            .map(|l| FunnelLink {
                code: l.code.clone(),
                label: match (l.channel.is_empty(), l.placement.is_empty()) {
                    (false, false) => format!("{} · {}", l.channel, l.placement),
                    (false, true) => l.channel.clone(),
                    (true, false) => l.placement.clone(),
                    (true, true) => l.code.clone(),
                },
                sessions: sessions
                    .as_ref()
                    .and_then(|s| s.per_code.get(&l.code).copied())
                    .unwrap_or(0),
            })
            .collect();
        Funnel {
            stages,
            pipeline_per_spend,
            per_link,
            data_through: sessions.and_then(|s| s.data_through),
        }
    }
}
