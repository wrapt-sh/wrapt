//! What Wrapt asks an installed plugin about its records: the documents of the search index, who
//! may use the files of a record, and the rows for the nightly check of the register.
//!
//! The index and the register belong to everybody, so what a program says counts for records of
//! its own only.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt as _, TryStreamExt as _};
use tokio::time::Instant;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_core::remote::{Call as Question, Carried, Carrier};
use wrapt_core::time::Timestamp;
use wrapt_files_api::{AttachmentPolicy, RemoteAttachmentPolicy};
use wrapt_graph::{Acl, EntityKey, EntityMeta, EntityState, GraphError, RegistrySource};
use wrapt_plugin_link::Call;
use wrapt_plugin_link::wire::{PLUGIN, RecordPage, RecordRow, RecordsAfter};
use wrapt_search_api::{EntityDocs, ProviderError, RemoteSearchProvider, SearchProvider};

use super::calls::{CallError, lasting, lasting_list};
use super::contracts::{lost, read};
use super::{Offer, OwnRecord, Programs, WeakPrograms};

/// How long the index waits for the documents of a record. It keeps the record locked meanwhile.
const DOCUMENTS: Duration = Duration::from_secs(5);
/// How long an upload, a download or a comment waits for the plugin's word (ADR-0136 section 6).
pub(super) const POLICY: Duration = Duration::from_secs(2);
/// How long a page of records may take.
const PAGE: Duration = Duration::from_secs(10);
/// How long all pages of one plugin may take together. The nightly check has half an hour for
/// everybody.
const RECORDS: Duration = Duration::from_secs(5 * 60);
/// The longest list of records: their ids stay in memory.
const MOST_RECORDS: usize = 2_000_000;

impl Programs {
    /// The installed plugins whose records can be found. One that is off is there too: its records
    /// wait for it.
    #[must_use]
    pub fn search_providers(&self) -> Vec<Arc<dyn SearchProvider>> {
        let offers = self.offers();
        let found = offers.iter().filter(|o| !o.describe.search.is_empty());
        found
            .map(|offer| Arc::new(Search::of(self, offer)) as Arc<dyn SearchProvider>)
            .collect()
    }

    /// Who may use the files of the records of `module`; `None` when no plugin that is on has it.
    #[must_use]
    pub fn attachment_policy(&self, module: &str) -> Option<Arc<dyn AttachmentPolicy>> {
        let offers = self.offers();
        let offer = offers
            .iter()
            .find(|o| o.enabled && o.manifest.namespace() == module)?;
        let asks = Arc::new(Asks::of(self, offer, POLICY));
        Some(Arc::new(RemoteAttachmentPolicy::new(asks)))
    }

    /// The records of every plugin that is on and has some, as it knows them.
    #[must_use]
    pub fn registry_sources(&self) -> Vec<Arc<dyn RegistrySource>> {
        let offers = self.offers();
        let with_records = offers
            .iter()
            .filter(|o| o.enabled && !o.describe.records.is_empty());
        with_records
            .map(|offer| {
                let source = Records {
                    programs: self.downgrade(),
                    plugin: offer.id.clone(),
                    module: offer.manifest.namespace(),
                };
                Arc::new(source) as Arc<dyn RegistrySource>
            })
            .collect()
    }
}

/// Brings a question to one plugin if its program runs now. It changes nothing there, so a lost
/// answer means that the question is asked again some other time.
pub(super) struct Asks {
    programs: WeakPrograms,
    plugin: String,
    patience: Duration,
}

impl Asks {
    fn of(programs: &Programs, offer: &Offer, patience: Duration) -> Self {
        Self::new(programs.downgrade(), offer.id.clone(), patience)
    }

    pub(super) fn new(programs: WeakPrograms, plugin: String, patience: Duration) -> Self {
        Self {
            programs,
            plugin,
            patience,
        }
    }
}

impl Carrier for Asks {
    fn carry<'a>(&'a self, question: Question<'a>) -> Carried<'a> {
        Box::pin(async move {
            let programs = self.programs.upgrade();
            let programs = programs.ok_or_else(|| lost(CallError::NotRunning))?;
            let path = format!("{PLUGIN}/{}/{}", question.contract, question.method);
            let mut call = Call::post(&path, &()).timeout(self.patience);
            call.body = question.arguments.to_vec().into();
            let cx = question.cx.cloned().unwrap_or_else(|| programs.cx());
            let answer = programs.question(&self.plugin, &cx, call).await;
            answer.map_err(lost).and_then(|answer| read(&answer))
        })
    }
}

