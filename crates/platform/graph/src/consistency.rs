//! The consistency check of ADR-0008 (plan D15): compares what each module's own tables say about
//! its entities ([`RegistrySource`]) with `graph.entity`, and reports the differences. Nothing is
//! repaired; the report and the log are for people.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use futures_util::StreamExt;
use sqlx::query;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_db::{Db, Tx};

use crate::{EntityKey, EntityMeta, Graph, GraphError, RegistrySource, SCHEMA};

/// Source rows compared per `graph.entity` read.
const BATCH: usize = 500;
/// Registry ids read per page when looking for orphans.
const ORPHAN_PAGE: i64 = 5000;
/// Ids per kind written to the log.
const LOGGED_IDS: usize = 20;

/// A column group that differs between a module's row and `graph.entity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MismatchField {
    /// The key: prefix and number, parent and child key, or the external key.
    Key,
    /// The title (compared after trimming, as the registry stores it).
    Title,
    /// The chip state.
    Chip,
    /// The ACL: visibility, principals (as a set) or data class.
    Acl,
    /// The lifecycle state.
    State,
}

impl MismatchField {
    /// The name used in logs and reports: `key`, `title`, `chip`, `acl` or `state`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Title => "title",
            Self::Chip => "chip",
            Self::Acl => "acl",
            Self::State => "state",
        }
    }
}

/// An entity whose module row and registry row disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mismatch {
    /// The entity id.
    pub id: Uuid,
    /// What differs, in a fixed order.
    pub fields: Vec<MismatchField>,
}

/// What the check found for one module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModuleConsistency {
    /// The module name.
    pub module: String,
    /// Rows the source listed.
    pub checked: u64,
    /// Source rows with no `graph.entity` row.
    pub missing: Vec<Uuid>,
    /// Rows present in both that differ.
    pub mismatched: Vec<Mismatch>,
    /// Registry rows of the module (not external, state `active`, `archived` or `deleted`) that
    /// the source did not list.
    pub orphaned: Vec<Uuid>,
}

impl ModuleConsistency {
    /// Whether the module has no difference.
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        self.missing.is_empty() && self.mismatched.is_empty() && self.orphaned.is_empty()
    }
}

/// The result of [`Graph::check_consistency`], one entry per source in the order given. A source
/// that is [away](GraphError::Away) has none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsistencyReport {
    /// Per module.
    pub modules: Vec<ModuleConsistency>,
}

impl ConsistencyReport {
    /// Whether no module has a difference.
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        self.modules.iter().all(ModuleConsistency::is_consistent)
    }

    /// Rows checked over all modules.
    #[must_use]
    pub fn checked(&self) -> u64 {
        self.modules.iter().map(|m| m.checked).sum()
    }

    /// The entry of `module`.
    #[must_use]
    pub fn module(&self, module: &str) -> Option<&ModuleConsistency> {
        self.modules.iter().find(|m| m.module == module)
    }
}

/// What `graph.entity` holds, in comparable form.
struct Stored {
    key: String,
    title: String,
    chip: Option<String>,
    visibility: String,
    principals: BTreeSet<Uuid>,
    data_class: Option<String>,
    state: String,
}

fn expected_key(key: &EntityKey) -> String {
    match key {
        EntityKey::Key(k) => k.to_string(),
        EntityKey::Child { parent, child } => format!("{parent}/{child}"),
        EntityKey::External(e) => format!("{}:{}", e.namespace(), e.id()),
    }
}

fn differences(expected: &EntityMeta, stored: &Stored) -> Vec<MismatchField> {
    let mut fields = Vec::new();
    if expected_key(&expected.key) != stored.key {
        fields.push(MismatchField::Key);
    }
    if expected.title.trim() != stored.title {
        fields.push(MismatchField::Title);
    }
    if expected.chip_state != stored.chip {
        fields.push(MismatchField::Chip);
    }
    let principals: BTreeSet<Uuid> = expected.acl.principals.iter().copied().collect();
    if expected.acl.visibility.as_str() != stored.visibility
        || principals != stored.principals
        || expected.acl.data_class.map(DataClass::as_str) != stored.data_class.as_deref()
    {
        fields.push(MismatchField::Acl);
    }
    if expected.state.as_str() != stored.state {
        fields.push(MismatchField::State);
    }
    fields
}

impl Graph {
    /// Compares what each source says with `graph.entity` (read as the graph role) and reports
    /// the differences; nothing is changed. `updated_at` is not compared. Titles are compared
    /// after trimming, ACL principals as a set.
    ///
    /// For each source the rows are streamed once, `BATCH` (500) ids per registry read; the ids
    /// seen stay in memory (16 bytes each) to find the orphans afterwards. The check is not one
    /// snapshot: an entity registered while it runs can be reported as orphaned or missing, which
    /// the next run clears. The counts and at most 20 ids per kind are logged at `warn`, never
    /// titles.
    ///
    /// # Errors
    /// A source's stream error or a database error; a registry row that cannot be read.
    #[tracing::instrument(skip_all, fields(sources = sources.len()))]
    pub async fn check_consistency(
        &self,
        db: &Db,
        cx: &Ctx,
        sources: &[Arc<dyn RegistrySource>],
    ) -> Result<ConsistencyReport, GraphError> {
        let mut report = ConsistencyReport::default();
        for source in sources {
            match check_module(db, cx, source.as_ref()).await {
                Ok(module) => {
                    log_module(&module);
                    report.modules.push(module);
                }
                // Half a list would make the rest look lost.
                Err(GraphError::Away(why)) => {
                    let module = source.module();
                    tracing::warn!(module, why, "its records are not checked this time");
                }
                Err(error) => return Err(error),
            }
        }
        Ok(report)
    }
}

