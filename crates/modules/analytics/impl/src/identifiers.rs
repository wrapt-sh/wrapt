//! The product users and accounts of the Directory's records (ADR-0126 section 7): Analytics
//! asserts `analytics.user` = `<namespace>:<user id>` on the person who has the user's email
//! address, and `analytics.account` = `<namespace>:<account id>` on the account of that key.
//!
//! One job, `analytics.directory_identifiers`, does both. It compares what Analytics knows with
//! what the Directory holds, writes the differences, and then deletes the values Analytics no
//! longer has (a user merged into another one). An erasure, the expiry and the purge delete
//! theirs at once. Analytics names records the Directory has and never creates one.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_directory_api::{AssertionMethod, DirectoryWrites, IdentifiedEntity, PlaceIdentifier};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};

use crate::ENABLED;
use crate::project::{isolation_on, namespace_projects};
use crate::service::{AnalyticsDeps, unavailable};

/// The identifier kind of a product user, as the manifest declares it.
pub(crate) const USER: &str = "analytics.user";
/// The identifier kind of a product account.
pub(crate) const ACCOUNT: &str = "analytics.account";
/// The job's kind and schedule name.
pub const DIRECTORY_IDENTIFIERS_KIND: &str = "analytics.directory_identifiers";
/// Records, or values, per transaction.
const BATCH: i64 = 500;
/// The longest identifier the Directory takes; a longer one is left out.
const LONGEST: usize = 500;

/// What the job works on.
#[derive(Clone)]
pub struct DirectoryIdentifiersDeps {
    /// The analytics handles.
    pub base: AnalyticsDeps,
    /// Analytics' write handle of the Directory.
    pub directory: Arc<dyn DirectoryWrites>,
}

/// The value of a user or an account.
pub(crate) fn value(namespace: &str, id: &str) -> String {
    format!("{namespace}:{id}")
}

/// The `(namespace, id)` pairs a value can stand for: a namespace may hold a colon itself.
fn pairs<'a>(values: impl IntoIterator<Item = &'a str>) -> (Vec<&'a str>, Vec<&'a str>) {
    values
        .into_iter()
        .flat_map(|v| {
            v.match_indices(':')
                .map(move |(i, _)| (&v[..i], &v[i + 1..]))
        })
        .unzip()
}

/// Which of `values` Analytics has now, each with its namespace. The rows stay locked against a delete, so an erasure
/// waits for this transaction and then finds what it wrote.
async fn present(
    tx: &mut Tx,
    kind: &str,
    values: impl IntoIterator<Item = &str>,
) -> Result<BTreeMap<String, String>, AnalyticsError> {
    let (namespaces, ids) = pairs(values);
    let sql = if kind == USER {
        "SELECT p.namespace, p.user_id FROM analytics.person p
          WHERE (p.namespace, p.user_id) IN (SELECT * FROM unnest($1::text[], $2::text[]))
            AND p.merged_into IS NULL AND p.user_id NOT LIKE 'email:%'
            FOR KEY SHARE OF p"
    } else {
        "SELECT a.namespace, a.account_id FROM analytics.account a
          WHERE (a.namespace, a.account_id) IN (SELECT * FROM unnest($1::text[], $2::text[]))
            FOR KEY SHARE OF a"
    };
    let rows: Vec<(String, String)> = sqlx::query_as(sql)
        .bind(&namespaces)
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(rows
        .into_iter()
        .map(|(ns, id)| (value(&ns, &id), ns))
        .collect())
}

/// The users of each email address: the ones a product named, not the visitors who are known
/// only by an address.
async fn users_of(
    tx: &mut Tx,
    emails: &[&str],
) -> Result<HashMap<String, Vec<(String, String)>>, AnalyticsError> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT p.email, p.namespace, p.user_id FROM analytics.person p
          WHERE p.email = ANY($1) AND p.merged_into IS NULL AND p.user_id NOT LIKE 'email:%'
            FOR KEY SHARE OF p",
    )
    .bind(emails)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut out: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for (email, namespace, user) in rows {
        out.entry(email).or_default().push((namespace, user));
    }
    Ok(out)
}

