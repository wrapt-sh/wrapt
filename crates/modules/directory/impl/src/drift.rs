//! The drift checker (ADR-0126 section 4, plan DR3 task 8, design D7). It reads the source's
//! side (the CRM) through [`MirrorSource`], compares it with the Directory's rows (the row, the
//! current identifiers and relations the source asserts) and reports how many entities differ.
//! It never repairs: a difference is a write that skipped the handle (the previous binary after
//! a rollback), and the back-fill repairs it on roll-forward. A difference is looked at again
//! once before it counts, so a write that commits between the two reads is not drift.
//!
//! The count goes to `directory.sync_state`, to a log line with counts only (no names, addresses
//! or domains) and to a metric. The repo has no metrics crate yet (ADR-0017 follow-up); the
//! convention of the jobs module is a `tracing` event with a target, `metric` and `value`, which
//! this follows with the target `wrapt_directory::metrics`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::time::Duration;

use sqlx::{PgConnection, Row};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{
    AccountUpsert, DirectoryError, DomainRule, MatchOverride, MirrorSelect, MirrorSource,
    OrganizationMirror, PersonMirror, RuleSet,
};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;
use crate::reads::{organizations_by_ids, people_by_ids, rule_set};

/// The job kind.
pub const DRIFT_CHECK_KIND: &str = "directory.drift_check";
/// Entities compared per page of a full run.
const PAGE: i64 = 500;
/// Entities per kind in a sample run unless the job's arguments say otherwise.
const SAMPLE: usize = 200;
/// Directory entities named at most per window as missing from the source.
const EXTRAS: i64 = 1_000;

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// How much one run compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftMode {
    /// Up to this many entities of each kind, from a random place in id order.
    Sample(usize),
    /// Every entity.
    Full,
}

/// What a run found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DriftReport {
    /// Entities read from the source (people, organizations and accounts).
    pub checked: u64,
    /// Entities that differ between the source and the Directory.
    pub drift: u64,
    /// Whether this was a full run.
    pub full: bool,
    /// The run did nothing: there is no source to compare with.
    pub skipped: bool,
}

fn failure(error: &wrapt_db::DbError) -> DirectoryError {
    crate::writes::db_error(error)
}

fn read_failure(error: sqlx::Error) -> DirectoryError {
    failure(&wrapt_db::DbError::from_sqlx(error))
}

/// One current identifier or relation, as a comparable tuple: project, value (or the target) and
/// the extras (`match_key`, primary flag; empty for relations).
type Fact = (Uuid, String, Option<String>, bool);

/// Compares the CRM's rows with the Directory's. Cheap to clone.
#[derive(Clone)]
pub struct DirectoryDrift {
    db: Db,
    source: Option<Arc<dyn MirrorSource>>,
}

impl std::fmt::Debug for DirectoryDrift {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryDrift").finish_non_exhaustive()
    }
}

impl DirectoryDrift {
    /// A checker over the Directory's database and the source it compares with (`None` while the
    /// plugin that owns the source is not enabled: a run then does nothing).
    #[must_use]
    pub fn new(db: Db, source: Option<Arc<dyn MirrorSource>>) -> Self {
        Self { db, source }
    }

    /// One run: compares, records the result in `sync_state`, logs and exports it.
    ///
    /// # Errors
    /// A failure to read either side or to record the result.
    pub async fn check(&self, cx: &Ctx, mode: DriftMode) -> Result<DriftReport, DirectoryError> {
        let full = matches!(mode, DriftMode::Full);
        let Some(source) = self.source.clone() else {
            return Ok(DriftReport {
                full,
                skipped: true,
                ..DriftReport::default()
            });
        };
        let mut report = DriftReport {
            full,
            ..DriftReport::default()
        };
        self.people(cx, &*source, mode, &mut report).await?;
        self.organizations(cx, &*source, mode, &mut report).await?;
        self.accounts(cx, &*source, mode, &mut report).await?;
        self.rules(cx, &*source, &mut report).await?;
        self.record(cx, &report).await?;
        let mode_label = if full { "full" } else { "sample" };
        tracing::info!(
            checked = report.checked,
            drift = report.drift,
            mode = mode_label,
            "directory drift check"
        );
        tracing::info!(
            target: "wrapt_directory::metrics",
            metric = "directory_drift_count",
            value = report.drift,
            mode = mode_label
        );
        Ok(report)
    }

