//! The Directory's C12 search provider for people and organizations (ADR-0126 section 12).
//!
//! **Which documents.** Each names the openers it is for (section 9), so a search shows a contact
//! to those who may open it:
//!
//! * what the CRM knows, for the CRM's opener: a main document with the domains the CRM asserts
//!   and its facets (a role at a company, the stage of the first open deal, the account owner,
//!   through the [`SearchFacets`] port that the composition root wires), and a second one per person
//!   with the addresses the CRM asserts as keywords and the class `crm.pii` (⌘K finds a person by
//!   address only for holders of the class);
//! * a plain document for each data class under which other plugins state something: the name,
//!   the key and the addresses they assert under that class. A result shows it only where none of
//!   the CRM's was found. A contact no plugin knows any more has one too, with no address, for
//!   administrators.
//!
//! A trashed, merged or erased record and a person without a name have no documents. Reads bypass
//! the plugin gate so the indexer can reconcile while a plugin is off; the search query leaves out
//! the documents whose openers are off.
//!
//! **The copy from the CRM.** Listing a kind waits for the CRM's copy into the Directory
//! (`crm.directory_backfill`) to complete, so the backfill's cleanup never deletes the documents of
//! records the copy has not brought yet. It waits only while the copy can run: the plugin gate
//! holds the copy while the CRM or the Directory is not enabled, and an installation that leaves
//! the CRM off from its setup never completes it.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, Opener};
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{MODULE, SearchFacets};
use wrapt_plugins_api::ModuleProbe;
use wrapt_search_api::{DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider};

use crate::{SCHEMA, openers};

const KINDS: &[&str] = &["company", "person"];
const PREFIXES: &[&str] = &["C", "P"];
/// The events that re-index their subject: the Directory's own, and the CRM's v1 events the CRM
/// keeps emitting for the same entities (a facet it owns changed).
const TRIGGERS: &[&str] = &[
    "directory.organization.created",
    "directory.organization.updated",
    "directory.organization.merged",
    "directory.organization.unmerged",
    "directory.organization.erased",
    "directory.person.created",
    "directory.person.updated",
    "directory.person.merged",
    "directory.person.unmerged",
    "directory.person.erased",
    "directory.identifier.asserted",
    "directory.identifier.retracted",
    "directory.relation.asserted",
    "directory.relation.retracted",
    "crm.company.created",
    "crm.company.updated",
    "crm.company.hidden",
    "crm.company.deleted",
    "crm.company.restored",
    "crm.company.merged",
    "crm.person.merged",
    "graph.entity.merged",
    "graph.entity.unmerged",
    "crm.company.domain_added",
    "crm.company.domain_removed",
    "crm.person.created",
    "crm.person.updated",
    // A deal changes the stage its company's document shows (the stage of the first open deal).
    // The subject of these events is the deal, so `also_affected` names the company.
    "crm.deal.created",
    "crm.deal.stage_changed",
    "crm.deal.closed",
    "crm.deal.reopened",
    "crm.deal.deleted",
    "crm.deal.restored",
];

/// The deal events in [`TRIGGERS`].
fn is_deal_event(event_type: &str) -> bool {
    event_type.starts_with("crm.deal.")
}

/// The plugin whose records the copy into the Directory brings (`crm.directory_backfill`).
const CRM: &str = "crm";

/// The Directory's search provider. `facets` is the CRM's port; without it the documents are built
/// from the Directory's rows alone. `plugins` says which plugins are enabled (the composition
/// root's plugin gate): listing waits for the CRM's copy only while the CRM and the Directory are.
#[must_use]
pub fn search_provider(
    db: Db,
    facets: Option<Arc<dyn SearchFacets>>,
    plugins: Arc<dyn ModuleProbe>,
) -> Arc<dyn SearchProvider> {
    Arc::new(DirectorySearch {
        db,
        facets,
        plugins,
    })
}

struct DirectorySearch {
    db: Db,
    facets: Option<Arc<dyn SearchFacets>>,
    plugins: Arc<dyn ModuleProbe>,
}

fn retryable<T>(_: T) -> ProviderError {
    ProviderError::Retryable("the directory search store is unavailable".into())
}
fn permanent<T>(_: T) -> ProviderError {
    ProviderError::Permanent("a directory search row has invalid metadata".into())
}

