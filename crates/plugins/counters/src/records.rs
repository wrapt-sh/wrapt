//! What Wrapt asks about the counters: what the search finds, and every night which there are.

use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt as _, TryStreamExt as _};
use uuid::Uuid;
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_core::{Ctx, Timestamp};
use wrapt_graph::{Acl, EntityKey, EntityMeta, EntityState, GraphError, RegistrySource};
use wrapt_search_api::{DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider};

use crate::MODULE;
use crate::counters::{CHANGED, CREATED, Counters, CountersError, Line};

/// The kind of record a counter is.
pub(crate) const KIND: &str = "counter";

/// The search finds a counter by its name.
pub(crate) struct Found(pub Counters);

fn again(error: impl std::fmt::Display) -> ProviderError {
    ProviderError::Retryable(error.to_string())
}

#[async_trait]
impl SearchProvider for Found {
    fn module(&self) -> &'static str {
        MODULE
    }

    fn kinds(&self) -> &'static [&'static str] {
        &[KIND]
    }

    fn prefixes(&self) -> &'static [&'static str] {
        &["CNT"]
    }

    fn triggers(&self) -> &'static [&'static str] {
        &[CREATED, CHANGED]
    }

    async fn documents(&self, cx: &Ctx, id: Uuid) -> Result<Option<EntityDocs>, ProviderError> {
        let found = self.0.lines(cx, Some(id)).await.map_err(again)?;
        let Some(line) = found.into_iter().next() else {
            return Ok(None);
        };
        Ok(Some(EntityDocs {
            reference: line.key.parse::<Ref>().map_err(again)?,
            kind: KIND.to_owned(),
            source_version: line.changes,
            updated_at: line.changed_at,
            docs: vec![
                SearchDoc::main(line.name, DocAcl::org())
                    .with_subtitle(format!("Stands at {}", line.value)),
            ],
        }))
    }

    async fn list_ids(
        &self,
        cx: &Ctx,
        _kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        self.0.ids(cx, after, limit).await.map_err(again)
    }
}

/// The counters as the plugin knows them. Wrapt reports where its own list differs.
pub(crate) struct Kept(pub Counters);

impl RegistrySource for Kept {
    fn module(&self) -> &str {
        MODULE
    }

    fn registry_rows(&self, _: Option<Timestamp>) -> BoxStream<'_, Result<EntityMeta, GraphError>> {
        let all = async {
            let cx = Ctx::system("counters.records", self.0.clock());
            let lines = self.0.lines(&cx, None).await;
            let lines = lines.map_err(|e: CountersError| GraphError::Invalid(e.to_string()))?;
            Ok::<_, GraphError>(stream::iter(lines).map(row))
        };
        stream::once(all).try_flatten().boxed()
    }
}

fn row(line: Line) -> Result<EntityMeta, GraphError> {
    let key = line.key.parse::<HumanKey>();
    Ok(EntityMeta {
        id: line.id,
        key: EntityKey::Key(key.map_err(|e| GraphError::Invalid(e.to_string()))?),
        title: line.name,
        chip_state: None,
        acl: Acl::org(),
        state: EntityState::Active,
        updated_at: line.changed_at,
    })
}
