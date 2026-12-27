//! The signals feed (CC5 D1 to D5, ADR-0081): typed company facts from Web, Product, Revenue and
//! A/B become timeline items and the company summary. Providers map their own events to
//! [`CompanyFact`]; the CRM resolves the company, drops what it cannot place, and applies each
//! fact once.
//!
//! * A fact is identified by `(event_id, part)` in `crm.feed_event`; a seen pair is `Duplicate`.
//! * Replaceable facts carry `as_of` and apply only when newer (`Stale` otherwise), so any
//!   delivery order gives the same items and summary.
//! * Product usage and health, and revenue customers, keep their own state tables, so the
//!   summary is a pure function of stored rows.
//! * The feed records items while `crm.enabled` is off, like the meetings feed.
//!
//! The fixed rules (CC5 D6) hook in at [`rules`]; routing, the daily cap and the Inbox notices are
//! in `routing` and `delivery`.

mod accounts;
mod delivery;
mod items;
mod params;
mod read;
mod reconcile;
mod render;
mod resolve;
mod revenue;
mod routing;
mod rules;
mod summary;

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_authz::{effective_classes, is_system};
use wrapt_core::principal::{DataClass, Principal};
use wrapt_core::{Ctx, Date, Timestamp};
use wrapt_crm_api::{
    AbDecisionFact, AbExposureFact, CompanyFact, CrmError, Evidence, FactId, FeedOutcome,
    SignalFeed, WebBuyingSignalFact, WebDayFact, valid_evidence_target,
};
use wrapt_db::Tx;

use crate::service::{Failure, Service, in_tx, invalid};
use items::{FeedItem, Mode, Put};
use resolve::Resolved;
use rules::Change;

/// The text a feed item shows (D4), for the timeline read path.
pub(crate) use render::text as render_text;

/// The product accounts linked to a company, for the company read.
pub(crate) use accounts::accounts_of;

/// The data class of revenue items (ADR-0009).
pub(crate) const REVENUE_CLASS: &str = "revenue";

/// Whether `p` may read items of the `revenue` class. The platform's own principal holds every
/// class.
#[must_use]
pub(crate) fn holds_revenue(p: &Principal) -> bool {
    is_system(p) || effective_classes(p).contains(DataClass::Revenue)
}

/// The start of a UTC day.
pub(crate) fn day_start(date: Date) -> Timestamp {
    let start = date
        .as_jiff()
        .at(0, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .map(|z| z.timestamp());
    // A civil date between 0000 and 9999 always maps to an instant.
    Timestamp::from_jiff(start.unwrap_or(jiff::Timestamp::UNIX_EPOCH))
}

/// The evidence of a payload, if it carries one.
pub(crate) fn evidence_of(payload: &Value) -> Option<Evidence> {
    payload
        .get("evidence")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

fn check_evidence(evidence: Option<&Evidence>) -> Result<(), CrmError> {
    match evidence {
        Some(e) if !valid_evidence_target(&e.target) => Err(invalid(
            "/evidence/target",
            "The target must be an application path or an entity reference.",
        )),
        _ => Ok(()),
    }
}

fn check_currency(currency: &str) -> Result<(), CrmError> {
    if currency.len() == 3 && currency.bytes().all(|b| b.is_ascii_uppercase()) {
        Ok(())
    } else {
        Err(invalid("/currency", "The currency must be an ISO code."))
    }
}

fn check_experiment(reference: &str) -> Result<(), CrmError> {
    if valid_evidence_target(reference) && !reference.starts_with('/') {
        Ok(())
    } else {
        Err(invalid(
            "/experiment/ref",
            "The experiment must be an entity reference.",
        ))
    }
}

/// Refuses what must never reach the store, before any transaction.
fn validate(fact: &CompanyFact) -> Result<(), CrmError> {
    match fact {
        CompanyFact::WebDay(f) => check_evidence(f.evidence.as_ref()),
        CompanyFact::WebBuyingSignal(f) => check_evidence(f.evidence.as_ref()),
        CompanyFact::ProductAccount(_) => Ok(()),
        CompanyFact::ProductUsage(f) => check_evidence(f.evidence.as_ref()),
        CompanyFact::ProductHealth(f) => check_evidence(f.evidence.as_ref()),
        CompanyFact::RevenueCustomer(f) => {
            check_evidence(f.evidence.as_ref())?;
            check_currency(&f.currency)
        }
        CompanyFact::RevenueMovement(f) => {
            check_evidence(f.evidence.as_ref())?;
            check_currency(&f.currency)
        }
        CompanyFact::AbExposure(f) => check_experiment(&f.experiment.reference),
        CompanyFact::AbDecision(f) => check_experiment(&f.experiment.reference),
    }
}

/// A page path without query string, fragment, scheme or host. Control characters go; a path is
/// at most 200 characters.
pub(crate) fn clean_path(raw: &str) -> Option<String> {
    let without_scheme = raw
        .split_once("://")
        .map_or(raw, |(_, rest)| rest.find('/').map_or("/", |i| &rest[i..]));
    let path = without_scheme.split(['?', '#']).next().unwrap_or("");
    let path: String = path.chars().filter(|c| !c.is_control()).take(200).collect();
    if path.is_empty() {
        None
    } else if path.starts_with('/') {
        Some(path)
    } else {
        Some(format!("/{path}"))
    }
}

/// Cleaned, de-duplicated paths in order, at most `max`.
pub(crate) fn clean_paths(raw: &[String], max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for path in raw.iter().filter_map(|p| clean_path(p)) {
        if !out.contains(&path) {
            out.push(path);
        }
        if out.len() == max {
            break;
        }
    }
    out
}

#[async_trait]
impl SignalFeed for Service {
    async fn apply(&self, cx: &Ctx, fact: CompanyFact) -> Result<FeedOutcome, CrmError> {
        self.available()?;
        validate(&fact)?;
        let (s, caller) = (self.clone(), cx.clone());
        Ok(in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, fact) = (s.clone(), caller.clone(), fact.clone());
            Box::pin(async move { s.apply_company_fact(tx, &cx, &fact).await })
        })
        .await?)
    }
}

