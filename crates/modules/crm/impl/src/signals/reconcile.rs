//! Re-reading from the providers (CC5 D12): the nightly restatement of the last three days and
//! the 90-day back-fill of one company. Both go through the registered [`SignalSource`]s and
//! apply only web days and product usage, which never fire rules; whatever else a source returns
//! is dropped, so a re-read cannot raise a signal or a notice.
//!
//! [`SignalSource`]: wrapt_crm_api::SignalSource

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Date};
use wrapt_crm_api::{AccountRange, AccountRef, CompanyFact, CompanyKey, CompanyRange, SignalFeed};
use wrapt_db::Tx;
use wrapt_jobs::JobDraft;

use crate::jobs::BACKFILL_COMPANY;
use crate::service::{Failure, Service, unavailable};

/// Days the nightly job re-reads, today included.
const NIGHTLY_DAYS: i64 = 3;
/// Days the back-fill of one company reads, today included.
const BACKFILL_DAYS: i64 = 90;
/// Companies per provider call.
const CHUNK: i64 = 100;

impl Service {
    fn today(&self) -> Result<Date, Failure> {
        Date::from_jiff(
            self.deps
                .clock
                .now()
                .as_jiff()
                .to_zoned(jiff::tz::TimeZone::UTC)
                .date(),
        )
        .map_err(|e| Failure::Error(unavailable(e)))
    }

    /// Re-applies the last three days from every source for the companies with a domain or a
    /// linked account.
    pub(crate) async fn run_signals_reconcile(&self, cx: &Ctx) -> Result<(), Failure> {
        self.reread(cx, None, NIGHTLY_DAYS).await
    }

    /// Re-applies 90 days for one company.
    pub(crate) async fn backfill_company(&self, cx: &Ctx, company: Uuid) -> Result<(), Failure> {
        self.reread(cx, Some(company), BACKFILL_DAYS).await
    }

    /// Queues the back-fill of the company an event is about, when a provider is registered.
    pub(crate) async fn enqueue_backfill(
        &self,
        tx: &mut Tx,
        company: Uuid,
        event: impl std::fmt::Display,
    ) -> Result<(), Failure> {
        if self.deps.signal_sources.is_empty() {
            return Ok(());
        }
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| Failure::Error(unavailable("jobs")))?;
        jobs.enqueue(
            tx,
            JobDraft::new(BACKFILL_COMPANY, &json!({"company": company}))
                .unique_key(&format!("backfill:{event}")),
        )
        .await
        .map_err(|e| Failure::Error(unavailable(e)))?;
        Ok(())
    }

    async fn reread(&self, cx: &Ctx, only: Option<Uuid>, days: i64) -> Result<(), Failure> {
        let sources = self.deps.signal_sources.all();
        if sources.is_empty() {
            return Ok(());
        }
        let to = self.today()?;
        let from = Date::from_jiff(
            to.as_jiff()
                .checked_sub(jiff::Span::new().days(days - 1))
                .map_err(|e| Failure::Error(unavailable(e)))?,
        )
        .map_err(|e| Failure::Error(unavailable(e)))?;
        let mut after: Option<Uuid> = None;
        loop {
            let (companies, accounts) = self.reread_page(cx, only, after).await?;
            let Some(last) = companies.last().copied() else {
                return Ok(());
            };
            after = Some(last);
            let company_ranges: Vec<CompanyRange> = companies
                .iter()
                .map(|id| CompanyRange {
                    company: CompanyKey::Company(*id),
                    from,
                    to,
                })
                .collect();
            let account_ranges: Vec<AccountRange> = accounts
                .into_iter()
                .map(|account| AccountRange { account, from, to })
                .collect();
            for source in sources {
                let mut facts = source.web_days(cx, &company_ranges).await?;
                if !account_ranges.is_empty() {
                    facts.extend(source.product_usage(cx, &account_ranges).await?);
                }
                for fact in facts {
                    // Only what never fires a rule.
                    if matches!(fact, CompanyFact::WebDay(_) | CompanyFact::ProductUsage(_)) {
                        self.apply(cx, fact).await?;
                    }
                }
            }
            if only.is_some() {
                return Ok(());
            }
        }
    }

    /// A page of companies to re-read and their linked accounts.
    async fn reread_page(
        &self,
        cx: &Ctx,
        only: Option<Uuid>,
        after: Option<Uuid>,
    ) -> Result<(Vec<Uuid>, Vec<AccountRef>), Failure> {
        let mut tx = self.begin(cx).await?;
        let companies: Vec<Uuid> = sqlx::query_scalar(
            "SELECT c.id FROM crm.company c \
             WHERE c.deleted_at IS NULL AND c.status <> 'merged' AND c.origin <> 'directory' \
               AND ($1::uuid IS NULL OR c.id = $1) AND ($2::uuid IS NULL OR c.id > $2) \
               AND (EXISTS (SELECT 1 FROM crm.company_domain d WHERE d.company_id = c.id) \
                 OR EXISTS (SELECT 1 FROM crm.company_account a \
                              WHERE a.company_id = c.id AND a.status = 'linked')) \
             ORDER BY c.id LIMIT $3",
        )
        .bind(only)
        .bind(after)
        .bind(CHUNK)
        .fetch_all(&mut *tx)
        .await?;
        let rows = sqlx::query(
            "SELECT namespace, account_id FROM crm.company_account \
             WHERE status = 'linked' AND company_id = ANY($1) ORDER BY namespace, account_id",
        )
        .bind(&companies)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let accounts = rows
            .iter()
            .map(|r| {
                Ok(AccountRef {
                    namespace: r.try_get("namespace")?,
                    account_id: r.try_get("account_id")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()?;
        Ok((companies, accounts))
    }
}
