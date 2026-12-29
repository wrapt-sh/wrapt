//! Who may open a contact (ADR-0126 section 9): its openers, one per plugin that states something
//! about it, module that plugin is read through and data class of the statement.
//!
//! The Directory's tables are the truth ([`of`]). The graph and the search may not read them, so
//! they keep a copy; [`align`] brings the copy in line inside the transaction that changed a
//! source or a statement ([`settle`]), and [`OpenersCheck`] compares every contact.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{PgConnection, Row};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Opener;
use wrapt_db::{Db, Tx};
use wrapt_directory_api::DirectoryError;
use wrapt_events::Events;
use wrapt_graph::Graph;

use crate::SCHEMA;
use crate::writes::{Done, Fail, RULE_SOURCE, Who, finish};

/// The openers of contacts by id, each list sorted.
pub(crate) type Openers = BTreeMap<Uuid, Vec<Opener>>;

/// How many contacts one transaction of the comparison holds.
const PAGE: i64 = 500;

/// What the row and the statements of one contact give. The CRM's opener has the class of the
/// row, as its rule always had. Another plugin has one per class of its statements; a statement
/// that names none counts as personal data (`crm.pii`).
///
/// A field or an identifier of a plugin's own kind is no such statement: it does not say who the
/// contact is. Its class protects its value and does not open the contact, or a reference and the
/// search would show a name that the contact's own answer hides from the same reader. A plugin
/// that added only those opens the contact with the class of the row, or `crm.pii` without one.
fn from_statements(
    sources: &[String],
    row_class: Option<&str>,
    stated: &BTreeSet<(String, String)>,
) -> Vec<Opener> {
    if sources.is_empty() {
        return vec![Opener::without_source(row_class)];
    }
    let mut out = BTreeSet::new();
    for source in sources {
        if source == RULE_SOURCE {
            out.extend(Opener::of(source, row_class));
            continue;
        }
        let mut classes: Vec<&str> = stated
            .iter()
            .filter(|(plugin, _)| plugin == source)
            .map(|(_, class)| class.as_str())
            .collect();
        if classes.is_empty() {
            classes.push(row_class.unwrap_or(Opener::DEFAULT_CLASS));
        }
        for class in classes {
            out.extend(Opener::of(source, Some(class)));
        }
    }
    out.into_iter().collect()
}