impl Service {
    /// Records the fact id; false when the pair was seen before.
    async fn fresh(&self, tx: &mut Tx, id: &FactId) -> Result<bool, Failure> {
        let done = sqlx::query(
            "INSERT INTO crm.feed_event (event_id, part, applied_at) VALUES ($1, $2, $3) \
             ON CONFLICT DO NOTHING",
        )
        .bind(id.event_id)
        .bind(&id.part)
        .bind(self.deps.clock.now())
        .execute(&mut **tx)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    async fn apply_company_fact(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        fact: &CompanyFact,
    ) -> Result<FeedOutcome, Failure> {
        // The company is resolved first: a fact that matches nothing writes nothing, not even
        // its id.
        match fact {
            CompanyFact::WebDay(f) => {
                let Some(company) = self.resolve(tx, &f.company).await? else {
                    return Ok(FeedOutcome::Unmatched);
                };
                if !self.fresh(tx, &f.fact_id).await? {
                    return Ok(FeedOutcome::Duplicate);
                }
                self.web_day(tx, cx, &company, f).await
            }
            CompanyFact::WebBuyingSignal(f) => {
                let Some(company) = self.resolve(tx, &f.company).await? else {
                    return Ok(FeedOutcome::Unmatched);
                };
                if !self.fresh(tx, &f.fact_id).await? {
                    return Ok(FeedOutcome::Duplicate);
                }
                self.web_buying_signal(tx, cx, &company, f).await
            }
            CompanyFact::ProductAccount(f) => {
                if !self.fresh(tx, &f.fact_id).await? {
                    return Ok(FeedOutcome::Duplicate);
                }
                self.product_account(tx, cx, f).await
            }
            CompanyFact::ProductUsage(f) => {
                let Some(known) = self.known_account(tx, &f.account).await? else {
                    return Ok(FeedOutcome::Unmatched);
                };
                if !self.fresh(tx, &f.fact_id).await? {
                    return Ok(FeedOutcome::Duplicate);
                }
                self.product_usage(tx, cx, known, f).await
            }
            CompanyFact::ProductHealth(f) => {
                let Some(known) = self.known_account(tx, &f.account).await? else {
                    return Ok(FeedOutcome::Unmatched);
                };
                if !self.fresh(tx, &f.fact_id).await? {
                    return Ok(FeedOutcome::Duplicate);
                }
                self.product_health(tx, cx, known, f).await
            }
            CompanyFact::RevenueCustomer(f) => self.revenue_customer(tx, cx, f).await,
            CompanyFact::RevenueMovement(f) => {
                let Some(key) = &f.company else {
                    return Ok(FeedOutcome::Unmatched);
                };
                let Some(company) = self.resolve(tx, key).await? else {
                    return Ok(FeedOutcome::Unmatched);
                };
                if !self.fresh(tx, &f.fact_id).await? {
                    return Ok(FeedOutcome::Duplicate);
                }
                self.revenue_movement(tx, cx, &company, f).await
            }
            CompanyFact::AbExposure(f) => {
                let Some(company) = self.resolve(tx, &f.company).await? else {
                    return Ok(FeedOutcome::Unmatched);
                };
                if !self.fresh(tx, &f.fact_id).await? {
                    return Ok(FeedOutcome::Duplicate);
                }
                self.ab_exposure(tx, cx, &company, f).await
            }
            CompanyFact::AbDecision(f) => {
                let Some(company) = self.resolve(tx, &f.company).await? else {
                    return Ok(FeedOutcome::Unmatched);
                };
                if !self.fresh(tx, &f.fact_id).await? {
                    return Ok(FeedOutcome::Duplicate);
                }
                self.ab_decision(tx, cx, &company, f).await
            }
        }
    }

    /// `web.day`: one item per company and day; the later `as_of` wins (D4).
    async fn web_day(
        &self,
        tx: &mut Tx,
        _cx: &Ctx,
        company: &Resolved,
        f: &WebDayFact,
    ) -> Result<FeedOutcome, Failure> {
        // The day's latest as-of is claimed first, apart from the visible item, so a retracted
        // day still rejects an older fact (DT5c M1).
        if !self.claim_web_day(tx, company, f).await? {
            return Ok(FeedOutcome::Stale);
        }
        if f.people == 0 && f.pageviews == 0 {
            return self.web_day_emptied(tx, company, f).await;
        }
        let payload = json!({
            "v": 1, "date": f.date, "people": f.people, "pageviews": f.pageviews,
            "key_pages": clean_paths(&f.key_pages, 10), "sources": f.sources,
            "evidence": f.evidence,
        });
        let item = FeedItem {
            kind: "web.day",
            source_module: "web",
            occurred_at: day_start(f.date),
            dedupe_key: format!("web.day:{}:{}", company.id, f.date),
            visibility_ref: company.key.clone(),
            visibility_entity_id: company.id,
            subject_ref: None,
            data_class: None,
            payload,
            as_of: Some(f.as_of),
        };
        match self.put_item(tx, company, &item, Mode::Newer).await? {
            Put::Stale => Ok(FeedOutcome::Stale),
            Put::Inserted(_) | Put::Updated(_) => Ok(FeedOutcome::Applied),
        }
    }

    /// Records `f.as_of` as the day's latest; false when a fact at least as new was seen.
    async fn claim_web_day(
        &self,
        tx: &mut Tx,
        company: &Resolved,
        f: &WebDayFact,
    ) -> Result<bool, Failure> {
        let claimed = sqlx::query(
            "INSERT INTO crm.web_day_asof (company_id, day, as_of, project_id) \
             VALUES ($1, $2, $3, (SELECT project_id FROM crm.company WHERE id = $1)) \
             ON CONFLICT (company_id, day) DO UPDATE SET as_of = EXCLUDED.as_of \
             WHERE web_day_asof.as_of < EXCLUDED.as_of",
        )
        .bind(company.id)
        .bind(f.date)
        .bind(f.as_of)
        .execute(&mut **tx)
        .await?;
        Ok(claimed.rows_affected() > 0)
    }

    /// A zero-valued day retracts the stored item (DT5c M5: a day emptied by an identity change
    /// or an erasure); it never inserts one. The caller has claimed the day as the newest fact.
    async fn web_day_emptied(
        &self,
        tx: &mut Tx,
        company: &Resolved,
        f: &WebDayFact,
    ) -> Result<FeedOutcome, Failure> {
        let deleted =
            sqlx::query("DELETE FROM crm.timeline_item WHERE dedupe_key = $1 AND kind = 'web.day'")
                .bind(format!("web.day:{}:{}", company.id, f.date))
                .execute(&mut **tx)
                .await?;
        if deleted.rows_affected() > 0 {
            self.refresh_summary(tx, company.id).await?;
        }
        Ok(FeedOutcome::Applied)
    }

    /// A buying signal from the web: Group C's rule turns it into a `signal` item.
    async fn web_buying_signal(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        f: &WebBuyingSignalFact,
    ) -> Result<FeedOutcome, Failure> {
        self.after_fact(tx, cx, Change::WebBuyingSignal { company, fact: f })
            .await?;
        Ok(FeedOutcome::Applied)
    }

    /// `ab.exposure`: one item per company, experiment and variant (D4).
    async fn ab_exposure(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        f: &AbExposureFact,
    ) -> Result<FeedOutcome, Failure> {
        let (id, reference) = (f.experiment.id, f.experiment.reference.clone());
        let item = FeedItem {
            kind: "ab.exposure",
            source_module: "ab",
            occurred_at: day_start(f.date),
            dedupe_key: format!("ab.exposure:{}:{reference}:{}", company.id, f.variant),
            visibility_ref: reference.clone(),
            visibility_entity_id: id,
            subject_ref: Some(reference.clone()),
            data_class: None,
            payload: json!({
                "v": 1, "experiment": f.experiment, "variant": f.variant, "date": f.date,
                "units": f.units,
                "evidence": Evidence {
                    module: wrapt_crm_api::SignalModule::Ab,
                    target: reference,
                    label: f.experiment.title.clone(),
                },
            }),
            as_of: Some(f.as_of),
        };
        match self.put_item(tx, company, &item, Mode::Newer).await? {
            Put::Stale => Ok(FeedOutcome::Stale),
            Put::Inserted(item_id) => {
                self.after_fact(
                    tx,
                    cx,
                    Change::AbExposure {
                        company,
                        fact: f,
                        item: item_id,
                    },
                )
                .await?;
                Ok(FeedOutcome::Applied)
            }
            Put::Updated(_) => Ok(FeedOutcome::Applied),
        }
    }

    /// `ab.decision`: written once per company and experiment (D4).
    async fn ab_decision(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        f: &AbDecisionFact,
    ) -> Result<FeedOutcome, Failure> {
        let (id, reference) = (f.experiment.id, f.experiment.reference.clone());
        let item = FeedItem {
            kind: "ab.decision",
            source_module: "ab",
            occurred_at: f.occurred_at,
            dedupe_key: format!("ab.decision:{}:{reference}", company.id),
            visibility_ref: reference.clone(),
            visibility_entity_id: id,
            subject_ref: Some(reference.clone()),
            data_class: None,
            payload: json!({
                "v": 1, "experiment": f.experiment, "decision": f.decision, "variant": f.variant,
                "evidence": Evidence {
                    module: wrapt_crm_api::SignalModule::Ab,
                    target: reference,
                    label: f.experiment.title.clone(),
                },
            }),
            as_of: None,
        };
        match self.put_item(tx, company, &item, Mode::Once).await? {
            Put::Inserted(item_id) => {
                self.after_fact(
                    tx,
                    cx,
                    Change::AbDecision {
                        company,
                        fact: f,
                        item: item_id,
                    },
                )
                .await?;
                Ok(FeedOutcome::Applied)
            }
            Put::Stale | Put::Updated(_) => Ok(FeedOutcome::Stale),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_lose_query_fragment_scheme_and_host() {
        assert_eq!(clean_path("/pricing?plan=pro#top").unwrap(), "/pricing");
        assert_eq!(
            clean_path("https://kestrel-robotics.example/docs/a?x=1").unwrap(),
            "/docs/a"
        );
        assert_eq!(clean_path("https://kestrel-robotics.example").unwrap(), "/");
        assert_eq!(clean_path("pricing").unwrap(), "/pricing");
        assert_eq!(clean_path("/a\nb").unwrap(), "/ab");
        assert_eq!(clean_path("?token=abc"), None);
        assert_eq!(clean_path(""), None);
    }

    #[test]
    fn paths_are_unique_and_capped() {
        let raw: Vec<String> = (0..15).map(|i| format!("/p{}?q={i}", i % 12)).collect();
        let cleaned = clean_paths(&raw, 10);
        assert_eq!(cleaned.len(), 10);
        assert_eq!(cleaned[0], "/p0");
        let again = clean_paths(&["/a?x=1".into(), "/a?x=2".into()], 10);
        assert_eq!(again, vec!["/a".to_owned()]);
    }
}
