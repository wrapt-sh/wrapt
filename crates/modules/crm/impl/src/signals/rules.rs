//! The fixed signal rules (CC5 D6, ADR-0081 Decision 5). The feed calls [`Service::after_fact`]
//! once per fact it applied, with what changed; the rules decide whether it becomes a signal.
//!
//! * A rule fires only when it is enabled, the company is not hidden, and the company is out of
//!   the rule's cooldown (`crm.signal_fire`, 7 days by default). A plain timeline item
//!   (revenue, A/B) that fires is marked; a provider-detected signal is written as a `signal`
//!   item. In cooldown, a plain item stays plain and a `signal` item is not written.
//! * `pilot_activity_drop` is never evaluated per fact: [`Service::run_signals_daily`] compares
//!   complete days.
//! * Facts that a reconcile or back-fill re-reads must never fire rules: the re-read entry point
//!   (a later group) must not reach [`Service::after_fact`].

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Date, Timestamp};
use wrapt_crm_api::{
    AbDecisionFact, AbExposureFact, ProductAccountFact, ProductHealth, ProductHealthFact,
    RevenueMovementFact, SignalModule, SignalRuleKey, SignalSeverity, WebBuyingSignalFact,
};
use wrapt_db::Tx;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use super::items::{FeedItem, Mode, Put};
use super::params::{HealthDropped, PilotDrop, RevenueRule, RuleRow};
use super::resolve::Resolved;
use super::routing::Announce;
use super::{clean_paths, day_start};
use crate::service::{Failure, Service, in_tx, unavailable};

/// What an applied fact changed. The rules read these fields.
pub(super) enum Change<'a> {
    /// A buying signal from the web.
    WebBuyingSignal {
        company: &'a Resolved,
        fact: &'a WebBuyingSignalFact,
    },
    /// A product account fact; `linked` is the company it linked to in this apply, if any.
    ProductAccount {
        linked: Option<&'a Resolved>,
        fact: &'a ProductAccountFact,
    },
    /// An account's health changed from `previous` (as stored before the fact).
    ProductHealth {
        company: Option<&'a Resolved>,
        fact: &'a ProductHealthFact,
        previous: Option<ProductHealth>,
    },
    /// A new, non-restated movement item.
    RevenueMovement {
        company: &'a Resolved,
        fact: &'a RevenueMovementFact,
        item: Uuid,
    },
    /// A new exposure item.
    AbExposure {
        company: &'a Resolved,
        #[allow(dead_code)] // The rule needs the item only.
        fact: &'a AbExposureFact,
        item: Uuid,
    },
    /// A new decision item.
    AbDecision {
        company: &'a Resolved,
        #[allow(dead_code)] // The rule needs the item only.
        fact: &'a AbDecisionFact,
        item: Uuid,
    },
}

/// A signal item the rules write for a provider-detected or daily-evaluated signal.
struct NewSignal<'a> {
    company: &'a Resolved,
    rule: SignalRuleKey,
    /// The last part of the dedupe key: the provider event or the evaluated day.
    key: String,
    occurred_at: Timestamp,
    source: SignalModule,
    payload: Value,
}

/// The item a rule marks.
struct Marked<'a> {
    company: &'a Resolved,
    rule: SignalRuleKey,
    item: Uuid,
    severity: SignalSeverity,
    source: SignalModule,
    revenue: bool,
}

impl Service {
    /// The rule's settings when it is on and belongs to the project of `company` (PJ6 review M8:
    /// a rule row has a project, and Default's rules do not fire for another project's company;
    /// a row or company with no project is Default's).
    async fn rule(
        &self,
        tx: &mut Tx,
        key: SignalRuleKey,
        company: Uuid,
    ) -> Result<Option<RuleRow>, Failure> {
        let row = sqlx::query(
            "SELECT r.enabled, r.params, r.cooldown_days FROM crm.signal_rule r \
             JOIN crm.company c ON c.id = $2 \
             WHERE r.key = $1 AND r.project_id = c.project_id",
        )
        .bind(key.as_str())
        .bind(company)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(row) = row else { return Ok(None) };
        if !row.try_get::<bool, _>("enabled")? {
            return Ok(None);
        }
        Ok(Some(RuleRow {
            params: row.try_get("params")?,
            cooldown_days: row.try_get("cooldown_days")?,
        }))
    }