    /// A full run records its count; a sample run records its time, and its count only when it
    /// found something (a clean sample says nothing about the rows it did not read).
    async fn record(&self, cx: &Ctx, report: &DriftReport) -> Result<(), DirectoryError> {
        let drift = i64::try_from(report.drift).unwrap_or(i64::MAX);
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| failure(&e))?;
        crate::writes::seed_sync_state(&mut tx)
            .await
            .map_err(read_failure)?;
        sqlx::query(
            "UPDATE directory.sync_state SET last_drift_at = now(), \
             last_drift_full_at = CASE WHEN $1 THEN now() ELSE last_drift_full_at END, \
             last_drift_count = CASE WHEN $1 OR $2 > 0 THEN $2 ELSE last_drift_count END",
        )
        .bind(report.full)
        .bind(drift)
        .execute(&mut *tx)
        .await
        .map_err(read_failure)?;
        tx.commit().await.map_err(|e| failure(&e))?;
        Ok(())
    }

    // ---- rules ---------------------------------------------------------------------------

    /// The domain rules and match overrides, compared whole on every run (the tables are small).
    /// Nothing is compared before the first copy of the rules (`rules_copied_at`): until then the
    /// Directory has none and readiness already says so. A difference is looked at again once;
    /// every rule or override that differs, is missing or is extra counts as one.
    async fn rules(
        &self,
        cx: &Ctx,
        source: &dyn MirrorSource,
        report: &mut DriftReport,
    ) -> Result<(), DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| failure(&e))?;
        // No row (a purge deleted it) is the seeded one: the rules were never copied.
        let copied: Option<bool> =
            sqlx::query_scalar("SELECT rules_copied_at IS NOT NULL FROM directory.sync_state")
                .fetch_optional(&mut *tx)
                .await
                .map_err(read_failure)?;
        let _ = tx.rollback().await;
        if !copied.unwrap_or(false) {
            return Ok(());
        }
        let Some(want) = source.rules(cx).await? else {
            return Ok(());
        };
        if self.differing_rules(cx, &want).await? == 0 {
            return Ok(());
        }
        let Some(second) = source.rules(cx).await? else {
            return Ok(());
        };
        report.drift += self.differing_rules(cx, &second).await?;
        Ok(())
    }

    async fn differing_rules(&self, cx: &Ctx, want: &RuleSet) -> Result<u64, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| failure(&e))?;
        let have = rule_set(&mut tx).await;
        let _ = tx.rollback().await;
        let have = have.map_err(read_failure)?;
        let rules: HashMap<&str, &DomainRule> = have
            .domain_rules
            .iter()
            .map(|r| (r.pattern.as_str(), r))
            .collect();
        let wanted: HashMap<&str, &DomainRule> = want
            .domain_rules
            .iter()
            .map(|r| (r.pattern.as_str(), r))
            .collect();
        let overrides: HashMap<Uuid, &MatchOverride> =
            have.overrides.iter().map(|r| (r.id, r)).collect();
        let wanted_overrides: HashMap<Uuid, &MatchOverride> =
            want.overrides.iter().map(|r| (r.id, r)).collect();
        let mut n = 0u64;
        for key in rules.keys().chain(wanted.keys()).collect::<BTreeSet<_>>() {
            n += u64::from(rules.get(*key) != wanted.get(*key));
        }
        for key in overrides
            .keys()
            .chain(wanted_overrides.keys())
            .collect::<BTreeSet<_>>()
        {
            n += u64::from(overrides.get(key) != wanted_overrides.get(key));
        }
        Ok(n)
    }

    // ---- people --------------------------------------------------------------------------

    async fn people(
        &self,
        cx: &Ctx,
        source: &dyn MirrorSource,
        mode: DriftMode,
        report: &mut DriftReport,
    ) -> Result<(), DirectoryError> {
        let mut next = Some(self.first(cx, "person", mode).await?);
        while let Some((select, lo, upper)) = next.take() {
            let page = source.people(cx, select).await?;
            let (len, last) = (page.len(), page.last().map(|p| p.upsert.id));
            self.people_page(cx, source, page, lo, upper.resolve(last, len), report)
                .await?;
            next = upper.next(last, len, lo);
        }
        Ok(())
    }

    async fn people_page(
        &self,
        cx: &Ctx,
        source: &dyn MirrorSource,
        page: Vec<PersonMirror>,
        lo: Option<Uuid>,
        hi: Option<Uuid>,
        report: &mut DriftReport,
    ) -> Result<(), DirectoryError> {
        report.checked += page.len() as u64;
        let ids: Vec<Uuid> = page.iter().map(|p| p.upsert.id).collect();
        let mut again = self.differing_people(cx, source.plugin(), &page).await?;
        let extras = self
            .extra_ids(cx, "person", source.plugin(), lo, hi, &ids)
            .await?;
        if again.is_empty() && extras.is_empty() {
            return Ok(());
        }
        again.extend(extras.iter().copied());
        let second = source.people(cx, MirrorSelect::Ids(again)).await?;
        let seen: HashSet<Uuid> = second.iter().map(|p| p.upsert.id).collect();
        let still = self.differing_people(cx, source.plugin(), &second).await?;
        let orphans = extras.iter().filter(|id| !seen.contains(id)).count();
        report.drift += (still.len() + orphans) as u64;
        Ok(())
    }

    /// The people whose row, addresses or affiliations differ from the Directory's.
    async fn differing_people(
        &self,
        cx: &Ctx,
        plugin: &str,
        mirrors: &[PersonMirror],
    ) -> Result<Vec<Uuid>, DirectoryError> {
        if mirrors.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<Uuid> = mirrors.iter().map(|m| m.upsert.id).collect();
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| failure(&e))?;
        let people: HashMap<Uuid, _> = people_by_ids(&mut tx, &ids)
            .await
            .map_err(read_failure)?
            .into_iter()
            .map(|p| (p.row.id, p))
            .collect();
        let emails = identifiers(&mut tx, &ids, "email", plugin).await?;
        let works = relations(&mut tx, &ids, "works_at", plugin).await?;
        let employers: Vec<Uuid> = mirrors
            .iter()
            .flat_map(|m| m.works_at.iter().map(|r| r.to_id))
            .collect();
        let released = in_trash_of(&mut tx, &employers, plugin).await?;
        let _ = tx.rollback().await;
        let mut bad = Vec::new();
        for m in mirrors {
            let id = m.upsert.id;
            let want_emails: BTreeSet<Fact> = m
                .emails
                .iter()
                .map(|e| {
                    (
                        e.project_id,
                        e.value.clone(),
                        e.match_key.clone(),
                        e.is_primary,
                    )
                })
                .collect();
            let want_works: BTreeSet<Fact> = m
                .works_at
                .iter()
                .filter(|r| !released.contains(&r.to_id))
                .map(|r| (r.project_id, r.to_id.to_string(), None, false))
                .collect();
            // A person the plugin deleted while another plugin still asserts it stays as it is,
            // without the plugin's source and assertions (release R2, ADR-0126 section 10).
            let released = m.upsert.status == wrapt_directory_api::PersonStatus::Trashed
                && people
                    .get(&id)
                    .is_some_and(|p| !p.sources.iter().any(|s| s == plugin));
            let same = released
                || (people.get(&id).map(|p| &p.row) == Some(&m.upsert)
                    && emails.get(&id).cloned().unwrap_or_default() == want_emails
                    && works.get(&id).cloned().unwrap_or_default() == want_works);
            if !same {
                bad.push(id);
            }
        }
        Ok(bad)
    }

    // ---- organizations -------------------------------------------------------------------

    async fn organizations(
        &self,
        cx: &Ctx,
        source: &dyn MirrorSource,
        mode: DriftMode,
        report: &mut DriftReport,
    ) -> Result<(), DirectoryError> {
        let mut next = Some(self.first(cx, "organization", mode).await?);
        while let Some((select, lo, upper)) = next.take() {
            let page = source.organizations(cx, select).await?;
            let (len, last) = (page.len(), page.last().map(|p| p.upsert.id));
            let hi = upper.resolve(last, len);
            next = upper.next(last, len, lo);
            report.checked += page.len() as u64;
            let ids: Vec<Uuid> = page.iter().map(|p| p.upsert.id).collect();
            let mut again = self
                .differing_organizations(cx, source.plugin(), &page)
                .await?;
            let extras = self
                .extra_ids(cx, "organization", source.plugin(), lo, hi, &ids)
                .await?;
            if again.is_empty() && extras.is_empty() {
                continue;
            }
            again.extend(extras.iter().copied());
            let second = source.organizations(cx, MirrorSelect::Ids(again)).await?;
            let seen: HashSet<Uuid> = second.iter().map(|p| p.upsert.id).collect();
            let still = self
                .differing_organizations(cx, source.plugin(), &second)
                .await?;
            let orphans = extras.iter().filter(|id| !seen.contains(id)).count();
            report.drift += (still.len() + orphans) as u64;
        }
        Ok(())
    }

    /// The organizations whose row, domains or account links differ from the Directory's.
    async fn differing_organizations(
        &self,
        cx: &Ctx,
        plugin: &str,
        mirrors: &[OrganizationMirror],
    ) -> Result<Vec<Uuid>, DirectoryError> {
        if mirrors.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<Uuid> = mirrors.iter().map(|m| m.upsert.id).collect();
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| failure(&e))?;
        let rows: HashMap<Uuid, _> = organizations_by_ids(&mut tx, &ids)
            .await
            .map_err(read_failure)?
            .into_iter()
            .map(|o| (o.row.id, o.row))
            .collect();
        let domains = identifiers(&mut tx, &ids, "domain", plugin).await?;
        let billed = billed_as(&mut tx, &ids, plugin).await?;
        let released = in_trash_of(&mut tx, &ids, plugin).await?;
        let _ = tx.rollback().await;
        let mut bad = Vec::new();
        for m in mirrors {
            let id = m.upsert.id;
            let want_domains: BTreeSet<Fact> = m
                .domains
                .iter()
                .map(|e| {
                    (
                        e.project_id,
                        e.value.clone(),
                        e.match_key.clone(),
                        e.is_primary,
                    )
                })
                .collect();
            let want_billed: BTreeSet<Fact> = m
                .links
                .iter()
                .filter(|l| l.linked)
                .map(|l| {
                    (
                        m.upsert.project_id,
                        format!("{}:{}", l.account.namespace, l.account.account_id),
                        None,
                        false,
                    )
                })
                .collect();
            // An organization the plugin deleted while another plugin asserts it stays without the
            // plugin's source and assertions, as a person does.
            let kept = m.upsert.status == wrapt_directory_api::OrganizationStatus::Trashed
                && released.contains(&id);
            let same = kept
                || (rows.get(&id) == Some(&m.upsert)
                    && domains.get(&id).cloned().unwrap_or_default() == want_domains
                    && billed.get(&id).cloned().unwrap_or_default() == want_billed);
            if !same {
                bad.push(id);
            }
        }
        Ok(bad)
    }

    // ---- accounts ------------------------------------------------------------------------

    async fn accounts(
        &self,
        cx: &Ctx,
        source: &dyn MirrorSource,
        mode: DriftMode,
        report: &mut DriftReport,
    ) -> Result<(), DirectoryError> {
        let (limit, once) = match mode {
            DriftMode::Full => (PAGE, false),
            DriftMode::Sample(n) => (i64::try_from(n.max(1)).unwrap_or(PAGE), true),
        };
        let mut after: Option<(String, String)> = None;
        loop {
            let page = source.accounts(cx, after.clone(), limit).await?;
            report.checked += page.len() as u64;
            let mut bad = self.differing_accounts(cx, &page).await?;
            if bad > 0 {
                let second = source.accounts(cx, after.clone(), limit).await?;
                bad = self.differing_accounts(cx, &second).await?;
                report.drift += bad as u64;
            }
            let full_page = i64::try_from(page.len()).is_ok_and(|n| n == limit);
            let Some(last) = page.last() else { break };
            if once || !full_page {
                break;
            }
            after = Some((last.namespace.clone(), last.account_id.clone()));
        }
        Ok(())
    }

    /// How many of the accounts are missing from the Directory or carry another name.
    async fn differing_accounts(
        &self,
        cx: &Ctx,
        accounts: &[AccountUpsert],
    ) -> Result<usize, DirectoryError> {
        if accounts.is_empty() {
            return Ok(0);
        }
        let keys: Vec<String> = accounts
            .iter()
            .map(|a| format!("{}:{}", a.namespace, a.account_id))
            .collect();
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| failure(&e))?;
        let rows = sqlx::query(
            "SELECT external_key, name FROM directory.account WHERE external_key = ANY($1)",
        )
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await
        .map_err(read_failure)?;
        let _ = tx.rollback().await;
        let mut have: HashMap<String, Option<String>> = HashMap::new();
        for row in &rows {
            have.insert(
                row.try_get("external_key").map_err(read_failure)?,
                row.try_get("name").map_err(read_failure)?,
            );
        }
        Ok(accounts
            .iter()
            .zip(&keys)
            .filter(|(a, key)| have.get(*key) != Some(&a.name))
            .count())
    }

    // ---- windows -------------------------------------------------------------------------

    /// The first read of a run over one table: its select, the lower bound of the id window it
    /// covers and how the window continues. A full run reads page after page; a sample is one
    /// read from a random id, with the start of the table behind it when the end came first.
    async fn first(
        &self,
        cx: &Ctx,
        table: &str,
        mode: DriftMode,
    ) -> Result<(MirrorSelect, Option<Uuid>, Upper), DirectoryError> {
        match mode {
            DriftMode::Full => Ok((
                MirrorSelect::After {
                    after: None,
                    limit: PAGE,
                },
                None,
                Upper::Paged,
            )),
            DriftMode::Sample(n) => {
                let n = i64::try_from(n.max(1)).unwrap_or(PAGE);
                let pivot = self.pivot(cx, table).await?;
                Ok((
                    MirrorSelect::After {
                        after: pivot,
                        limit: n,
                    },
                    pivot,
                    Upper::Sample(n),
                ))
            }
        }
    }

    /// A random id between the table's first and last (ids are time ordered, so a random number
    /// over the whole id space would almost always land past the last row).
    async fn pivot(&self, cx: &Ctx, table: &str) -> Result<Option<Uuid>, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| failure(&e))?;
        let first: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM directory.{table} ORDER BY id LIMIT 1"
        )))
        .fetch_optional(&mut *tx)
        .await
        .map_err(read_failure)?;
        let last: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM directory.{table} ORDER BY id DESC LIMIT 1"
        )))
        .fetch_optional(&mut *tx)
        .await
        .map_err(read_failure)?;
        let _ = tx.rollback().await;
        let (Some(first), Some(last)) = (first, last) else {
            return Ok(None);
        };
        let (lo, hi) = (first.as_u128(), last.as_u128());
        let span = (hi - lo).saturating_add(1);
        Ok(Some(Uuid::from_u128(lo + random() % span)))
    }

    /// Directory entities of the source in the id window `(lo, hi]` that the source's page did not
    /// return.
    async fn extra_ids(
        &self,
        cx: &Ctx,
        table: &str,
        plugin: &str,
        lo: Option<Uuid>,
        hi: Option<Uuid>,
        present: &[Uuid],
    ) -> Result<Vec<Uuid>, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| failure(&e))?;
        let ids = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM directory.{table} WHERE $4 = ANY(sources) \
             AND ($1::uuid IS NULL OR id > $1) AND ($2::uuid IS NULL OR id <= $2) \
             AND NOT (id = ANY($3)) ORDER BY id LIMIT {EXTRAS}"
        )))
        .bind(lo)
        .bind(hi)
        .bind(present)
        .bind(plugin)
        .fetch_all(&mut *tx)
        .await
        .map_err(read_failure)?;
        let _ = tx.rollback().await;
        Ok(ids)
    }
}