fn key(prefix: &str, number: i64) -> String {
    format!("{prefix}-{number}")
}

/// Whether a purge of the plugin runs or ran (nothing is indexed then: a delayed index operation
/// must not rebuild the documents the purge deleted, ADR-0115). Read `FOR SHARE`, so a purge that
/// sets the fence waits for this transaction.
async fn fenced(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM directory.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

impl DirectorySearch {
    /// Whether the CRM's purge fence is set (the CRM answers through its facets port; without the
    /// port nothing is fenced).
    async fn purging(&self, cx: &Ctx) -> Result<bool, ProviderError> {
        match &self.facets {
            Some(port) => port.purging(cx).await.map_err(retryable),
            None => Ok(false),
        }
    }

    /// What the CRM's port knows about `contact`; nothing without the port.
    async fn facets(&self, cx: &Ctx, id: Uuid, contact: &Contact) -> Result<Facets, ProviderError> {
        let Some(port) = &self.facets else {
            return Ok(Facets {
                subtitle: contact.primary.clone().into_iter().collect(),
                ..Facets::default()
            });
        };
        if contact.organization {
            let f = port.organization(cx, id).await.map_err(retryable)?;
            return Ok(Facets {
                subtitle: [contact.primary.clone(), f.stage_name]
                    .into_iter()
                    .flatten()
                    .collect(),
                stage: f.stage_key,
                owner: f.owner,
            });
        }
        let f = port.person(cx, id).await.map_err(retryable)?;
        Ok(Facets {
            subtitle: [f.title, f.company_name].into_iter().flatten().collect(),
            ..Facets::default()
        })
    }

    /// Whether the CRM's copy into the Directory can run now: the plugin gate dispatches
    /// `crm.directory_backfill` only while the CRM and the Directory are both enabled.
    fn copy_can_run(&self) -> bool {
        self.plugins.enabled(CRM) && self.plugins.enabled(MODULE)
    }
}

#[async_trait]
impl SearchProvider for DirectorySearch {
    fn module(&self) -> &'static str {
        MODULE
    }
    fn kinds(&self) -> &'static [&'static str] {
        KINDS
    }
    fn prefixes(&self) -> &'static [&'static str] {
        PREFIXES
    }
    fn triggers(&self) -> &'static [&'static str] {
        TRIGGERS
    }

    async fn also_affected(
        &self,
        cx: &Ctx,
        event_type: &str,
        entity_id: Uuid,
    ) -> Result<Vec<Uuid>, ProviderError> {
        // The entity of a deal event is the deal; the company it belongs to has the document that
        // shows the deal's stage.
        if !is_deal_event(event_type) {
            return Ok(Vec::new());
        }
        let Some(port) = &self.facets else {
            return Ok(Vec::new());
        };
        let company = port
            .deal_organization(cx, entity_id)
            .await
            .map_err(retryable)?;
        Ok(company.into_iter().collect())
    }

    async fn documents(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        if fenced(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(None);
        }
        let found = contact(&mut tx, entity_id).await;
        // One connection at a time: the CRM's facets are read after this transaction ended.
        tx.rollback().await.map_err(retryable)?;
        let Some(contact) = found.map_err(retryable)? else {
            return Ok(None);
        };
        // While a purge of the CRM runs or ran, a delayed index operation must not rebuild the
        // documents the purge deleted.
        let opener = match contact.crm_opener() {
            Some(opener) if !self.purging(cx).await? => Some(opener),
            _ => None,
        };
        let mut docs = match &opener {
            Some(opener) => {
                let facets = self.facets(cx, entity_id, &contact).await?;
                contact.of_crm(opener, facets)?
            }
            None => Vec::new(),
        };
        docs.extend(contact.plain()?);
        if docs.is_empty() {
            return Ok(None);
        }
        Ok(Some(EntityDocs {
            reference: contact.reference.parse().map_err(permanent)?,
            kind: if contact.organization {
                "company".into()
            } else {
                "person".into()
            },
            source_version: contact.version,
            updated_at: contact.updated_at,
            docs,
        }))
    }

    async fn list_ids(
        &self,
        cx: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        let sql: &'static str = match kind {
            "company" => {
                "SELECT id FROM directory.organization WHERE deleted_at IS NULL \
                 AND status IN ('active', 'hidden') AND (NOT $3 OR sources <> ARRAY['crm']) \
                 AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2"
            }
            "person" => {
                "SELECT id FROM directory.person WHERE deleted_at IS NULL AND status = 'active' \
                 AND display_name IS NOT NULL AND (NOT $3 OR sources <> ARRAY['crm']) \
                 AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2"
            }
            _ => return Ok(Vec::new()),
        };
        // What only the CRM knows is not listed while its purge runs or ran.
        let purging = self.purging(cx).await?;
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        if fenced(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(Vec::new());
        }
        // A listing over a copy that is not complete yet would make the backfill's cleanup
        // delete the documents of the entities the copy lacks: it waits for the back-fill, as
        // long as the back-fill can run. With the CRM or the Directory off the copy is held and
        // may never complete, so waiting would fail every backfill run: the listing answers from
        // the Directory's rows instead. The documents a cleanup removes then are hidden (search
        // hides people and organizations while either plugin is off), and once both are enabled
        // the copy's `directory.*.created` events index each record it adds.
        let complete: Option<bool> = sqlx::query_scalar(
            "SELECT backfill_completed_at IS NOT NULL FROM directory.sync_state WHERE id",
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(retryable)?;
        if complete != Some(true) && !purging && self.copy_can_run() {
            tx.rollback().await.map_err(retryable)?;
            return Err(ProviderError::Retryable(
                "the directory copy of the CRM is not complete yet".into(),
            ));
        }
        let ids = sqlx::query_scalar(sql)
            .bind(after)
            .bind(i64::from(limit))
            .bind(purging)
            .fetch_all(&mut *tx)
            .await
            .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        Ok(ids)
    }
}