    /// Takes the rule's cooldown for the company; false when it is still cooling down.
    async fn take_cooldown(
        &self,
        tx: &mut Tx,
        key: SignalRuleKey,
        company: &Resolved,
        rule: &RuleRow,
    ) -> Result<bool, Failure> {
        let taken = sqlx::query(
            "INSERT INTO crm.signal_fire (rule_key, company_id, last_fired_at) VALUES ($1, $2, $3) \
             ON CONFLICT (rule_key, company_id) DO UPDATE SET last_fired_at = EXCLUDED.last_fired_at \
             WHERE signal_fire.last_fired_at <= EXCLUDED.last_fired_at - make_interval(days => ($4::bigint)::int) \
             RETURNING 1",
        )
        .bind(key.as_str())
        .bind(company.id)
        .bind(self.deps.clock.now())
        .bind(rule.cooldown_days)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(taken.is_some())
    }

    /// Writes a `signal` item and announces it; false when the company is hidden or in
    /// cooldown, in which case nothing is written.
    async fn fire_signal_item(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        rule: &RuleRow,
        s: NewSignal<'_>,
    ) -> Result<bool, Failure> {
        if s.company.hidden || !self.take_cooldown(tx, s.rule, s.company, rule).await? {
            return Ok(false);
        }
        let item = FeedItem {
            kind: "signal",
            source_module: s.source.as_str(),
            occurred_at: s.occurred_at,
            dedupe_key: format!("signal:{}:{}:{}", s.rule, s.company.id, s.key),
            visibility_ref: s.company.key.clone(),
            visibility_entity_id: s.company.id,
            subject_ref: None,
            data_class: None,
            payload: s.payload,
            as_of: None,
        };
        let Put::Inserted(id) = self.put_item(tx, s.company, &item, Mode::Once).await? else {
            return Ok(false);
        };
        self.mark_and_announce(
            tx,
            cx,
            Marked {
                company: s.company,
                rule: s.rule,
                item: id,
                severity: SignalSeverity::Notify,
                source: s.source,
                revenue: false,
            },
        )
        .await?;
        Ok(true)
    }

    /// Marks an item as a signal and routes it.
    async fn mark_and_announce(&self, tx: &mut Tx, cx: &Ctx, m: Marked<'_>) -> Result<(), Failure> {
        sqlx::query(
            "UPDATE crm.timeline_item SET signal_rule_key = $2, severity = $3, updated_at = $4 \
             WHERE id = $1",
        )
        .bind(m.item)
        .bind(m.rule.as_str())
        .bind(m.severity.as_str())
        .bind(self.deps.clock.now())
        .execute(&mut **tx)
        .await?;
        self.announce(
            tx,
            cx,
            Announce {
                company: m.company,
                signal: m.item,
                rule: m.rule,
                severity: m.severity,
                source: m.source,
                revenue: m.revenue,
            },
        )
        .await
    }

    /// Marks a plain item as a signal when the company is visible to rules and out of cooldown.
    async fn mark_item(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        rule: &RuleRow,
        m: Marked<'_>,
    ) -> Result<(), Failure> {
        if m.company.hidden {
            return Ok(());
        }
        // Only `notify` firings take and respect the cooldown: it keeps notices quiet, and an
        // `info` signal raises none.
        if m.severity == SignalSeverity::Notify
            && !self.take_cooldown(tx, m.rule, m.company, rule).await?
        {
            return Ok(());
        }
        self.mark_and_announce(tx, cx, m).await
    }

    /// Called by the feed after a fact changed state; evaluates the per-fact rules.
    pub(super) async fn after_fact(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        change: Change<'_>,
    ) -> Result<(), Failure> {
        match change {
            Change::WebBuyingSignal { company, fact } => {
                self.rule_web_buying(tx, cx, company, fact).await
            }
            Change::ProductAccount {
                linked: Some(company),
                fact,
            } if fact.created => self.rule_account_created(tx, cx, company, fact).await,
            Change::ProductHealth {
                company: Some(company),
                fact,
                previous,
            } => self.rule_health(tx, cx, company, fact, previous).await,
            Change::RevenueMovement {
                company,
                fact,
                item,
            } => self.rule_revenue(tx, cx, company, fact, item).await,
            Change::AbExposure { company, item, .. } => {
                self.rule_info(tx, cx, company, SignalRuleKey::AbExposure, item)
                    .await
            }
            Change::AbDecision { company, item, .. } => {
                self.rule_info(tx, cx, company, SignalRuleKey::AbDecision, item)
                    .await
            }
            Change::ProductAccount { .. } | Change::ProductHealth { .. } => Ok(()),
        }
    }

    async fn rule_web_buying(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        f: &WebBuyingSignalFact,
    ) -> Result<(), Failure> {
        let key = SignalRuleKey::WebBuyingSignal;
        let Some(rule) = self.rule(tx, key, company.id).await? else {
            return Ok(());
        };
        let payload = json!({
            "v": 1, "rule": key, "pages": clean_paths(&f.pages, 10), "people": f.people,
            "views": f.views, "period_days": f.period_days, "source": f.source,
            "confidence": f.confidence, "evidence": f.evidence,
        });
        self.fire_signal_item(
            tx,
            cx,
            &rule,
            NewSignal {
                company,
                rule: key,
                key: f.fact_id.event_id.to_string(),
                occurred_at: f.detected_at,
                source: SignalModule::Web,
                payload,
            },
        )
        .await
        .map(|_| ())
    }

