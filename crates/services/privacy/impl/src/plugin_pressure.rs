//! What privacy still needs from a plugin's data (ADR-0115 A1, PL1b): the question the plugins
//! service asks before a purge. It counts, for the modules a plugin owns, the open requests that
//! may touch them, the active legal holds on their entities or on entities linked to them and the handler tasks that still wait
//! for external deletions (files, search documents, object cleanup).

use std::collections::BTreeMap;

use uuid::Uuid;

use crate::error::AdminResult;
use crate::service::Privacy;

/// What keeps a plugin's data from being purged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataPressure {
    /// Open requests (not completed, closed or rejected) that may touch the modules: every one
    /// without tasks yet (not fanned out, so it may touch anything) and every one with an
    /// unfinished task of one of the modules.
    pub open_requests: u64,
    /// Entities of the modules that an active legal hold covers: held themselves, or linked to a
    /// held entity (ADR-0019).
    pub holds: u64,
    /// Handler tasks of the modules waiting for external deletions, by module.
    pub waiting: BTreeMap<String, u64>,
}

impl DataPressure {
    /// Whether nothing blocks.
    #[must_use]
    pub fn is_clear(&self) -> bool {
        self.open_requests == 0 && self.holds == 0 && self.waiting.is_empty()
    }
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// Graph entities of some entity types in a module that another plugin owns: Analytics keeps its
/// `MET`, `annotation:` and `event_definition:` entities in the graph module `product`, which
/// Product Analytics owns, so a hold on one of them must block the Analytics purge and nothing
/// else (PL7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnedEntities<'a> {
    /// The graph module the entities live in.
    pub module: &'a str,
    /// The entity types of that module the plugin owns.
    pub entity_types: &'a [&'a str],
}

/// The entities of another plugin's store that count as the purged plugin's data: since release
/// R2 the people and organizations the CRM, Web Analytics, Meetings and Campaigns know live in the
/// Directory's tables and graph module, so a hold on one of them, or an open request that the
/// Directory still has a task for, must block the purge of the plugin that asserts them
/// (ADR-0126 section 10). The composition root implements it over the Directory's read port;
/// this crate never reads the Directory's tables.
#[async_trait::async_trait]
pub trait AssertedEntities: Send + Sync {
    /// Which of `ids` the plugin asserts.
    ///
    /// # Errors
    /// A description when the store cannot be read; the purge is refused then.
    async fn among(&self, ids: &[Uuid]) -> Result<Vec<Uuid>, String>;

    /// Whether the plugin asserts anything there at all.
    ///
    /// # Errors
    /// As [`among`](Self::among).
    async fn any(&self) -> Result<bool, String>;
}

/// A plugin's assertions in another store (see [`AssertedEntities`]) and the handler module whose
/// unfinished tasks count while it asserts anything.
#[derive(Clone, Copy)]
pub struct AssertedData<'a> {
    /// The handler module of that store (`directory`): its unfinished C15 tasks and waiting
    /// external deletions block the purge, as the plugin's own do.
    pub task_module: &'a str,
    /// What the plugin asserts there.
    pub entities: &'a dyn AssertedEntities,
}

impl Privacy {
    /// What privacy still needs from the data of `modules` (the handler and graph module names a
    /// plugin owns).
    ///
    /// # Errors
    /// [`PrivacyAdminError::Unavailable`] when the database cannot be reached.
    pub async fn data_pressure(&self, modules: &[String]) -> AdminResult<DataPressure> {
        self.data_pressure_with(modules, &[]).await
    }