/// How the upper bound of a read's window follows from the page it returned.
#[derive(Debug, Clone, Copy)]
enum Upper {
    /// A full run's page: up to its last id when it is full, to the end when it is the last.
    Paged,
    /// A sample's page of this size: the same rule.
    Sample(i64),
}

impl Upper {
    fn resolve(self, last: Option<Uuid>, len: usize) -> Option<Uuid> {
        let size = match self {
            Self::Paged => PAGE,
            Self::Sample(n) => n,
        };
        if i64::try_from(len).is_ok_and(|n| n >= size) {
            last
        } else {
            None
        }
    }

    /// The read that follows one that returned `len` rows ending at `last`, from a window that
    /// began after `lo`.
    fn next(
        self,
        last: Option<Uuid>,
        len: usize,
        lo: Option<Uuid>,
    ) -> Option<(MirrorSelect, Option<Uuid>, Self)> {
        let len = i64::try_from(len).unwrap_or(i64::MAX);
        match self {
            Self::Paged if len >= PAGE => Some((
                MirrorSelect::After {
                    after: last,
                    limit: PAGE,
                },
                last,
                Self::Paged,
            )),
            Self::Sample(n) if len < n && lo.is_some() => Some((
                MirrorSelect::After {
                    after: None,
                    limit: n - len,
                },
                None,
                Self::Sample(n - len),
            )),
            _ => None,
        }
    }
}