    async fn rule_account_created(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        f: &ProductAccountFact,
    ) -> Result<(), Failure> {
        let key = SignalRuleKey::ProductAccountCreated;
        let Some(rule) = self.rule(tx, key, company.id).await? else {
            return Ok(());
        };
        let payload = json!({
            "v": 1, "rule": key, "account": f.account.to_string(), "account_name": f.name,
            "members": f.members,
        });
        self.fire_signal_item(
            tx,
            cx,
            &rule,
            NewSignal {
                company,
                rule: key,
                key: f.fact_id.event_id.to_string(),
                occurred_at: f.occurred_at,
                source: SignalModule::Product,
                payload,
            },
        )
        .await
        .map(|_| ())
    }

    async fn rule_health(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        f: &ProductHealthFact,
        previous: Option<ProductHealth>,
    ) -> Result<(), Failure> {
        let key = SignalRuleKey::ProductHealthDropped;
        let Some(rule) = self.rule(tx, key, company.id).await? else {
            return Ok(());
        };
        let Some(params) = rule.typed::<HealthDropped>() else {
            tracing::warn!(
                "crm: the product_health_dropped parameters do not fit, the rule is quiet"
            );
            return Ok(());
        };
        let into = |h: ProductHealth| params.states.iter().any(|s| s == h.as_str());
        // A transition into a configured state from one that is not.
        if !into(f.to) || previous.is_some_and(into) {
            return Ok(());
        }
        let qualifies: bool = sqlx::query_scalar(
            "SELECT ($2 AND EXISTS (SELECT 1 FROM crm.company_summary \
                                    WHERE company_id = $1 AND billing_status = 'paying')) \
                 OR EXISTS (SELECT 1 FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id \
                            WHERE d.company_id = $1 AND d.status = 'open' \
                              AND d.deleted_at IS NULL AND s.key = ANY($3))",
        )
        .bind(company.id)
        .bind(params.paying)
        .bind(&params.stage_keys)
        .fetch_one(&mut **tx)
        .await?;
        if !qualifies {
            return Ok(());
        }
        let name: Option<String> = sqlx::query_scalar(
            "SELECT name FROM crm.product_account WHERE namespace = $1 AND account_id = $2",
        )
        .bind(&f.account.namespace)
        .bind(&f.account.account_id)
        .fetch_optional(&mut **tx)
        .await?;
        let payload = json!({
            "v": 1, "rule": key, "account": f.account.to_string(),
            "account_name": name.unwrap_or_else(|| f.account.to_string()),
            "from": previous, "to": f.to, "evidence": f.evidence,
        });
        self.fire_signal_item(
            tx,
            cx,
            &rule,
            NewSignal {
                company,
                rule: key,
                key: f.fact_id.event_id.to_string(),
                occurred_at: f.occurred_at,
                source: SignalModule::Product,
                payload,
            },
        )
        .await
        .map(|_| ())
    }

    async fn rule_revenue(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        f: &RevenueMovementFact,
        item: Uuid,
    ) -> Result<(), Failure> {
        let key = SignalRuleKey::RevenueMovement;
        let Some(rule) = self.rule(tx, key, company.id).await? else {
            return Ok(());
        };
        let Some(params) = rule.typed::<RevenueRule>() else {
            tracing::warn!("crm: the revenue_movement parameters do not fit, the rule is quiet");
            return Ok(());
        };
        // Inferred churn is churn (its text says "payment stopped"); the type decides.
        let loud = params
            .notify_types
            .iter()
            .any(|t| t == f.movement_type.as_str())
            && f.mrr_delta_cents <= params.notify_at_or_below_cents;
        let severity = if loud {
            SignalSeverity::Notify
        } else {
            SignalSeverity::Info
        };
        self.mark_item(
            tx,
            cx,
            &rule,
            Marked {
                company,
                rule: key,
                item,
                severity,
                source: SignalModule::Revenue,
                revenue: true,
            },
        )
        .await
    }

    async fn rule_info(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        key: SignalRuleKey,
        item: Uuid,
    ) -> Result<(), Failure> {
        let Some(rule) = self.rule(tx, key, company.id).await? else {
            return Ok(());
        };
        self.mark_item(
            tx,
            cx,
            &rule,
            Marked {
                company,
                rule: key,
                item,
                severity: SignalSeverity::Info,
                source: SignalModule::Ab,
                revenue: false,
            },
        )
        .await
    }