    /// [`data_pressure`](Self::data_pressure) plus the held entities of `owned` (entity types of
    /// a graph module the plugin shares with another).
    ///
    /// # Errors
    /// [`PrivacyAdminError::Unavailable`] when the database cannot be reached.
    pub async fn data_pressure_with(
        &self,
        modules: &[String],
        owned: &[OwnedEntities<'_>],
    ) -> AdminResult<DataPressure> {
        self.data_pressure_scoped(modules, owned, None).await
    }

    /// [`data_pressure_with`](Self::data_pressure_with) plus what the plugin asserts in another
    /// store: held (or linked-to-held) entities it asserts count as its data, and while it asserts
    /// anything the unfinished tasks of that store's handler count too.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Unavailable`] when the database or the other store cannot be reached.
    pub async fn data_pressure_scoped(
        &self,
        modules: &[String],
        owned: &[OwnedEntities<'_>],
        asserted: Option<AssertedData<'_>>,
    ) -> AdminResult<DataPressure> {
        let unavailable = |why: String| {
            tracing::warn!(error = %why, "the purge safeguards could not read the asserted entities");
            crate::error::PrivacyAdminError::Unavailable
        };
        // The tasks that count: the plugin's own modules and, while it asserts something in the
        // other store, that store's handler.
        let mut task_modules: Vec<String> = modules.to_vec();
        if let Some(a) = asserted
            && a.entities.any().await.map_err(unavailable)?
        {
            task_modules.push(a.task_module.to_owned());
        }
        let mut tx = self.read_tx().await?;
        let open: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM privacy.request r \
             WHERE r.status NOT IN ('completed', 'closed', 'rejected') \
               AND (NOT EXISTS (SELECT 1 FROM privacy.request_task t WHERE t.request_id = r.id) \
                    OR EXISTS (SELECT 1 FROM privacy.request_task t \
                               WHERE t.request_id = r.id AND t.module = ANY($1) \
                                 AND t.status <> 'done'))",
        )
        .bind(&task_modules)
        .fetch_one(&mut *tx)
        .await?;
        let waiting: Vec<(String, i64)> = sqlx::query_as(
            "SELECT module, count(*) FROM privacy.request_task \
             WHERE module = ANY($1) AND status = 'waiting' GROUP BY module",
        )
        .bind(&task_modules)
        .fetch_all(&mut *tx)
        .await?;
        let held: Vec<Uuid> = sqlx::query_scalar(
            "SELECT entity_id FROM privacy.legal_hold WHERE released_at IS NULL",
        )
        .fetch_all(&mut *tx)
        .await?;
        // A hold protects the held entity and what is linked to it (ADR-0019): it applies to the
        // modules' data when a held entity, or one linked to a held entity, belongs to them.
        let mut covered = held.clone();
        covered.extend(self.0.graph.linked_entity_ids_any(&mut tx, &held).await?);
        let owners = self.0.graph.entity_acl_any(&mut tx, &covered).await?;
        let counted: std::collections::BTreeSet<Uuid> = owners
            .iter()
            .filter(|(_, e)| modules.contains(&e.module))
            .map(|(id, _)| *id)
            .collect();
        let mut holds = counted.len();
        if !owned.is_empty() {
            let ids: Vec<Uuid> = covered.clone();
            let kinds = self.0.graph.entity_kinds_any(&mut tx, &ids).await?;
            holds += kinds
                .values()
                .filter(|(module, entity_type)| {
                    // Entities of the plugin's own modules are counted above.
                    !modules.contains(module)
                        && owned.iter().any(|o| {
                            o.module == module && o.entity_types.contains(&entity_type.as_str())
                        })
                })
                .count();
        }
        drop(tx);
        // Held entities of another store that the plugin asserts count as its data too.
        if let Some(a) = asserted {
            let rest: Vec<Uuid> = covered
                .iter()
                .copied()
                .filter(|id| !counted.contains(id))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            if !rest.is_empty() {
                holds += a.entities.among(&rest).await.map_err(unavailable)?.len();
            }
        }
        Ok(DataPressure {
            open_requests: count(open),
            holds: u64::try_from(holds).unwrap_or(u64::MAX),
            waiting: waiting.into_iter().map(|(m, n)| (m, count(n))).collect(),
        })
    }
}