struct Sweep(DirectoryIdentifiersDeps);

impl Sweep {
    /// What Analytics says about each record of the page, as `(value, namespace)`.
    async fn wanted(
        &self,
        tx: &mut Tx,
        kind: &str,
        page: &[IdentifiedEntity],
    ) -> Result<BTreeMap<Uuid, BTreeSet<String>>, AnalyticsError> {
        let mut found: Vec<(&IdentifiedEntity, String, String)> = Vec::new();
        if kind == USER {
            let emails: Vec<&str> = page
                .iter()
                .flat_map(|e| e.emails.iter().map(String::as_str))
                .collect();
            let users = users_of(tx, &emails).await?;
            for entity in page {
                for (namespace, user) in entity.emails.iter().filter_map(|e| users.get(e)).flatten()
                {
                    found.push((entity, namespace.clone(), value(namespace, user)));
                }
            }
        } else {
            let known = present(
                tx,
                kind,
                page.iter().filter_map(|e| e.external_key.as_deref()),
            )
            .await?;
            for entity in page {
                if let Some((key, namespace)) =
                    (entity.external_key.as_ref()).and_then(|k| known.get_key_value(k))
                {
                    found.push((entity, namespace.clone(), key.clone()));
                }
            }
        }
        // With projects kept apart a product speaks only about the records of its own project;
        // one without a project speaks everywhere, as for every read.
        let owners = if isolation_on(&self.0.base.settings) {
            let namespaces: BTreeSet<String> = found.iter().map(|(_, ns, _)| ns.clone()).collect();
            namespace_projects(tx, &namespaces.into_iter().collect::<Vec<_>>()).await?
        } else {
            HashMap::new()
        };
        let mut out: BTreeMap<Uuid, BTreeSet<String>> = BTreeMap::new();
        for (entity, namespace, value) in found {
            let ours = owners
                .get(&namespace)
                .is_none_or(|owner| entity.project == Some(*owner));
            if ours && value.chars().count() <= LONGEST {
                out.entry(entity.id).or_default().insert(value);
            }
        }
        Ok(out)
    }