async fn check_module(
    db: &Db,
    cx: &Ctx,
    source: &dyn RegistrySource,
) -> Result<ModuleConsistency, GraphError> {
    let mut out = ModuleConsistency {
        module: source.module().to_owned(),
        ..ModuleConsistency::default()
    };
    let mut seen: HashSet<Uuid> = HashSet::new();
    let mut batch: Vec<EntityMeta> = Vec::with_capacity(BATCH);
    let mut rows = source.registry_rows(None);
    while let Some(row) = rows.next().await {
        let row = row?;
        out.checked += 1;
        seen.insert(row.id);
        batch.push(row);
        if batch.len() == BATCH {
            compare_batch(db, cx, &mut batch, &mut out).await?;
        }
    }
    drop(rows);
    compare_batch(db, cx, &mut batch, &mut out).await?;
    find_orphans(db, cx, &seen, &mut out).await?;
    Ok(out)
}

/// Compares the batch with `graph.entity` and empties it.
async fn compare_batch(
    db: &Db,
    cx: &Ctx,
    batch: &mut Vec<EntityMeta>,
    out: &mut ModuleConsistency,
) -> Result<(), GraphError> {
    if batch.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = batch.iter().map(|m| m.id).collect();
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let rows = query!(
        r#"SELECT e.id AS "id!", e.prefix, e.number, e.external_key, p.number AS "parent_number?",
                  e.child_kind, e.child_number, e.title AS "title!", e.chip_state,
                  e.visibility AS "visibility!", e.acl_principals AS "acl_principals!",
                  e.data_class, e.state AS "state!"
           FROM graph.entity e LEFT JOIN graph.entity p ON p.id = e.parent_id
           WHERE e.id = ANY($1)"#,
        &ids
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let mut stored: HashMap<Uuid, Stored> = HashMap::with_capacity(rows.len());
    for r in rows {
        let key = match (r.external_key, r.prefix, r.number, r.parent_number) {
            (Some(external), ..) => external,
            (None, Some(prefix), Some(n), _) => format!("{prefix}-{n}"),
            (None, Some(prefix), None, Some(p)) => format!(
                "{prefix}-{p}/{}-{}",
                r.child_kind.unwrap_or_default(),
                r.child_number.unwrap_or_default()
            ),
            _ => {
                return Err(GraphError::Registry(format!(
                    "entity {} has an inconsistent key",
                    r.id
                )));
            }
        };
        stored.insert(
            r.id,
            Stored {
                key,
                title: r.title,
                chip: r.chip_state,
                visibility: r.visibility,
                principals: r.acl_principals.into_iter().collect(),
                data_class: r.data_class,
                state: r.state,
            },
        );
    }
    for expected in batch.drain(..) {
        match stored.get(&expected.id) {
            None => out.missing.push(expected.id),
            Some(s) => {
                let fields = differences(&expected, s);
                if !fields.is_empty() {
                    out.mismatched.push(Mismatch {
                        id: expected.id,
                        fields,
                    });
                }
            }
        }
    }
    Ok(())
}

/// Registry rows of the module that the source did not list, paged by id.
async fn find_orphans(
    db: &Db,
    cx: &Ctx,
    seen: &HashSet<Uuid>,
    out: &mut ModuleConsistency,
) -> Result<(), GraphError> {
    let mut after = Uuid::nil();
    loop {
        let mut tx = Tx::begin(db, SCHEMA, cx).await?;
        let ids: Vec<Uuid> = query!(
            r#"SELECT id AS "id!" FROM graph.entity
               WHERE module = $1 AND external_key IS NULL
                 AND state IN ('active', 'archived', 'deleted') AND id > $2
               ORDER BY id LIMIT $3"#,
            out.module,
            after,
            ORPHAN_PAGE
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| r.id)
        .collect();
        tx.commit().await?;
        let Some(last) = ids.last().copied() else {
            return Ok(());
        };
        out.orphaned
            .extend(ids.iter().filter(|id| !seen.contains(id)));
        if i64::try_from(ids.len()).unwrap_or(i64::MAX) < ORPHAN_PAGE {
            return Ok(());
        }
        after = last;
    }
}

fn log_module(m: &ModuleConsistency) {
    if m.is_consistent() {
        tracing::info!(module = %m.module, checked = m.checked, "registry is consistent");
        return;
    }
    let ids = |ids: &mut dyn Iterator<Item = Uuid>| -> Vec<String> {
        ids.take(LOGGED_IDS).map(|id| id.to_string()).collect()
    };
    tracing::warn!(
        module = %m.module,
        checked = m.checked,
        missing = m.missing.len(),
        mismatched = m.mismatched.len(),
        orphaned = m.orphaned.len(),
        missing_ids = ?ids(&mut m.missing.iter().copied()),
        mismatched_ids = ?ids(&mut m.mismatched.iter().map(|x| x.id)),
        orphaned_ids = ?ids(&mut m.orphaned.iter().copied()),
        "registry differs from the module tables; nothing was repaired"
    );
}