/// What the Directory's rows say about one contact; the CRM's facets complete it.
struct Contact {
    organization: bool,
    reference: String,
    name: String,
    status: String,
    acl: DocAcl,
    version: i64,
    updated_at: wrapt_core::Timestamp,
    /// The addresses or domains the CRM asserts, a person's main address first.
    crm: Vec<String>,
    /// The main domain the CRM asserts.
    primary: Option<String>,
    openers: Vec<Opener>,
    /// The addresses or domains the other plugins assert, each with the class it is under.
    others: Vec<(String, String)>,
}

/// The contact `id`, unless it is one that is not indexed.
async fn contact(tx: &mut Tx, id: Uuid) -> Result<Option<Contact>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT true AS organization, 'domain' AS kind, number, version, updated_at, name, status, \
                visibility, acl_principals, sources \
           FROM directory.organization \
           WHERE id = $1 AND deleted_at IS NULL AND status IN ('active', 'hidden') \
         UNION ALL \
         SELECT false, 'email', number, version, updated_at, display_name, status, \
                visibility, acl_principals, sources \
           FROM directory.person \
           WHERE id = $1 AND deleted_at IS NULL AND status = 'active' \
             AND display_name IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let organization: bool = row.try_get("organization")?;
    let kind: String = row.try_get("kind")?;
    let stated: Vec<(String, bool, String, String)> = sqlx::query_as(
        "SELECT i.value_norm, i.is_primary, a.source_plugin, COALESCE(a.data_class, $3) \
         FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id AND a.valid_to IS NULL \
         WHERE i.entity_id = $1 AND i.kind = $2 AND i.valid_to IS NULL \
           AND a.source_plugin = ANY($4) \
         ORDER BY i.is_primary DESC, i.value_norm, a.source_plugin",
    )
    .bind(id)
    .bind(&kind)
    .bind(Opener::DEFAULT_CLASS)
    .bind(row.try_get::<Vec<String>, _>("sources")?)
    .fetch_all(&mut **tx)
    .await?;
    let (by_crm, others): (Vec<_>, Vec<_>) = stated
        .into_iter()
        .partition(|(_, _, plugin, _)| plugin == CRM);
    let mut crm: Vec<String> = by_crm.into_iter().map(|(value, ..)| value).collect();
    let primary = crm.first().filter(|_| organization).cloned();
    if organization {
        crm.sort();
    }
    let number: i64 = row.try_get("number")?;
    let visibility: String = row.try_get("visibility")?;
    Ok(Some(Contact {
        organization,
        reference: key(if organization { "C" } else { "P" }, number),
        name: row.try_get("name")?,
        status: row.try_get("status")?,
        acl: if visibility == "org" {
            DocAcl::org()
        } else {
            DocAcl::restricted(row.try_get("acl_principals")?)
        },
        version: row.try_get("version")?,
        updated_at: row.try_get("updated_at")?,
        crm,
        primary,
        openers: openers::of(tx, &[id])
            .await?
            .remove(&id)
            .unwrap_or_default(),
        others: others
            .into_iter()
            .map(|(value, _, _, class)| (value, class))
            .collect(),
    }))
}