/// The documents of a plugin's records. They are for the index, so Wrapt asks for them itself, also
/// when a person started the work.
struct Search {
    asks: RemoteSearchProvider,
    programs: WeakPrograms,
    plugin: String,
    module: &'static str,
    kinds: &'static [&'static str],
    prefixes: &'static [&'static str],
}

impl Search {
    fn of(programs: &Programs, offer: &Offer) -> Self {
        let d = &offer.describe;
        let kinds = d.records.iter().filter(|r| d.search.contains(&r.prefix));
        Self {
            asks: RemoteSearchProvider::new(Arc::new(Asks::of(programs, offer, DOCUMENTS))),
            programs: programs.downgrade(),
            plugin: offer.id.clone(),
            module: lasting(&offer.manifest.namespace()),
            kinds: lasting_list(kinds.map(|r| r.entity_type.as_str())),
            prefixes: lasting_list(d.search.iter().map(String::as_str)),
        }
    }

    fn programs(&self) -> Result<Programs, ProviderError> {
        let programs = self.programs.upgrade();
        programs.ok_or_else(|| ProviderError::Away("Wrapt stops".to_owned()))
    }

    /// The error in the words of Wrapt: the index keeps it and writes it into the server's log.
    /// What the plugin said may name people, so it goes into the plugin's own log.
    fn in_our_words(&self, error: &ProviderError) -> ProviderError {
        if let Ok(programs) = self.programs() {
            let about = "its records cannot be indexed now";
            programs.keep_words(&self.plugin, about, &error.to_string());
        }
        let why = "the plugin did not give its records; its log has the reason".to_owned();
        match error {
            ProviderError::Retryable(_) => ProviderError::Retryable(why),
            ProviderError::Permanent(_) => ProviderError::Permanent(why),
            ProviderError::Away(_) => ProviderError::Away("the plugin is away".to_owned()),
        }
    }

    /// Those of `ids` that are records of the plugin.
    async fn own(&self, ids: &[Uuid]) -> Result<Vec<OwnRecord>, ProviderError> {
        let programs = self.programs()?;
        let own = programs.0.deps.shared.own_records(self.module, ids).await;
        own.map_err(ProviderError::Retryable)
    }
}

#[async_trait]
impl SearchProvider for Search {
    fn module(&self) -> &'static str {
        self.module
    }

    fn kinds(&self) -> &'static [&'static str] {
        self.kinds
    }

    fn prefixes(&self) -> &'static [&'static str] {
        self.prefixes
    }

    /// The program reads the events itself and puts its records into the queue.
    fn triggers(&self) -> &'static [&'static str] {
        &[]
    }

    fn remote(&self) -> bool {
        true
    }

    async fn documents(&self, _: &Ctx, id: Uuid) -> Result<Option<EntityDocs>, ProviderError> {
        // No documents deletes those that are there, so this holds for every answer.
        let Some(record) = self.own(&[id]).await?.pop() else {
            return Err(ProviderError::Permanent(
                "this is not a record of the plugin".to_owned(),
            ));
        };
        let cx = self.programs()?.cx();
        let found = self.asks.documents(&cx, id).await;
        let found = found.map_err(|e| self.in_our_words(&e))?;
        // The documents are kept under this id, and who may read them is decided by it. So they
        // must be those of this record, not of another one of the plugin.
        let usable = found.as_ref().is_none_or(|docs| {
            let searched = matches!(&docs.reference, Ref::Key(key)
                if self.prefixes.contains(&key.key.prefix().as_str()));
            searched
                && docs.reference == record.reference
                && docs.kind == record.kind
                && self.kinds.contains(&docs.kind.as_str())
        });
        if usable {
            Ok(found)
        } else {
            Err(ProviderError::Permanent(
                "the plugin gave documents of another record".to_owned(),
            ))
        }
    }

    async fn also_affected(
        &self,
        _: &Ctx,
        event_type: &str,
        id: Uuid,
    ) -> Result<Vec<Uuid>, ProviderError> {
        let cx = self.programs()?.cx();
        let touched = self.asks.also_affected(&cx, event_type, id).await;
        let touched = touched.map_err(|e| self.in_our_words(&e))?;
        let own = self.own(&touched).await?;
        if own.len() < touched.len() {
            let (module, strange) = (self.module, touched.len() - own.len());
            tracing::warn!(module, strange, "the plugin named records of others");
        }
        Ok(own.into_iter().map(|record| record.id).collect())
    }

    async fn list_ids(
        &self,
        _: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        let cx = self.programs()?.cx();
        let ids = self.asks.list_ids(&cx, kind, after, limit).await;
        let ids = ids.map_err(|e| self.in_our_words(&e))?;
        if ids.is_empty() {
            return Ok(ids);
        }
        // The next page begins after the last one.
        let forward = ids.is_sorted_by(|a, b| a < b) && ids.first().copied() > after;
        if !forward || ids.len() > limit as usize {
            return Err(ProviderError::Permanent(
                "the plugin lists its records in the wrong order".to_owned(),
            ));
        }
        // What is missing at the end of the list is deleted from the index. So a page with a
        // record of somebody else is not read as a shorter one: nothing of it counts.
        if self.own(&ids).await?.len() < ids.len() {
            return Err(ProviderError::Permanent(
                "the plugin lists records that are not its own".to_owned(),
            ));
        }
        Ok(ids)
    }
}