fn random() -> u128 {
    let state = std::collections::hash_map::RandomState::new();
    let mut hi = state.build_hasher();
    hi.write_u8(1);
    let mut lo = state.build_hasher();
    lo.write_u8(2);
    (u128::from(hi.finish()) << 64) | u128::from(lo.finish())
}

/// The organizations among `ids` that `plugin` holds in its own trash while another plugin keeps
/// them: the plugin asserts nothing about them.
async fn in_trash_of(
    c: &mut PgConnection,
    ids: &[Uuid],
    plugin: &str,
) -> Result<HashSet<Uuid>, DirectoryError> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM directory.organization WHERE id = ANY($1) AND $2 = ANY(trashed_by) \
         AND NOT ($2 = ANY(sources))",
    )
    .bind(ids)
    .bind(plugin)
    .fetch_all(c)
    .await
    .map_err(read_failure)?;
    Ok(ids.into_iter().collect())
}

/// The current identifiers of `kind` on the entities that `plugin` supports with a current
/// assertion, per entity.
async fn identifiers(
    c: &mut PgConnection,
    ids: &[Uuid],
    kind: &str,
    plugin: &str,
) -> Result<HashMap<Uuid, BTreeSet<Fact>>, DirectoryError> {
    let rows = sqlx::query(
        "SELECT i.entity_id, i.project_id, i.value_norm, i.match_key, i.is_primary \
         FROM directory.identifier i \
         WHERE i.entity_id = ANY($1) AND i.kind = $2 AND i.valid_to IS NULL \
           AND EXISTS (SELECT 1 FROM directory.identifier_assertion a \
                       WHERE a.identifier_id = i.id AND a.source_plugin = $3 AND a.valid_to IS NULL)",
    )
    .bind(ids)
    .bind(kind)
    .bind(plugin)
    .fetch_all(c)
    .await
    .map_err(read_failure)?;
    let mut out: HashMap<Uuid, BTreeSet<Fact>> = HashMap::new();
    for row in &rows {
        out.entry(row.try_get("entity_id").map_err(read_failure)?)
            .or_default()
            .insert((
                row.try_get("project_id").map_err(read_failure)?,
                row.try_get("value_norm").map_err(read_failure)?,
                row.try_get("match_key").map_err(read_failure)?,
                row.try_get("is_primary").map_err(read_failure)?,
            ));
    }
    Ok(out)
}