/// `acl` with the class of `opener`, where it names one.
fn under(acl: &DocAcl, opener: &Opener) -> Result<DocAcl, ProviderError> {
    if opener.class.is_empty() {
        return Ok(acl.clone());
    }
    let class = opener.class.parse::<DataClass>().map_err(permanent)?;
    Ok(acl.clone().with_data_class(class))
}

impl Contact {
    /// The CRM's opener, where the CRM knows the contact.
    fn crm_opener(&self) -> Option<Opener> {
        self.openers.iter().find(|o| o.plugin == CRM).cloned()
    }

    /// The documents only the CRM opens: what it asserts and what its facets add.
    fn of_crm(&self, opener: &Opener, facets: Facets) -> Result<Vec<SearchDoc>, ProviderError> {
        let acl = under(&self.acl, opener)?;
        let subtitle = facets.subtitle.join(" · ");
        let addresses = if self.organization {
            &self.crm[..]
        } else {
            &[]
        };
        let mut main = SearchDoc::main(self.name.clone(), acl.clone())
            .with_keywords(std::iter::once(&self.reference).chain(addresses))
            .with_facet("status", self.status.clone())
            .with_openers(vec![opener.clone()]);
        if !subtitle.is_empty() {
            main = main.with_subtitle(subtitle);
        }
        if let Some(stage) = facets.stage {
            main = main.with_facet("stage", stage);
        }
        if let Some(owner) = facets.owner {
            main = main.with_affinity(vec![owner]);
        }
        let mut docs = vec![main];
        if !self.organization && !self.crm.is_empty() {
            // Only holders of `dc:crm.pii` match (and see) this document.
            docs.push(
                SearchDoc::main(self.name.clone(), acl.with_data_class(DataClass::CrmPii))
                    .with_keywords(self.crm.clone())
                    .with_openers(vec![opener.clone()]),
            );
        }
        Ok(docs)
    }

    /// The documents everybody else opens: per class one with the name, the key and the
    /// addresses that another plugin than the CRM asserts under it.
    fn plain(&self) -> Result<Vec<SearchDoc>, ProviderError> {
        let mut by_class: BTreeMap<&str, Vec<Opener>> = BTreeMap::new();
        for opener in self.openers.iter().filter(|o| o.plugin != CRM) {
            by_class
                .entry(&opener.class)
                .or_default()
                .push(opener.clone());
        }
        by_class
            .into_iter()
            .map(|(class, openers)| {
                let addresses = self
                    .others
                    .iter()
                    .filter(|(_, stated)| stated == class)
                    .map(|(value, _)| value);
                Ok(
                    SearchDoc::main(self.name.clone(), under(&self.acl, &openers[0])?)
                        .with_keywords(std::iter::once(&self.reference).chain(addresses))
                        .with_facet("status", self.status.clone())
                        .with_openers(openers)
                        .plain(),
                )
            })
            .collect()
    }
}

/// What the CRM adds to a contact's document.
#[derive(Default)]
struct Facets {
    subtitle: Vec<String>,
    stage: Option<String>,
    owner: Option<Uuid>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_prefix_text_is_the_directorys_prefixes() {
        assert_eq!(
            super::PREFIXES,
            [
                crate::registration::ORGANIZATION_PREFIX.as_str(),
                crate::registration::PERSON_PREFIX.as_str()
            ]
        );
    }
}