/// The openers of the people and organizations among `ids`, as the Directory's tables are now.
pub(crate) async fn of(c: &mut PgConnection, ids: &[Uuid]) -> Result<Openers, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Openers::new());
    }
    let mut stated: BTreeMap<Uuid, BTreeSet<(String, String)>> = BTreeMap::new();
    let rows = sqlx::query(
        "SELECT DISTINCT s.id, s.plugin, COALESCE(s.class, $2) AS class FROM ( \
           SELECT i.entity_id AS id, a.source_plugin AS plugin, a.data_class AS class \
             FROM directory.identifier i \
             JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
             WHERE i.entity_id = ANY($1) AND i.kind NOT LIKE '%.%' \
               AND i.valid_to IS NULL AND a.valid_to IS NULL \
           UNION ALL \
           SELECT r.from_id, a.source_plugin, a.data_class FROM directory.relation r \
             JOIN directory.relation_assertion a ON a.relation_id = r.id \
             WHERE r.from_id = ANY($1) AND r.valid_to IS NULL AND a.valid_to IS NULL \
           UNION ALL \
           SELECT r.to_id, a.source_plugin, a.data_class FROM directory.relation r \
             JOIN directory.relation_assertion a ON a.relation_id = r.id \
             WHERE r.to_id = ANY($1) AND r.valid_to IS NULL AND a.valid_to IS NULL \
         ) s WHERE s.plugin <> $3",
    )
    .bind(ids)
    .bind(Opener::DEFAULT_CLASS)
    .bind(RULE_SOURCE)
    .fetch_all(&mut *c)
    .await?;
    for row in &rows {
        stated
            .entry(row.try_get("id")?)
            .or_default()
            .insert((row.try_get("plugin")?, row.try_get("class")?));
    }
    let rows = sqlx::query(
        "SELECT id, sources, data_class FROM directory.person WHERE id = ANY($1) \
         UNION ALL SELECT id, sources, data_class FROM directory.organization WHERE id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(c)
    .await?;
    let none = BTreeSet::new();
    rows.iter()
        .map(|row| {
            let id = row.try_get("id")?;
            let sources: Vec<String> = row.try_get("sources")?;
            let class: Option<String> = row.try_get("data_class")?;
            let stated = stated.get(&id).unwrap_or(&none);
            Ok((id, from_statements(&sources, class.as_deref(), stated)))
        })
        .collect()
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

/// Writes the openers of `ids` to the graph's copy where it says something else, and returns
/// them with the number of copies that changed. A contact without a live graph entity has none.
///
/// The contacts are held first, also those that turn out not to change: two transactions that
/// each withdraw one of two statements both see the other's and would both leave the copy as it
/// is. With the lock the second one reads what the first one committed.
pub(crate) async fn align(graph: &Graph, tx: &mut Tx, ids: &[Uuid]) -> Done<(Openers, u64)> {
    if ids.is_empty() {
        return Ok((Openers::new(), 0));
    }
    graph.hold_contacts(tx, ids).await?;
    let openers = of(tx, ids).await?;
    let mut changed = 0;
    for id in differing(graph, tx, &openers).await? {
        changed += u64::from(graph.set_openers(tx, id, &openers[&id]).await?);
    }
    Ok((openers, changed))
}

/// The contacts whose copy in the graph says something else than `openers`.
async fn differing(graph: &Graph, tx: &mut Tx, openers: &Openers) -> Done<Vec<Uuid>> {
    let ids: Vec<Uuid> = openers.keys().copied().collect();
    let copies = graph.openers_of(tx, &ids).await?;
    Ok(openers
        .iter()
        .filter(|(id, list)| copies.get(id).is_some_and(|c| c.as_ref() != Some(*list)))
        .map(|(id, _)| *id)
        .collect())
}

/// Touches both ends of the relations `ids`: a merge or its undo moved what is stated there.
pub(crate) async fn touch_ends(c: &mut PgConnection, who: &Who<'_>, ids: &[Uuid]) -> Done<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let ends: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT from_id, to_id FROM directory.relation WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(c)
            .await?;
    for (from, to) in ends {
        who.touch(from);
        who.touch(to);
    }
    Ok(())
}

/// Ends the work of `who` in its scope: the graph's copy follows the contacts it touched, and the
/// events it collected are written, each with the openers of the contacts it is about.
pub(crate) async fn settle(
    graph: Option<&Graph>,
    events: Option<&Events>,
    tx: &mut Tx,
    who: &Who<'_>,
) -> Done<()> {
    let touched = who.touched();
    let drafts = who.take();
    let mut known = match graph {
        Some(graph) => align(graph, tx, &touched).await?.0,
        None => Openers::new(),
    };
    let Some(events) = events else {
        return Ok(());
    };
    let rest: BTreeSet<Uuid> = drafts
        .iter()
        .flat_map(|(_, contacts)| contacts)
        .filter(|id| !known.contains_key(id))
        .copied()
        .collect();
    known.append(&mut of(tx, &rest.into_iter().collect::<Vec<_>>()).await?);
    for (mut draft, contacts) in drafts {
        for id in contacts {
            let openers = known.get(&id).cloned();
            // The snapshot is the subject's, with the class of its row.
            draft.acl = if id == draft.subject.id {
                draft.acl.about_contact(id, openers)
            } else {
                draft.acl.also_about_contact(id, openers)
            };
        }
        events.emit(tx, draft).await?;
    }
    Ok(())
}

/// Compares the graph's copy of every contact's openers with the Directory's tables.
#[derive(Debug, Clone)]
pub struct OpenersCheck {
    db: Db,
    graph: Graph,
}

impl OpenersCheck {
    /// A check over the platform's handles.
    #[must_use]
    pub const fn new(db: Db, graph: Graph) -> Self {
        Self { db, graph }
    }

    /// Repairs every copy that differs and returns how many did. A copy that was never written
    /// (the first run of this release) counts too.
    ///
    /// # Errors
    /// The database refused; what was repaired until then stays.
    pub async fn run(&self, cx: &Ctx) -> Result<u64, DirectoryError> {
        let mut changed = 0;
        let mut after = Uuid::nil();
        loop {
            let mut tx = Tx::begin(&self.db, SCHEMA, cx)
                .await
                .map_err(|e| finish(e.into()))?;
            let page = self.page(&mut tx, after).await;
            let (last, wrote) = match page {
                Ok(page) => page,
                Err(fail) => {
                    let _ = tx.rollback().await;
                    return Err(finish(fail));
                }
            };
            tx.commit().await.map_err(|e| finish(e.into()))?;
            changed += wrote;
            match last {
                Some(last) => after = last,
                None => return Ok(changed),
            }
        }
    }

    async fn page(&self, tx: &mut Tx, after: Uuid) -> Done<(Option<Uuid>, u64)> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM (SELECT id FROM directory.person \
               UNION ALL SELECT id FROM directory.organization) e \
             WHERE id > $1 ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(PAGE)
        .fetch_all(&mut **tx)
        .await
        .map_err(Fail::from)?;
        // The comparison states nothing itself, so it holds only the contacts that differ: a
        // transaction that changes one of the others brings its copy in line.
        let openers = of(tx, &ids).await?;
        let differ = differing(&self.graph, tx, &openers).await?;
        let (_, changed) = align(&self.graph, tx, &differ).await?;
        Ok((ids.last().copied(), changed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openers(sources: &[&str], class: Option<&str>, stated: &[(&str, &str)]) -> Vec<String> {
        let sources: Vec<String> = sources.iter().map(|s| (*s).to_owned()).collect();
        let stated = stated
            .iter()
            .map(|(p, c)| ((*p).to_owned(), (*c).to_owned()))
            .collect();
        from_statements(&sources, class, &stated)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn each_source_gives_its_modules_and_the_classes_it_stated() {
        assert_eq!(openers(&["crm"], None, &[]), ["crm/crm/"]);
        assert_eq!(
            openers(&["crm"], Some("analytics.pii"), &[]),
            ["crm/crm/analytics.pii"]
        );
        assert_eq!(
            openers(
                &["crm", "web-analytics"],
                None,
                &[
                    ("web-analytics", "analytics.pii"),
                    ("web-analytics", "crm.pii"),
                    ("meetings", "crm.pii")
                ]
            ),
            [
                "crm/crm/",
                "web-analytics/web/analytics.pii",
                "web-analytics/web/crm.pii"
            ],
            "a plugin that is no source any more opens nothing"
        );
        assert_eq!(
            openers(&["analytics", "revenue"], None, &[("revenue", "revenue")]),
            [
                "analytics/product/crm.pii",
                "analytics/web/crm.pii",
                "revenue/revenue/revenue"
            ],
            "a plugin that stated nothing of its own counts as personal data"
        );
        assert_eq!(openers(&[], None, &[]), ["//crm.pii"]);
        assert_eq!(
            openers(&[], Some("analytics.pii"), &[]),
            ["//analytics.pii"]
        );
    }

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