/// The records a plugin has in its own tables.
struct Records {
    programs: WeakPrograms,
    plugin: String,
    module: String,
}

impl Records {
    async fn page(&self, after: Option<Uuid>) -> Result<RecordPage, GraphError> {
        let asked = async {
            let programs = self.programs.upgrade().ok_or(CallError::NotRunning)?;
            let path = format!("{PLUGIN}/graph/registry");
            let call = Call::post(&path, &RecordsAfter { after }).timeout(PAGE);
            let cx = programs.cx();
            let answer = programs.question(&self.plugin, &cx, call).await?;
            Ok::<_, CallError>(answer.json()?)
        };
        asked.await.map_err(|e| GraphError::Away(e.to_string()))
    }
}

impl RegistrySource for Records {
    fn module(&self) -> &str {
        &self.module
    }

    fn registry_rows(&self, _: Option<Timestamp>) -> BoxStream<'_, Result<EntityMeta, GraphError>> {
        rows_of(move |after| self.page(after))
    }
}

/// How far a list of records came.
struct Reading {
    /// What the next page begins after; `None` when there is none.
    next: Option<Option<Uuid>>,
    /// The records so far.
    seen: HashSet<Uuid>,
}

/// The rows of all pages. Every page must bring the list forward, and there is an end to what one
/// plugin may list: a list that breaks these rules, and one with a row that says nothing, counts
/// as no list at all. The other plugins are checked all the same.
fn rows_of<'a, F>(
    page: impl Fn(Option<Uuid>) -> F + Send + Sync + 'a,
) -> BoxStream<'a, Result<EntityMeta, GraphError>>
where
    F: Future<Output = Result<RecordPage, GraphError>> + Send + 'a,
{
    let ends = Instant::now() + RECORDS;
    let begin = Reading {
        next: Some(None),
        seen: HashSet::new(),
    };
    stream::try_unfold(begin, move |mut reading| {
        let asked = reading.next.map(&page);
        async move {
            let Some(asked) = asked else {
                return Ok(None);
            };
            let found = tokio::time::timeout_at(ends, asked).await;
            let found = found.map_err(|_| unusable("takes too long"))??;
            let last = found.rows.last().map(|row| row.id);
            if found.next.is_some() && found.next != last {
                return Err(unusable("does not go on from its last record"));
            }
            for row in &found.rows {
                if !reading.seen.insert(row.id) {
                    return Err(unusable("has a record twice"));
                }
            }
            if reading.seen.len() > MOST_RECORDS {
                return Err(unusable("is too long"));
            }
            let rows: Vec<EntityMeta> =
                found.rows.into_iter().map(meta).collect::<Result<_, _>>()?;
            reading.next = found.next.map(Some);
            Ok(Some((stream::iter(rows.into_iter().map(Ok)), reading)))
        }
    })
    .try_flatten()
    .boxed()
}

fn unusable(why: &str) -> GraphError {
    GraphError::Away(format!("the plugin's list of records {why}"))
}

