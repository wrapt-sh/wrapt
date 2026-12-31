//! What the plugins service asks the Directory when a plugin's data is deleted (ADR-0126 sections
//! 10 and 11): the counts of the purge preview, and what the plugin asserts there.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_directory_api::DirectoryReads;
use wrapt_plugins_api::{DirectoryPurgePreview, KeptBy, PluginsError, PurgePreviews};
use wrapt_privacy::AssertedEntities;

/// The counts of the purge preview over the Directory's read side.
pub(crate) fn previews(db: &Db) -> Arc<dyn PurgePreviews> {
    Arc::new(DirectoryPurgePreviews {
        directory: Arc::new(wrapt_directory::DirectoryReader::new(db.clone())),
    })
}

/// The purge preview's Directory counts over the Directory's read side (ADR-0126 section 11).
struct DirectoryPurgePreviews {
    directory: Arc<dyn DirectoryReads>,
}

#[async_trait]
impl PurgePreviews for DirectoryPurgePreviews {
    async fn directory(
        &self,
        cx: &Ctx,
        plugin: &str,
    ) -> Result<DirectoryPurgePreview, PluginsError> {
        let counts = self.directory.purge_counts(cx, plugin).await.map_err(|e| {
            tracing::warn!(plugin, error = %e, "the purge preview could not read the Directory");
            PluginsError::Unavailable
        })?;
        Ok(DirectoryPurgePreview {
            people_deleted: counts.people_deleted,
            organizations_deleted: counts.organizations_deleted,
            people_kept: counts.people_kept,
            organizations_kept: counts.organizations_kept,
            kept_by: counts
                .kept_by
                .into_iter()
                .map(|k| KeptBy {
                    name: k.plugin.clone(),
                    plugin: k.plugin,
                    people: k.people,
                    organizations: k.organizations,
                })
                .collect(),
        })
    }
}

/// What a plugin asserts in the Directory, as the safeguards ask for it.
pub(crate) struct AssertedInDirectory<'a> {
    pub(crate) directory: &'a dyn DirectoryReads,
    pub(crate) cx: &'a Ctx,
    pub(crate) plugin: &'a str,
}

#[async_trait]
impl AssertedEntities for AssertedInDirectory<'_> {
    async fn among(&self, ids: &[uuid::Uuid]) -> Result<Vec<uuid::Uuid>, String> {
        self.directory
            .sourced_among(self.cx, self.plugin, ids)
            .await
            .map_err(|e| e.to_string())
    }

    async fn any(&self) -> Result<bool, String> {
        self.directory
            .has_source(self.cx, self.plugin)
            .await
            .map_err(|e| e.to_string())
    }
}