/// The current relations of `kind` from the entities that `plugin` supports, per entity, with
/// the target's id as text.
async fn relations(
    c: &mut PgConnection,
    ids: &[Uuid],
    kind: &str,
    plugin: &str,
) -> Result<HashMap<Uuid, BTreeSet<Fact>>, DirectoryError> {
    let rows = sqlx::query(
        "SELECT r.from_id, r.project_id, r.to_id::text AS target FROM directory.relation r \
         WHERE r.from_id = ANY($1) AND r.kind = $2 AND r.valid_to IS NULL \
           AND EXISTS (SELECT 1 FROM directory.relation_assertion a \
                       WHERE a.relation_id = r.id AND a.source_plugin = $3 AND a.valid_to IS NULL)",
    )
    .bind(ids)
    .bind(kind)
    .bind(plugin)
    .fetch_all(c)
    .await
    .map_err(read_failure)?;
    let mut out: HashMap<Uuid, BTreeSet<Fact>> = HashMap::new();
    for row in &rows {
        out.entry(row.try_get("from_id").map_err(read_failure)?)
            .or_default()
            .insert((
                row.try_get("project_id").map_err(read_failure)?,
                row.try_get("target").map_err(read_failure)?,
                None,
                false,
            ));
    }
    Ok(out)
}