fn meta(row: RecordRow) -> Result<EntityMeta, GraphError> {
    let wrong = |what: &str| unusable(&format!("has a record with {what}"));
    let key = match row.key.parse() {
        Ok(Ref::Key(key)) => match key.child {
            None => EntityKey::Key(key.key),
            Some(child) => EntityKey::Child {
                parent: key.key,
                child,
            },
        },
        Ok(Ref::External(external)) => EntityKey::External(external),
        Err(_) => return Err(wrong("a key that is none")),
    };
    let visibility = wrapt_authz::Visibility::parse(&row.visibility);
    let data_class = row.data_class.as_deref().map(str::parse).transpose();
    Ok(EntityMeta {
        id: row.id,
        key,
        title: row.title,
        chip_state: row.chip_state,
        acl: Acl {
            visibility: visibility.ok_or_else(|| wrong("an unknown visibility"))?,
            principals: row.principals,
            data_class: data_class.map_err(|_| wrong("an unknown data class"))?,
        },
        state: EntityState::parse(&row.state).ok_or_else(|| wrong("an unknown state"))?,
        updated_at: row.updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn row(id: Uuid) -> RecordRow {
        RecordRow {
            id,
            key: "CNT-1".to_owned(),
            title: "Cups".to_owned(),
            chip_state: None,
            visibility: "org".to_owned(),
            principals: Vec::new(),
            data_class: None,
            state: "active".to_owned(),
            updated_at: "2026-12-31T12:00:00Z".parse().unwrap(),
        }
    }

    /// What is read when a program answers with these pages, the last one again and again.
    async fn read(pages: Vec<RecordPage>) -> Result<Vec<Uuid>, String> {
        let pages = Mutex::new(pages);
        let rows = rows_of(|_| {
            let mut pages = pages.lock().unwrap();
            let page = if pages.len() > 1 {
                pages.remove(0)
            } else {
                pages[0].clone()
            };
            async { Ok(page) }
        });
        let rows: Result<Vec<EntityMeta>, GraphError> = rows.try_collect().await;
        match rows {
            Ok(rows) => Ok(rows.into_iter().map(|row| row.id).collect()),
            // Every other error would end the check of everybody's records.
            Err(GraphError::Away(why)) => Err(why),
            Err(other) => panic!("{other}"),
        }
    }

    fn page(rows: &[Uuid], next: Option<Uuid>) -> RecordPage {
        RecordPage {
            rows: rows.iter().copied().map(row).collect(),
            next,
        }
    }

    #[tokio::test]
    async fn a_list_of_records_has_an_end() {
        let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let good = vec![page(&[b, a], Some(a)), page(&[c], Some(c)), page(&[], None)];
        assert_eq!(read(good).await.unwrap(), [b, a, c]);
        assert!(read(vec![page(&[], None)]).await.unwrap().is_empty());
        for (pages, why) in [
            // The same page, and an empty one, again and again.
            (vec![page(&[a], Some(a))], "twice"),
            (vec![page(&[a], Some(a)), page(&[], Some(a))], "go on"),
            (vec![page(&[], Some(a))], "go on"),
            (vec![page(&[a], Some(b))], "go on"),
            (vec![page(&[a, a], None)], "twice"),
        ] {
            let refused = read(pages).await.unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
    }

    #[tokio::test]
    async fn a_row_that_cannot_be_read_ends_the_list_of_its_plugin_only() {
        let breaks: [fn(&mut RecordRow); 4] = [
            |row| row.key = "no key".to_owned(),
            |row| row.visibility = "everybody".to_owned(),
            |row| row.data_class = Some("secret".to_owned()),
            |row| row.state = "lost".to_owned(),
        ];
        for broken in breaks {
            let mut page = page(&[Uuid::now_v7(), Uuid::now_v7()], None);
            broken(&mut page.rows[1]);
            read(vec![page]).await.unwrap_err();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_list_of_records_takes_only_so_long() {
        let rows = rows_of(|_| async {
            tokio::time::sleep(PAGE).await;
            let id = Uuid::now_v7();
            Ok(page(&[id], Some(id)))
        });
        let read: Result<Vec<EntityMeta>, GraphError> = rows.try_collect().await;
        assert!(matches!(read, Err(GraphError::Away(why)) if why.contains("too long")));
    }
}
