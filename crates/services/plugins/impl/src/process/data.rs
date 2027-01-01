//! What Wrapt asks an installed plugin about its records: the documents of the search index, who
//! may use the files of a record, and the rows for the nightly check of the register.
//!
//! The index and the register belong to everybody, so what a program says counts for records of
//! its own only.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt as _, TryStreamExt as _};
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
use super::{Offer, Programs, WeakPrograms};

/// How long the index waits for the documents of a record. It keeps the record locked meanwhile.
const DOCUMENTS: Duration = Duration::from_secs(5);
/// How long an upload or a download waits for the plugin's word (ADR-0136 section 6).
const POLICY: Duration = Duration::from_secs(2);
/// How long a page of records may take.
const PAGE: Duration = Duration::from_secs(10);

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
struct Asks {
    programs: WeakPrograms,
    plugin: String,
    patience: Duration,
}

impl Asks {
    fn of(programs: &Programs, offer: &Offer, patience: Duration) -> Self {
        Self {
            programs: programs.downgrade(),
            plugin: offer.id.clone(),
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
            module: lasting(&offer.manifest.namespace()),
            kinds: lasting_list(kinds.map(|r| r.entity_type.as_str())),
            prefixes: lasting_list(d.search.iter().map(String::as_str)),
        }
    }

    fn programs(&self) -> Result<Programs, ProviderError> {
        let programs = self.programs.upgrade();
        programs.ok_or_else(|| ProviderError::Away("Wrapt stops".to_owned()))
    }

    /// Those of `ids` that are records of the plugin.
    async fn own(&self, ids: &[Uuid]) -> Result<Vec<Uuid>, ProviderError> {
        let programs = self.programs()?;
        let own = programs.0.deps.shared.own_records(self.module, ids).await;
        let own = own.map_err(ProviderError::Retryable)?;
        if own.len() < ids.len() {
            let (module, strange) = (self.module, ids.len() - own.len());
            tracing::warn!(
                module,
                strange,
                "the plugin named records that are not its own"
            );
        }
        Ok(own)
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
        if self.own(&[id]).await?.is_empty() {
            return Err(ProviderError::Permanent(
                "this is not a record of the plugin".to_owned(),
            ));
        }
        let cx = self.programs()?.cx();
        let found = self.asks.documents(&cx, id).await?;
        let usable = found.as_ref().is_none_or(|docs| {
            let named = matches!(&docs.reference, Ref::Key(key)
                if self.prefixes.contains(&key.key.prefix().as_str()));
            named && self.kinds.contains(&docs.kind.as_str())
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
        let touched = self.asks.also_affected(&cx, event_type, id).await?;
        self.own(&touched).await
    }

    async fn list_ids(
        &self,
        _: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        let cx = self.programs()?.cx();
        let ids = self.asks.list_ids(&cx, kind, after, limit).await?;
        // The next page begins after the last one.
        let forward = ids.is_sorted_by(|a, b| a < b) && ids.first().copied() > after;
        if ids.is_empty() || forward && ids.len() <= limit as usize {
            self.own(&ids).await
        } else {
            Err(ProviderError::Permanent(
                "the plugin lists its records in the wrong order".to_owned(),
            ))
        }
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
        stream::try_unfold(Some(None), move |next| async move {
            let Some(after) = next else {
                return Ok(None);
            };
            let page = self.page(after).await?;
            let rows = page.rows.into_iter().map(meta);
            Ok::<_, GraphError>(Some((stream::iter(rows), page.next.map(Some))))
        })
        .try_flatten()
        .boxed()
    }
}

fn meta(row: RecordRow) -> Result<EntityMeta, GraphError> {
    let wrong = |what: &str| GraphError::Invalid(format!("a record of a plugin has {what}"));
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