/// The current `billed_as` links from the organizations, per organization, with the account's
/// external key as the target.
async fn billed_as(
    c: &mut PgConnection,
    ids: &[Uuid],
    plugin: &str,
) -> Result<HashMap<Uuid, BTreeSet<Fact>>, DirectoryError> {
    let rows = sqlx::query(
        "SELECT r.from_id, r.project_id, a.external_key FROM directory.relation r \
         JOIN directory.account a ON a.id = r.to_id \
         WHERE r.from_id = ANY($1) AND r.kind = 'billed_as' AND r.valid_to IS NULL \
           AND EXISTS (SELECT 1 FROM directory.relation_assertion x \
                       WHERE x.relation_id = r.id AND x.source_plugin = $2 AND x.valid_to IS NULL)",
    )
    .bind(ids)
    .bind(plugin)
    .fetch_all(c)
    .await
    .map_err(read_failure)?;
    let mut out: HashMap<Uuid, BTreeSet<Fact>> = HashMap::new();
    for row in &rows {
        out.entry(row.try_get("from_id").map_err(read_failure)?)
            .or_default()
            .insert((
                row.try_get("project_id").map_err(read_failure)?,
                row.try_get("external_key").map_err(read_failure)?,
                None,
                false,
            ));
    }
    Ok(out)
}

