//! Product state (CC5 D5, D10): every account the CRM has heard of (`crm.product_account`), their
//! daily usage (`crm.account_usage`), the weekly company item built from the usage of the
//! company's linked accounts, and the links themselves (`crm.company_account`).
//!
//! * A `product_account` fact links the account to the company of the business domain that holds
//!   at least half of its admins, before the rules run. Free-mail and internal domains never
//!   count; a tie or a domain no company holds gives no link; a `manual` row, linked or
//!   unlinked, is never overridden.
//! * A person links and unlinks by hand; a manual link moves the account.
//! * Every link change emits `crm.company_account.linked|unlinked` once and rebuilds the weekly
//!   items and the summaries of the companies it touched.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::principal::Principal;
use wrapt_core::{Ctx, Date, Timestamp};
use wrapt_crm_api::{
    AccountLink, AccountLinkStatus, AccountRef, CompanyAccountLinkedV1, CompanyAccountUnlinkedV1,
    CompanyKey, CrmError, DomainAdmins, FeedOutcome, LinkAccount, LinkSource, ProductAccountFact,
    ProductHealth, ProductHealthFact, ProductUsageFact,
};
use wrapt_db::Tx;

use super::items::{FeedItem, Mode};
use super::resolve::Resolved;
use super::rules::Change;
use super::{Put, day_start};
use crate::directory::mirror;
use crate::matching::normalize::{normalize_domain, normalize_host};
use crate::repo::{self, Which};
use crate::service::timeline::Refresh;
use crate::service::{Failure, Service, acl_snapshot, in_tx, invalid, require_row, unavailable};

/// What the CRM knows about an account a usage or health fact names.
pub(super) struct Known {
    /// The company the account is linked to, if it is.
    pub(super) company: Option<Resolved>,
}

/// `2026-W44`, the ISO week of a date.
pub(super) fn iso_week(date: Date) -> String {
    let week = date.as_jiff().iso_week_date();
    format!("{}-W{:02}", week.year(), week.week())
}

