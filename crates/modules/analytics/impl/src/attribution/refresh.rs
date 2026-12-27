//! `analytics.impact_refresh` (plan DT6 D8): the daily pass over the readouts. It computes every
//! row that was asked for and left `pending`, creates the readouts the recent annotations lack
//! (the metrics of D6), and recomputes every readout that is not frozen. A readout is frozen
//! once it was computed at or after its `final_at`; the events go out from the store step
//! (`readout_for`), in the transaction of the write.

use std::collections::HashSet;

use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_analytics_api::CatalogService;
use wrapt_core::{Ctx, Timestamp};

use super::readout::Budget;
use super::readout_store::{self as table, Walk};
use super::store::{self, After, AnnotationRow, ListQuery};
use crate::project::Term;
use crate::service::{Service, unavailable};
use crate::settings::ATTRIBUTION_READOUTS;

/// Annotations younger than this get their default readouts created.
const AUTO_READOUT_DAYS: i64 = 120;
/// Rows of one walk.
const WALK_LIMIT: i64 = 5000;
const PAGE: i64 = 200;

/// What one refresh pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshReport {
    /// Readouts computed or confirmed.
    pub readouts: u64,
    /// Readouts that could not be refreshed because of a store failure.
    pub failed: u64,
}

impl Service {
    /// Whether the refresh job has work: the module and the readout gate are on.
    #[must_use]
    pub(crate) fn refresh_enabled(&self, cx: &Ctx) -> bool {
        self.on(cx)
            && self
                .deps
                .settings
                .is_on(&ATTRIBUTION_READOUTS, cx.principal())
    }

    /// Runs one refresh pass as the system.
    ///
    /// # Errors
    /// A store failure while listing; failures of single readouts are counted in the report.
    pub async fn run_impact_refresh(&self, cx: &Ctx) -> Result<RefreshReport, AnalyticsError> {
        crate::fence::check(&self.deps.db, cx).await?;
        let mut report = RefreshReport::default();
        let sys = self.system_cx();
        if !self.refresh_enabled(&sys) {
            return Ok(report);
        }
        let mut done: HashSet<(Uuid, String)> = HashSet::new();

        // 1. Every readout somebody asked for, whatever the age of the annotation or the metric.
        let pending = {
            let mut tx = self.begin(&sys).await?;
            table::refreshable(&mut tx, Walk::Pending, WALK_LIMIT).await?
        };
        for (annotation_id, key) in pending {
            if done.insert((annotation_id, key.clone())) {
                self.refresh_one(&sys, annotation_id, &key, &mut report)
                    .await;
            }
        }

        // 2. The default metrics of every recent annotation: creates what is missing and
        // recomputes what is open.
        let from = Timestamp::from_jiff(
            cx.now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_hours(24 * AUTO_READOUT_DAYS))
                .map_err(unavailable)?,
        );
        for ann in self.recent_annotations(&sys, from).await? {
            let views = match self.default_metrics(&sys, &ann).await {
                Ok(views) => views,
                Err(error) => {
                    tracing::warn!(annotation = %ann.id, %error, "default metrics unavailable");
                    report.failed += 1;
                    continue;
                }
            };
            for view in views {
                if done.insert((ann.id, view.key.clone())) {
                    self.refresh_row(&sys, &ann, &view, &mut report).await;
                }
            }
        }

        // 3. Every stored readout that is still open, of any metric.
        let open = {
            let mut tx = self.begin(&sys).await?;
            table::refreshable(&mut tx, Walk::Open, WALK_LIMIT).await?
        };
        for (annotation_id, key) in open {
            if done.insert((annotation_id, key.clone())) {
                self.refresh_one(&sys, annotation_id, &key, &mut report)
                    .await;
            }
        }
        Ok(report)
    }

    async fn recent_annotations(
        &self,
        sys: &Ctx,
        from: Timestamp,
    ) -> Result<Vec<AnnotationRow>, AnalyticsError> {
        let mut out = Vec::new();
        let mut after: Option<After> = None;
        loop {
            let mut tx = self.begin(sys).await?;
            let page = store::list(
                &mut tx,
                &ListQuery {
                    namespace: None,
                    from: Some(from),
                    to: None,
                    kind: None,
                    reference: None,
                    after,
                    descending: false,
                    limit: PAGE,
                    term: &Term::Legacy,
                },
            )
            .await?;
            let more = i64::try_from(page.len()).is_ok_and(|n| n == PAGE);
            after = page.last().map(|r| After { at: r.at, id: r.id });
            out.extend(page);
            if !more {
                return Ok(out);
            }
        }
    }

    /// Refreshes the readout of one annotation and one metric, found by key.
    async fn refresh_one(
        &self,
        sys: &Ctx,
        annotation_id: Uuid,
        metric_key: &str,
        report: &mut RefreshReport,
    ) {
        let ann = {
            let Ok(mut tx) = self.begin(sys).await else {
                report.failed += 1;
                return;
            };
            match store::fetch(&mut tx, annotation_id, false).await {
                Ok(Some(ann)) if ann.archived_at.is_none() => ann,
                Ok(_) => return,
                Err(_) => {
                    report.failed += 1;
                    return;
                }
            }
        };
        match CatalogService::get(self, sys, metric_key).await {
            Ok(view) => self.refresh_row(sys, &ann, &view, report).await,
            Err(AnalyticsError::NotFound) => {}
            Err(error) => {
                tracing::warn!(%error, "a metric could not be read for a readout refresh");
                report.failed += 1;
            }
        }
    }

    async fn refresh_row(
        &self,
        sys: &Ctx,
        ann: &AnnotationRow,
        view: &wrapt_analytics_api::MetricView,
        report: &mut RefreshReport,
    ) {
        let mut budget = Budget(usize::MAX);
        match self.readout_for(sys, ann, view, &mut budget).await {
            Ok(Some(_)) => report.readouts += 1,
            Ok(None) => {}
            // The metric lost its certification, or the change does not apply to it: skipped.
            Err(
                AnalyticsError::MetricNotCertified
                | AnalyticsError::NotFound
                | AnalyticsError::Forbidden
                | AnalyticsError::Invalid(_),
            ) => {}
            Err(error) => {
                tracing::warn!(annotation = %ann.id, metric = %view.key, %error,
                    "a readout could not be refreshed");
                report.failed += 1;
            }
        }
    }
}