    /// Writes the differences of one page; the last record of it, `None` after the last page.
    async fn page(
        &self,
        cx: &Ctx,
        kind: &'static str,
        method: AssertionMethod,
        after: Option<Uuid>,
    ) -> Result<(Option<Uuid>, u64), AnalyticsError> {
        let directory = &self.0.directory;
        let mut tx = crate::fence::begin_write(&self.0.base.db, cx).await?;
        let page = directory
            .identified_after(&mut tx, kind, after, BATCH)
            .await
            .map_err(unavailable)?;
        let wanted = self.wanted(&mut tx, kind, &page).await?;
        let none = BTreeSet::new();
        let mut items = Vec::new();
        for entity in &page {
            let now = wanted.get(&entity.id).unwrap_or(&none);
            let item = |value: &String, from, to| PlaceIdentifier {
                kind: kind.to_owned(),
                value: value.clone(),
                from,
                to,
                method,
                confidence: None,
            };
            items.extend(
                (entity.values.iter())
                    .filter(|v| !now.contains(*v))
                    .map(|v| item(v, Some(entity.id), None)),
            );
            items.extend(
                now.iter()
                    .filter(|v| !entity.values.contains(v))
                    .map(|v| item(v, None, Some(entity.id))),
            );
        }
        let mut moved = 0;
        if !items.is_empty() {
            moved = directory
                .place_identifiers(&mut tx, &items)
                .await
                .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok((page.last().map(|e| e.id), moved))
    }

    /// Deletes the values of one page that Analytics no longer has; the last value of it.
    async fn forget_page(
        &self,
        cx: &Ctx,
        kind: &str,
        after: Option<&str>,
    ) -> Result<(Option<String>, u64), AnalyticsError> {
        let directory = &self.0.directory;
        let mut tx = crate::fence::begin_write(&self.0.base.db, cx).await?;
        let values = directory
            .identifier_values_after(&mut tx, kind, after, BATCH)
            .await
            .map_err(unavailable)?;
        let known = present(&mut tx, kind, values.iter().map(String::as_str)).await?;
        let gone: Vec<String> = values
            .iter()
            .filter(|v| !known.contains_key(*v))
            .cloned()
            .collect();
        if !gone.is_empty() {
            directory
                .forget_identifiers(&mut tx, kind, &gone)
                .await
                .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok((values.last().cloned(), gone.len() as u64))
    }

    /// One run; the values written and deleted, `None` when it was stopped.
    async fn run(&self, cx: &Ctx, stop: impl Fn() -> bool) -> Result<Option<u64>, AnalyticsError> {
        let mut changed = 0;
        if !self.0.base.settings.is_on(&ENABLED, cx.principal()) {
            return Ok(Some(changed));
        }
        for (kind, method) in [
            (USER, AssertionMethod::EmailExact),
            (ACCOUNT, AssertionMethod::Plugin),
        ] {
            let mut after = None;
            loop {
                if stop() {
                    return Ok(None);
                }
                let (last, moved) = self.page(cx, kind, method, after).await?;
                changed += moved;
                after = last;
                if after.is_none() {
                    break;
                }
            }
            let mut after: Option<String> = None;
            loop {
                if stop() {
                    return Ok(None);
                }
                let (last, gone) = self.forget_page(cx, kind, after.as_deref()).await?;
                changed += gone;
                after = last;
                if after.is_none() {
                    break;
                }
            }
        }
        Ok(Some(changed))
    }
}

impl JobHandler for Sweep {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(DIRECTORY_IDENTIFIERS_KIND, self.0.base.clock.clone());
            match Self::run(self, &cx, || job.cancelled().is_cancelled()).await {
                Ok(Some(0)) => Ok(()),
                Ok(Some(changed)) => {
                    tracing::info!(changed, "product users and accounts of the directory");
                    Ok(())
                }
                // Stopped, or a purge began: the next enable asks for a new run.
                Ok(None) | Err(AnalyticsError::Disabled) => Err(JobError::Cancelled),
                Err(error) => {
                    tracing::warn!(%error, "the product users did not reach the directory");
                    Err(JobError::retryable(
                        "the product users did not reach the directory",
                    ))
                }
            }
        })
    }
}

/// The `analytics.directory_identifiers` kind and its handler (idempotent).
#[must_use]
pub fn directory_identifiers_job(deps: DirectoryIdentifiersDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DIRECTORY_IDENTIFIERS_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Sweep(deps)),
    )
}

/// Every hour. A missed fire runs once, a running job is not doubled.
#[must_use]
pub fn directory_identifiers_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DIRECTORY_IDENTIFIERS_KIND,
        cron: "37 * * * *",
        timezone: "UTC",
        kind: DIRECTORY_IDENTIFIERS_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Asks for a run now: the composition calls it when Analytics is enabled. The job stays held
/// until the gate opens.
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_identifiers(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    started: Timestamp,
) -> Result<(), String> {
    let jobs = deps.jobs.get().ok_or("the jobs are not bound")?;
    let mut tx = match crate::fence::begin_write(&deps.db, cx).await {
        Ok(tx) => tx,
        Err(AnalyticsError::Disabled) => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    jobs.enqueue(
        &mut tx,
        JobDraft::new(DIRECTORY_IDENTIFIERS_KIND, &json!({}))
            .unique_key(&format!("identifiers:{started}")),
    )
    .await
    .map_err(|e| format!("{e:?}"))?;
    tx.commit().await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::pairs;

    #[test]
    fn a_value_is_read_at_every_colon() {
        let (namespaces, ids) = pairs(["toucan:u_1", "a:b:c", "nothing"]);
        assert_eq!(namespaces, ["toucan", "a", "a:b"]);
        assert_eq!(ids, ["u_1", "b:c", "c"]);
    }
}