impl Service {
    /// The account's link, when the CRM has heard of the account (a `product_account` fact or a
    /// link); `None` drops the fact.
    pub(super) async fn known_account(
        &self,
        tx: &mut Tx,
        account: &AccountRef,
    ) -> Result<Option<Known>, Failure> {
        let company = self.linked_company(tx, account).await?;
        if company.is_some() {
            return Ok(Some(Known { company }));
        }
        let heard: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM crm.product_account WHERE namespace = $1 AND account_id = $2)",
        )
        .bind(&account.namespace)
        .bind(&account.account_id)
        .fetch_one(&mut **tx)
        .await?;
        Ok(heard.then_some(Known { company: None }))
    }

    /// A `product_account` fact: the account row, ordered by `occurred_at`.
    ///
    /// Lock order, the same on every path that links an account and writes the Directory: the
    /// account's link lock ([`lock_account`]), then `crm.product_account`, then the Directory.
    /// The feed used to insert `directory.account` (through `mirror_account`) before `auto_link`
    /// took the lock, while a manual link took the lock and then inserted the same
    /// `directory.account` key: each waited for the other (a deadlock found in DR5c). Taking
    /// the lock first, here, makes the two run one after the other; `auto_link` takes it again
    /// in the same transaction, which is granted at once.
    pub(super) async fn product_account(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        f: &ProductAccountFact,
    ) -> Result<FeedOutcome, Failure> {
        lock_account(tx, &f.account).await?;
        let row = sqlx::query(
            "INSERT INTO crm.product_account (namespace, account_id, name, created_at_source, \
             last_seen_at) VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (namespace, account_id) DO UPDATE SET name = EXCLUDED.name, \
             created_at_source = LEAST(product_account.created_at_source, EXCLUDED.created_at_source), \
             last_seen_at = EXCLUDED.last_seen_at \
             WHERE product_account.last_seen_at IS NULL \
                OR product_account.last_seen_at < EXCLUDED.last_seen_at \
             RETURNING namespace",
        )
        .bind(&f.account.namespace)
        .bind(&f.account.account_id)
        .bind(&f.name)
        .bind(f.created.then_some(f.occurred_at))
        .bind(f.occurred_at)
        .fetch_optional(&mut **tx)
        .await?;
        if row.is_none() {
            return Ok(FeedOutcome::Stale);
        }
        mirror::mirror_account(tx, self.dir(), &f.account.namespace, &f.account.account_id).await?;
        // The link comes before the rule, so `product_account_created` sees the company.
        self.auto_link(tx, f).await?;
        let linked = self.linked_company(tx, &f.account).await?;
        self.after_fact(
            tx,
            cx,
            Change::ProductAccount {
                linked: linked.as_ref(),
                fact: f,
            },
        )
        .await?;
        Ok(FeedOutcome::Applied)
    }

    /// A `product_usage` fact: the account's value for the day, ordered by `as_of`; the week item
    /// of the linked company is rebuilt from the stored values, so delivery order is irrelevant.
    pub(super) async fn product_usage(
        &self,
        tx: &mut Tx,
        _cx: &Ctx,
        known: Known,
        f: &ProductUsageFact,
    ) -> Result<FeedOutcome, Failure> {
        if let Some(company) = &known.company {
            self.lock_aggregates(tx, company.id).await?;
        }
        let done = sqlx::query(
            "INSERT INTO crm.account_usage (namespace, account_id, date, active_users_7d, as_of) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (namespace, account_id, date) DO UPDATE SET \
               active_users_7d = EXCLUDED.active_users_7d, as_of = EXCLUDED.as_of \
             WHERE account_usage.as_of < EXCLUDED.as_of",
        )
        .bind(&f.account.namespace)
        .bind(&f.account.account_id)
        .bind(f.date)
        .bind(i64::from(f.active_users_7d))
        .bind(f.as_of)
        .execute(&mut **tx)
        .await?;
        if done.rows_affected() == 0 {
            return Ok(FeedOutcome::Stale);
        }
        if let Some(company) = &known.company {
            self.rebuild_product_week(tx, company, f.date, &mut Refresh::Now)
                .await?;
        }
        Ok(FeedOutcome::Applied)
    }

    /// A `product_health` fact: the account's health, ordered by `as_of`, whether or not a rule
    /// fires (recoveries to `healthy` included).
    pub(super) async fn product_health(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        known: Known,
        f: &ProductHealthFact,
    ) -> Result<FeedOutcome, Failure> {
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT health FROM crm.product_account WHERE namespace = $1 AND account_id = $2 \
             FOR UPDATE",
        )
        .bind(&f.account.namespace)
        .bind(&f.account.account_id)
        .fetch_optional(&mut **tx)
        .await?
        .flatten();
        let done = sqlx::query(
            "INSERT INTO crm.product_account (namespace, account_id, name, health, health_as_of) \
             VALUES ($1, $2, $2, $3, $4) \
             ON CONFLICT (namespace, account_id) DO UPDATE SET health = EXCLUDED.health, \
               health_as_of = EXCLUDED.health_as_of \
             WHERE product_account.health_as_of IS NULL \
                OR product_account.health_as_of < EXCLUDED.health_as_of",
        )
        .bind(&f.account.namespace)
        .bind(&f.account.account_id)
        .bind(f.to.as_str())
        .bind(f.as_of)
        .execute(&mut **tx)
        .await?;
        if done.rows_affected() == 0 {
            return Ok(FeedOutcome::Stale);
        }
        // A health fact can be the first the CRM hears of an account; for a known one the row
        // is equal and the Directory writes nothing.
        mirror::mirror_account(tx, self.dir(), &f.account.namespace, &f.account.account_id).await?;
        if let Some(company) = &known.company {
            self.refresh_summary(tx, company.id).await?;
        }
        self.after_fact(
            tx,
            cx,
            Change::ProductHealth {
                company: known.company.as_ref(),
                fact: f,
                previous: previous.as_deref().and_then(ProductHealth::parse),
            },
        )
        .await?;
        Ok(FeedOutcome::Applied)
    }

    /// Rebuilds the `product.week` item of the ISO week of `date` from the stored usage of the
    /// company's linked accounts: the company total on the newest date any account reported in
    /// that week, an account without a value that day counting 0.
    pub(super) async fn rebuild_product_week(
        &self,
        tx: &mut Tx,
        company: &Resolved,
        date: Date,
        refresh: &mut Refresh<'_>,
    ) -> Result<(), Failure> {
        self.lock_aggregates(tx, company.id).await?;
        let civil = date.as_jiff();
        let monday = civil
            .checked_sub(jiff::Span::new().days(i64::from(civil.weekday().to_monday_zero_offset())))
            .map_err(|_| crate::service::unavailable("week"))?;
        let from = Date::from_jiff(monday).map_err(|_| crate::service::unavailable("week"))?;
        let to = Date::from_jiff(
            monday
                .checked_add(jiff::Span::new().days(6))
                .map_err(|_| crate::service::unavailable("week"))?,
        )
        .map_err(|_| crate::service::unavailable("week"))?;
        let rows = sqlx::query(
            "SELECT u.namespace, u.account_id, u.date, u.active_users_7d, u.as_of \
             FROM crm.account_usage u JOIN crm.company_account a \
               ON a.namespace = u.namespace AND a.account_id = u.account_id \
             WHERE a.company_id = $1 AND a.status = 'linked' AND u.date BETWEEN $2 AND $3",
        )
        .bind(company.id)
        .bind(from)
        .bind(to)
        .fetch_all(&mut **tx)
        .await?;
        let mut newest: Option<Date> = None;
        for row in &rows {
            let d: Date = row.try_get("date")?;
            newest = Some(newest.map_or(d, |n| n.max(d)));
        }
        let Some(newest) = newest else {
            // No linked account reports in this week any more (an account was unlinked).
            sqlx::query("DELETE FROM crm.timeline_item WHERE company_id = $1 AND dedupe_key = $2")
                .bind(company.id)
                .bind(format!("product.week:{}:{}", company.id, iso_week(date)))
                .execute(&mut **tx)
                .await?;
            return self.refresh_or_defer(tx, refresh, company.id).await;
        };
        let mut total: i64 = 0;
        let mut accounts: BTreeMap<String, i64> = BTreeMap::new();
        let mut as_of = None;
        for row in &rows {
            if row.try_get::<Date, _>("date")? != newest {
                continue;
            }
            let users: i64 = row.try_get("active_users_7d")?;
            let reference = format!(
                "{}:{}",
                row.try_get::<String, _>("namespace")?,
                row.try_get::<String, _>("account_id")?
            );
            total += users;
            accounts.insert(reference, users);
            let at: wrapt_core::Timestamp = row.try_get("as_of")?;
            as_of = Some(as_of.map_or(at, |m: wrapt_core::Timestamp| m.max(at)));
        }
        let item = FeedItem {
            kind: "product.week",
            source_module: "product",
            occurred_at: day_start(newest),
            dedupe_key: format!("product.week:{}:{}", company.id, iso_week(date)),
            visibility_ref: company.key.clone(),
            visibility_entity_id: company.id,
            subject_ref: None,
            data_class: None,
            payload: json!({
                "v": 1, "active_users_7d": total, "date": newest, "accounts": accounts,
            }),
            as_of,
        };
        match self
            .put_item_with(tx, company, &item, Mode::Replace, refresh)
            .await?
        {
            Put::Inserted(_) | Put::Updated(_) | Put::Stale => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------------- the links

/// A stored link row.
struct Stored {
    company: Uuid,
    source: LinkSource,
    status: AccountLinkStatus,
}

fn link_of(row: &sqlx::postgres::PgRow) -> Result<AccountLink, Failure> {
    let source: String = row.try_get("link_source")?;
    let status: String = row.try_get("status")?;
    Ok(AccountLink {
        account_ref: format!(
            "{}:{}",
            row.try_get::<String, _>("namespace")?,
            row.try_get::<String, _>("account_id")?
        ),
        name: row.try_get("name")?,
        link_source: LinkSource::parse(&source).ok_or_else(|| unavailable("link source"))?,
        status: AccountLinkStatus::parse(&status).ok_or_else(|| unavailable("link status"))?,
        linked_at: row.try_get::<Timestamp, _>("linked_at")?,
    })
}

/// The accounts linked to a company (and, with `all`, those unlinked by hand), oldest link first,
/// with the account's name when the CRM has heard of it.
pub(crate) async fn accounts_of(
    tx: &mut Tx,
    company: Uuid,
    all: bool,
) -> Result<Vec<AccountLink>, Failure> {
    let rows = sqlx::query(
        "SELECT a.namespace, a.account_id, a.link_source, a.status, a.linked_at, p.name \
         FROM crm.company_account a LEFT JOIN crm.product_account p \
           ON p.namespace = a.namespace AND p.account_id = a.account_id \
         WHERE a.company_id = $1 AND ($2 OR a.status = 'linked') \
         ORDER BY a.linked_at, a.namespace, a.account_id",
    )
    .bind(company)
    .bind(all)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(link_of).collect()
}

impl Service {
    /// Whether a member email domain says nothing about the customer: the workspace's own
    /// domains and the CRM's `internal`, `ignored`, `free_mail` and `disposable` domain rules.
    async fn domain_excluded(&self, tx: &mut Tx, raw: &str) -> Result<Option<String>, Failure> {
        let (Ok(host), Ok(domain)) = (normalize_host(raw), normalize_domain(raw)) else {
            return Ok(None);
        };
        let internal = self
            .deps
            .identity
            .config()
            .workspace_domains
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&host) || d.eq_ignore_ascii_case(&domain));
        if internal {
            return Ok(None);
        }
        let ruled: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM crm.domain_rule WHERE pattern = ANY($1) \
               AND kind IN ('internal', 'ignored', 'free_mail', 'disposable'))",
        )
        .bind(vec![host, domain.clone()])
        .fetch_one(&mut **tx)
        .await?;
        Ok((!ruled).then_some(domain))
    }

    /// The company held by the business domain that has at least half of the account's admins.
    /// The denominator is every admin, so a free-mail majority never links; a tie between
    /// domains, or a top domain no company holds, gives nothing.
    async fn admin_company(
        &self,
        tx: &mut Tx,
        domains: &[DomainAdmins],
    ) -> Result<Option<Resolved>, Failure> {
        let total: u64 = domains.iter().map(|d| u64::from(d.admins)).sum();
        let mut tally: BTreeMap<String, u64> = BTreeMap::new();
        for d in domains {
            if let Some(domain) = self.domain_excluded(tx, &d.domain).await? {
                *tally.entry(domain).or_default() += u64::from(d.admins);
            }
        }
        let Some(top) = tally.values().copied().max() else {
            return Ok(None);
        };
        let leaders: Vec<&String> = tally
            .iter()
            .filter(|(_, n)| **n == top)
            .map(|(d, _)| d)
            .collect();
        if total == 0 || top * 2 < total || leaders.len() != 1 {
            return Ok(None);
        }
        self.resolve(tx, &CompanyKey::Domain(leaders[0].clone()))
            .await
    }

    /// The stored link of an account, locked. The account's lock is taken first, so it holds
    /// when no row exists yet: an automatic and a manual link of one account run one after the
    /// other.
    async fn link_row(&self, tx: &mut Tx, account: &AccountRef) -> Result<Option<Stored>, Failure> {
        lock_account(tx, account).await?;
        let row = sqlx::query(
            "SELECT company_id, link_source, status FROM crm.company_account \
             WHERE namespace = $1 AND account_id = $2 FOR UPDATE",
        )
        .bind(&account.namespace)
        .bind(&account.account_id)
        .fetch_optional(&mut **tx)
        .await?;
        row.map(|r| {
            let source: String = r.try_get("link_source")?;
            let status: String = r.try_get("status")?;
            Ok(Stored {
                company: r.try_get("company_id")?,
                source: LinkSource::parse(&source).ok_or_else(|| unavailable("link source"))?,
                status: AccountLinkStatus::parse(&status)
                    .ok_or_else(|| unavailable("link status"))?,
            })
        })
        .transpose()
    }

    /// Links the account of a `product_account` fact by its admin domains, unless a person has
    /// decided (a `manual` row stays as it is).
    async fn auto_link(&self, tx: &mut Tx, f: &ProductAccountFact) -> Result<(), Failure> {
        let existing = self.link_row(tx, &f.account).await?;
        if existing
            .as_ref()
            .is_some_and(|r| r.source == LinkSource::Manual)
        {
            return Ok(());
        }
        let Some(company) = self.admin_company(tx, &f.admin_domains).await? else {
            return Ok(());
        };
        if existing
            .as_ref()
            .is_some_and(|r| r.company == company.id && r.status == AccountLinkStatus::Linked)
        {
            return Ok(());
        }
        self.write_link(tx, &f.account, existing, &company, LinkSource::Auto)
            .await
    }

    /// Points the account at `company`, emits the events of the change and rebuilds the weekly
    /// items and summaries of both companies.
    async fn write_link(
        &self,
        tx: &mut Tx,
        account: &AccountRef,
        previous: Option<Stored>,
        company: &Resolved,
        source: LinkSource,
    ) -> Result<(), Failure> {
        let now = self.deps.clock.now();
        let written = sqlx::query(
            "INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, \
             status, linked_at, updated_at) VALUES ($1, $2, $3, $4, 'linked', $5, $5) \
             ON CONFLICT (namespace, account_id) DO UPDATE SET company_id = EXCLUDED.company_id, \
               link_source = EXCLUDED.link_source, status = 'linked', \
               linked_at = EXCLUDED.linked_at, updated_at = EXCLUDED.updated_at \
             WHERE $4 = 'manual' OR crm.company_account.link_source <> 'manual'",
        )
        .bind(&account.namespace)
        .bind(&account.account_id)
        .bind(company.id)
        .bind(source.as_str())
        .bind(now)
        .execute(&mut **tx)
        .await?;
        if written.rows_affected() == 0 {
            // A manual decision stands; an automatic link never replaces it.
            return Ok(());
        }
        // The company the account joins, and the one it leaves.
        mirror::mirror_company(tx, self.dir(), company.id).await?;
        if let Some(old) = previous.as_ref().filter(|r| r.company != company.id) {
            mirror::mirror_company(tx, self.dir(), old.company).await?;
        }
        let mut touched = vec![company.id];
        if let Some(old) = previous.filter(|r| r.status == AccountLinkStatus::Linked) {
            self.link_event(tx, old.company, account, old.source, false)
                .await?;
            touched.push(old.company);
        }
        self.link_event(tx, company.id, account, source, true)
            .await?;
        self.rebuild_after_link(tx, account, &touched).await
    }

    async fn link_event(
        &self,
        tx: &mut Tx,
        company: Uuid,
        account: &AccountRef,
        source: LinkSource,
        linked: bool,
    ) -> Result<(), Failure> {
        let row =
            repo::read_company(tx, &Principal::system(), Which::Id(company), true, false).await?;
        let (kind, account_ref, company_key) = (
            if linked {
                "crm.company_account.linked"
            } else {
                "crm.company_account.unlinked"
            },
            account.to_string(),
            row.key(),
        );
        let acl = acl_snapshot(&row.guard())?;
        if linked {
            self.emit(
                tx,
                kind,
                &row.key(),
                row.id,
                row.version,
                &CompanyAccountLinkedV1 {
                    company: company_key,
                    account_ref,
                    link_source: source,
                },
                acl,
                serde_json::Map::new(),
            )
            .await
        } else {
            self.emit(
                tx,
                kind,
                &row.key(),
                row.id,
                row.version,
                &CompanyAccountUnlinkedV1 {
                    company: company_key,
                    account_ref,
                    link_source: source,
                },
                acl,
                serde_json::Map::new(),
            )
            .await
        }
    }

    /// After a link change: the weekly items of every week the account reported in, and the
    /// summary, of each company the change touched.
    pub(crate) async fn rebuild_after_link(
        &self,
        tx: &mut Tx,
        account: &AccountRef,
        companies: &[Uuid],
    ) -> Result<(), Failure> {
        self.rebuild_after_link_with(tx, account, companies, &mut Refresh::Now)
            .await
    }

    /// [`rebuild_after_link`](Self::rebuild_after_link) with the summary refresh either done
    /// once at the end, or recorded for the caller (a merge rebuilds many accounts of one
    /// survivor and refreshes it once).
    pub(crate) async fn rebuild_after_link_with(
        &self,
        tx: &mut Tx,
        account: &AccountRef,
        companies: &[Uuid],
        refresh: &mut Refresh<'_>,
    ) -> Result<(), Failure> {
        // Locks in id order, so two moves in opposite directions cannot wait on each other.
        let ordered: BTreeSet<Uuid> = companies.iter().copied().collect();
        for id in &ordered {
            self.lock_aggregates(tx, *id).await?;
        }
        let dates: Vec<Date> = sqlx::query_scalar(
            "SELECT date FROM crm.account_usage WHERE namespace = $1 AND account_id = $2 \
             ORDER BY date",
        )
        .bind(&account.namespace)
        .bind(&account.account_id)
        .fetch_all(&mut **tx)
        .await?;
        let mut weeks: BTreeSet<String> = BTreeSet::new();
        let dates: Vec<Date> = dates
            .into_iter()
            .filter(|d| weeks.insert(iso_week(*d)))
            .collect();
        // Every week of every company is rebuilt first, deferring the summaries; each company's
        // summary is then refreshed once.
        let mut later: BTreeSet<Uuid> = BTreeSet::new();
        for id in &ordered {
            let Some(company) = self.resolve(tx, &CompanyKey::Company(*id)).await? else {
                continue;
            };
            for date in &dates {
                self.rebuild_product_week(tx, &company, *date, &mut Refresh::Later(&mut later))
                    .await?;
            }
            later.insert(company.id);
        }
        match refresh {
            Refresh::Now => {
                self.refresh_summaries(tx, &later.into_iter().collect::<Vec<_>>())
                    .await
            }
            Refresh::Later(set) => {
                set.extend(later);
                Ok(())
            }
        }
    }

    /// The accounts of a company the caller may read, linked or unlinked by hand.
    pub(crate) async fn company_accounts_in(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<AccountLink>, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(wrapt_crm_api::COMPANY, key).ok_or(CrmError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let company = repo::read_company(&mut tx, cx.principal(), which, false, false).await?;
        require_row(cx, Action::Read, &company.guard())?;
        let links = accounts_of(&mut tx, company.id, true).await?;
        tx.rollback().await?;
        Ok(links)
    }

    /// Links an account to a company by hand: an override that moves the account and that
    /// automatic linking never undoes.
    pub(crate) async fn link_account_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: LinkAccount,
    ) -> Result<AccountLink, Failure> {
        self.signal_writer(cx)?;
        let account = AccountRef::parse(&input.account_ref)
            .map_err(|_| invalid("/account_ref", "The account must read namespace:id."))?;
        let which = repo::parse_key(wrapt_crm_api::COMPANY, key).ok_or(CrmError::NotFound)?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, account) = (s.clone(), caller.clone(), account.clone());
            Box::pin(async move {
                let company =
                    repo::read_company(tx, cx.principal(), which, false, true).await?;
                require_row(&cx, Action::Write, &company.guard())?;
                let resolved = Resolved {
                    id: company.id,
                    key: company.key(),
                    hidden: company.status == "hidden",
                };
                let existing = s.link_row(tx, &account).await?;
                // A move also changes the company the account leaves.
                if let Some(r) = existing
                    .as_ref()
                    .filter(|r| r.company != company.id && r.status == AccountLinkStatus::Linked)
                {
                    let previous =
                        repo::read_company(tx, cx.principal(), Which::Id(r.company), false, true)
                            .await?;
                    require_row(&cx, Action::Write, &previous.guard())?;
                }
                match &existing {
                    Some(r) if r.company == company.id && r.status == AccountLinkStatus::Linked => {
                        // Already there: pin it as a manual link, no change to announce.
                        sqlx::query(
                            "UPDATE crm.company_account SET link_source = 'manual', updated_at = $3 \
                             WHERE namespace = $1 AND account_id = $2 AND link_source <> 'manual'",
                        )
                        .bind(&account.namespace)
                        .bind(&account.account_id)
                        .bind(s.deps.clock.now())
                        .execute(&mut **tx)
                        .await?;
                        mirror::mirror_company(tx, s.dir(), company.id).await?;
                    }
                    _ => {
                        s.write_link(tx, &account, existing, &resolved, LinkSource::Manual).await?;
                    }
                }
                let links = accounts_of(tx, company.id, true).await?;
                links
                    .into_iter()
                    .find(|l| l.account_ref == account.to_string())
                    .ok_or_else(|| Failure::Error(unavailable("account link")))
            })
        })
        .await
    }

    /// Unlinks an account from a company by hand. The row stays as `manual` and `unlinked`, so
    /// automatic linking does not bring the account back.
    pub(crate) async fn unlink_account_in(
        &self,
        cx: &Ctx,
        key: &str,
        account_ref: &str,
    ) -> Result<(), Failure> {
        self.signal_writer(cx)?;
        let account = AccountRef::parse(account_ref)
            .map_err(|_| invalid("/account_ref", "The account must read namespace:id."))?;
        let which = repo::parse_key(wrapt_crm_api::COMPANY, key).ok_or(CrmError::NotFound)?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, account) = (s.clone(), caller.clone(), account.clone());
            Box::pin(async move {
                let company = repo::read_company(tx, cx.principal(), which, false, true).await?;
                require_row(&cx, Action::Write, &company.guard())?;
                let row = s
                    .link_row(tx, &account)
                    .await?
                    .filter(|r| r.company == company.id)
                    .ok_or(CrmError::NotFound)?;
                if row.status == AccountLinkStatus::Unlinked {
                    return Ok(());
                }
                sqlx::query(
                    "UPDATE crm.company_account SET status = 'unlinked', link_source = 'manual', \
                     updated_at = $3 WHERE namespace = $1 AND account_id = $2",
                )
                .bind(&account.namespace)
                .bind(&account.account_id)
                .bind(s.deps.clock.now())
                .execute(&mut **tx)
                .await?;
                mirror::mirror_company(tx, s.dir(), company.id).await?;
                s.link_event(tx, company.id, &account, row.source, false)
                    .await?;
                s.rebuild_after_link(tx, &account, &[company.id]).await
            })
        })
        .await
    }
}

/// Takes the account's link lock for the rest of the transaction (blocking). It is taken before
/// any row exists, so an automatic and a manual link of one account run one after the other,
/// and it comes first in the lock order (see `product_account`).
async fn lock_account(tx: &mut Tx, account: &AccountRef) -> Result<(), Failure> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('crm.link:' || $1 || ':' || $2, 0))",
    )
    .bind(&account.namespace)
    .bind(&account.account_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
