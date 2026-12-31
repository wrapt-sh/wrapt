//! Who may open a contact (ADR-0126 section 9): its openers, one per plugin that states something
//! about it, module that plugin is read through and data class of the statement.
//!
//! The Directory's tables are the truth (`directory_api_v1._openers`). The graph and the search may
//! not read them, so they keep a copy: every write function brings it in line, and
//! [`OpenersCheck`] compares every contact.

use std::collections::BTreeMap;

use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Opener;
use wrapt_db::{Db, Tx};
use wrapt_directory_api::DirectoryError;

use crate::SCHEMA;
use crate::functions::{call_with, context};
use crate::writes::finish;

/// The openers of contacts by id, each list sorted.
pub(crate) type Openers = BTreeMap<Uuid, Vec<Opener>>;

/// How many contacts one transaction of the comparison holds.
const PAGE: i64 = 500;

/// The openers of the people and organizations among `ids`, as the Directory's tables are now.
pub(crate) async fn of(c: &mut PgConnection, ids: &[Uuid]) -> Result<Openers, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Openers::new());
    }
    let rows: Vec<(Uuid, Vec<String>)> =
        sqlx::query_as("SELECT id, openers FROM directory_api_v1._openers($1)")
            .bind(ids)
            .fetch_all(c)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, list)| (id, list.iter().map(|o| Opener::from(o.as_str())).collect()))
        .collect())
}

/// The openers `ids` are judged by. The merge moved what plugins state about a contact that was
/// merged away, so it keeps the openers it had: whoever merged it may see and undo the merge.
pub(crate) async fn to_judge(c: &mut PgConnection, ids: &[Uuid]) -> Result<Openers, sqlx::Error> {
    let mut openers = of(c, ids).await?;
    for (id, before) in wrapt_graph::openers_before_merge(c, ids).await? {
        if let Some(now) = openers.get_mut(&id) {
            keep_before(now, before);
        }
    }
    Ok(openers)
}

/// Puts the openers a contact had before its merge in place of those it has `now`, without those
/// of a plugin that was purged since.
fn keep_before(now: &mut Vec<Opener>, mut before: Vec<Opener>) {
    before.retain(|b| now.iter().any(|n| n.plugin == b.plugin));
    if !before.is_empty() {
        *now = before;
    }
}

/// Compares the graph's copy of every contact's openers with the Directory's tables.
#[derive(Debug, Clone)]
pub struct OpenersCheck {
    db: Db,
}

impl OpenersCheck {
    /// A check over the database.
    #[must_use]
    pub const fn new(db: Db) -> Self {
        Self { db }
    }

    /// Repairs every copy that differs and returns how many did. A copy that was never written
    /// (the first run of this release) counts too.
    ///
    /// # Errors
    /// The database refused; what was repaired until then stays.
    pub async fn run(&self, cx: &Ctx) -> Result<u64, DirectoryError> {
        #[derive(serde::Deserialize)]
        struct Page {
            last: Option<Uuid>,
            changed: u64,
        }
        let mut changed = 0;
        let mut after = Uuid::nil();
        loop {
            let mut tx = Tx::begin(&self.db, SCHEMA, cx)
                .await
                .map_err(|e| finish(e.into()))?;
            let context = context(&tx, wrapt_directory_api::MODULE, false, true);
            let page: Result<Page, DirectoryError> = call_with!(
                &mut tx,
                context,
                "SELECT directory_api_v1.align_openers($1, $2, $3)",
                after,
                PAGE
            );
            let page = match page {
                Ok(page) => page,
                Err(error) => {
                    let _ = tx.rollback().await;
                    return Err(error);
                }
            };
            tx.commit().await.map_err(|e| finish(e.into()))?;
            changed += page.changed;
            match page.last {
                Some(last) => after = last,
                None => return Ok(changed),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merged_away_contact_keeps_what_opened_it_until_a_purge() {
        let web = "web-analytics/web/analytics.pii";
        let after = |now: &[&str], before: &[&str]| {
            let list = |o: &[&str]| o.iter().map(|o| Opener::from(*o)).collect::<Vec<_>>();
            let mut now = list(now);
            keep_before(&mut now, list(before));
            now.iter().map(ToString::to_string).collect::<Vec<_>>()
        };
        let fallen_back = "web-analytics/web/crm.pii";
        assert_eq!(
            after(&["crm/crm/", fallen_back], &["crm/crm/", web]),
            ["crm/crm/", web]
        );
        assert_eq!(after(&["crm/crm/"], &["crm/crm/", web]), ["crm/crm/"]);
        assert_eq!(after(&["//crm.pii"], &[web]), ["//crm.pii"]);
    }
}