// ---- the job ---------------------------------------------------------------------------------

/// The job's arguments: `{"full": true}` for the nightly run, `{"sample": 200}` otherwise.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct Args {
    full: bool,
    sample: Option<usize>,
}

struct Handler {
    drift: DirectoryDrift,
    clock: Arc<dyn wrapt_core::Clock>,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = cx.args()?;
            let mode = if args.full {
                DriftMode::Full
            } else {
                DriftMode::Sample(args.sample.unwrap_or(SAMPLE))
            };
            let system = Ctx::system(DRIFT_CHECK_KIND, self.clock.clone());
            match self.drift.check(&system, mode).await {
                Ok(_) => Ok(()),
                Err(DirectoryError::Unavailable | DirectoryError::Fenced) => Ok(()),
                Err(other) => Err(JobError::retryable(other.to_string())),
            }
        })
    }
}

/// The `directory.drift_check` kind and its handler. `source` is the CRM's port, `None` while
/// the CRM is not enabled (the run then does nothing).
#[must_use]
pub fn drift_check_job(
    db: Db,
    source: Option<Arc<dyn MirrorSource>>,
    clock: Arc<dyn wrapt_core::Clock>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DRIFT_CHECK_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler {
            drift: DirectoryDrift::new(db, source),
            clock,
        }),
    )
}

/// A sample every hour and the full set at 02:17 UTC; a missed fire runs once, a running check is
/// not doubled.
#[must_use]
pub fn drift_check_schedules() -> [StaticSchedule; 2] {
    let schedule =
        |name: &'static str, cron: &'static str, args: serde_json::Value| StaticSchedule {
            name,
            cron,
            timezone: "UTC",
            kind: DRIFT_CHECK_KIND,
            args,
            queue: None,
            misfire: Misfire::RunOnce,
            overlap: Overlap::Skip,
        };
    [
        schedule(
            "directory.drift_check.sample",
            "7 * * * *",
            serde_json::json!({"full": false}),
        ),
        schedule(
            "directory.drift_check.full",
            "17 2 * * *",
            serde_json::json!({"full": true}),
        ),
    ]
}