    /// `crm.signals_daily`: evaluates `pilot_activity_drop` on the complete day before (D6).
    ///
    /// For each active company with an open deal in a configured stage, the company total on day
    /// D (yesterday) is compared with the total on D - 7, both summed over the company's linked
    /// accounts from `crm.account_usage`, a missing value counting 0. Nothing is evaluated
    /// per fact, so staggered arrivals within a day cannot cause a false drop; a fact that
    /// arrives after the run counts in the next day's comparison.
    pub(crate) async fn run_signals_daily(&self, cx: &Ctx) -> Result<(), Failure> {
        self.enabled(cx)?;
        let key = SignalRuleKey::PilotActivityDrop;
        let today = self
            .deps
            .clock
            .now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date();
        let day = today
            .checked_sub(jiff::Span::new().days(1))
            .map_err(unavailable)?;
        let before = day
            .checked_sub(jiff::Span::new().days(7))
            .map_err(unavailable)?;
        let (day, before) = (
            Date::from_jiff(day).map_err(unavailable)?,
            Date::from_jiff(before).map_err(unavailable)?,
        );
        let candidates: Vec<(Uuid, i64, i64, i64)> = {
            let mut tx = self.begin(cx).await?;
            // The rule belongs to a project: it evaluates that project's
            // companies only.
            let stored: Option<(Option<Uuid>, bool, Value)> = sqlx::query_as(
                "SELECT project_id, enabled, params FROM crm.signal_rule WHERE key = $1",
            )
            .bind(key.as_str())
            .fetch_optional(&mut *tx)
            .await?;
            let Some((project, true, params)) = stored else {
                return Ok(());
            };
            let project = project.unwrap_or(DEFAULT_PROJECT_ID);
            let rule = RuleRow {
                params,
                cooldown_days: 0,
            };
            let Some(params) = rule.typed::<PilotDrop>() else {
                tracing::warn!(
                    "crm: the pilot_activity_drop parameters do not fit, the rule is quiet"
                );
                return Ok(());
            };
            let rows = sqlx::query(
                "SELECT c.id, c.number, \
                   COALESCE((SELECT sum(u.active_users_7d) FROM crm.account_usage u \
                       JOIN crm.company_account a ON a.namespace = u.namespace AND a.account_id = u.account_id \
                       WHERE a.company_id = c.id AND a.status = 'linked' AND u.date = $2), 0)::bigint AS current, \
                   COALESCE((SELECT sum(u.active_users_7d) FROM crm.account_usage u \
                       JOIN crm.company_account a ON a.namespace = u.namespace AND a.account_id = u.account_id \
                       WHERE a.company_id = c.id AND a.status = 'linked' AND u.date = $3), 0)::bigint AS previous \
                 FROM crm.company c \
                 WHERE c.deleted_at IS NULL AND c.status = 'active' AND c.origin <> 'directory' \
                   AND c.project_id = $4 \
                   AND EXISTS (SELECT 1 FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id \
                               WHERE d.company_id = c.id AND d.status = 'open' \
                                 AND d.deleted_at IS NULL AND s.key = ANY($1)) \
                 ORDER BY c.number",
            )
            .bind(&params.stage_keys)
            .bind(day)
            .bind(before)
            .bind(project)
            .fetch_all(&mut *tx)
            .await?;
            tx.rollback().await?;
            let mut out = Vec::new();
            for row in &rows {
                let (previous, current): (i64, i64) =
                    (row.try_get("previous")?, row.try_get("current")?);
                if previous >= params.min_previous
                    && current * 100 <= previous * (100 - params.drop_pct)
                {
                    out.push((
                        row.try_get("id")?,
                        row.try_get("number")?,
                        previous,
                        current,
                    ));
                }
            }
            out
        };
        for (id, number, previous, current) in candidates {
            let (s, caller) = (self.clone(), cx.clone());
            in_tx(&self.deps.db, cx, move |tx| {
                let (s, cx) = (s.clone(), caller.clone());
                Box::pin(async move {
                    // The rule may have been switched off meanwhile.
                    let Some(rule) = s.rule(tx, key, id).await? else {
                        return Ok(());
                    };
                    let company = Resolved {
                        id,
                        key: format!("C-{number}"),
                        hidden: false,
                    };
                    s.fire_signal_item(
                        tx,
                        &cx,
                        &rule,
                        NewSignal {
                            company: &company,
                            rule: key,
                            key: day.to_string(),
                            occurred_at: day_start(day),
                            source: SignalModule::Product,
                            payload: json!({
                                "v": 1, "rule": key, "date": day,
                                "previous": previous, "current": current,
                            }),
                        },
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await?;
        }
        Ok(())
    }
}
