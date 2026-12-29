//! The creation sources (ADR-0126 section 6): the switches that let a plugin create people or
//! organizations beyond the rules that always apply. A plugin's manifest declares a source with
//! its statement (what it creates and collects, why, on what basis); an administrator confirms
//! the statement when switching it on. Every source starts off, and a source without a row is
//! off.
//!
//! A source creates records only while its plugin is enabled, its switch is on and the statement
//! the administrator confirmed is still the installed one: an update that changes the statement
//! stops the source until somebody confirms the new one.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::json;
use sqlx::{PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::principal::{DataClassSet, PrincipalKind};
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{
    ClaimRecord, ClaimedRecord, DirectoryError, EntityKind, EntityUpdatedV1, IdentifierKind,
    PluginLabels, SourceArrival, Visibility,
};
use wrapt_events::audit;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};
use wrapt_graph::{Acl, EntityMetaPatch, Graph};
use wrapt_plugin_sdk::directory::{CreatedRecord, CreationSource, LawfulBasis, ProvidesDirectory};
use wrapt_privacy_api::{ActivitySource, LegalBasis, RopaActivity, RopaActivityState};

use crate::SCHEMA;
use crate::extensions::ExtensionCatalog;
use crate::writes::{Done, Fail, Who, about, draft, ensure_open, finish, settled};

/// Why a request about the sources has no answer.
#[derive(Debug)]
pub(crate) enum Refusal {
    /// Not an administrator's own session.
    Forbidden,
    /// No installed plugin declares the source.
    NotFound,
    /// The request names no version.
    NoVersion,
    /// The source changed since the version the request names.
    Stale(Version),
    /// Switching on takes the statement the administrator read.
    NoStatement,
    /// The state refuses the request: a stable reason and what the reader sees.
    Conflict(&'static str, &'static str),
    /// The Directory refused.
    Directory(DirectoryError),
}

/// The source belongs to a plugin that is not enabled.
pub(crate) const PLUGIN_OFF: Refusal = Refusal::Conflict(
    "plugin_not_enabled",
    "The plugin of this source is not enabled.",
);

impl From<Fail> for Refusal {
    fn from(fail: Fail) -> Self {
        Self::Directory(finish(fail))
    }
}

impl From<sqlx::Error> for Refusal {
    fn from(error: sqlx::Error) -> Self {
        Fail::from(error).into()
    }
}

impl From<DirectoryError> for Refusal {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

/// The switch of a source, as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct Switch {
    pub(crate) enabled: bool,
    pub(crate) statement_version: Option<String>,
    pub(crate) changed_by: Option<Uuid>,
    pub(crate) changed_at: Option<Timestamp>,
    version: i64,
}

impl Switch {
    /// A source nobody has touched.
    const fn untouched() -> Self {
        Self {
            enabled: false,
            statement_version: None,
            changed_by: None,
            changed_at: None,
            version: 1,
        }
    }

    pub(crate) fn version(&self) -> Version {
        Version::try_from(self.version).unwrap_or(Version::INITIAL)
    }

    /// Whether the switch is on for the statement the plugin states now.
    pub(crate) fn confirms(&self, source: &CreationSource) -> bool {
        self.enabled && self.statement_version.as_deref() == Some(&source.statement_version())
    }
}

const COLUMNS: &str = "enabled, statement_version, changed_by, changed_at, version";

/// A declared source with its plugin and its switch.
#[derive(Debug, Clone)]
pub(crate) struct Listed {
    pub(crate) plugin: String,
    pub(crate) plugin_name: String,
    /// Whether the plugin is enabled: another plugin's source creates nothing.
    pub(crate) available: bool,
    pub(crate) source: CreationSource,
    pub(crate) switch: Switch,
}

impl Listed {
    /// Whether the source creates records now.
    pub(crate) fn state(&self) -> RopaActivityState {
        if !self.available {
            RopaActivityState::Unavailable
        } else if !self.switch.enabled {
            RopaActivityState::Off
        } else if self.switch.confirms(&self.source) {
            RopaActivityState::On
        } else {
            RopaActivityState::NeedsConfirmation
        }
    }
}

/// Which records a lookup by an address or a domain finds.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Records<'a> {
    /// The ordinary ones. A record that only a creation source made is unknown to the rules that
    /// always apply, so what they create and link does not depend on a switch.
    Ordinary,
    /// Those and the ones the sources of this plugin made.
    WithMadeBy(&'a str),
    /// Every one.
    All,
}

impl Records<'_> {
    /// Pushes the condition on the row `alias`.
    pub(crate) fn push(self, q: &mut QueryBuilder<Postgres>, alias: &str) {
        match self {
            Self::All => {}
            Self::Ordinary => {
                q.push(" AND NOT ").push(source_made(alias));
            }
            Self::WithMadeBy(plugin) => {
                q.push(" AND (NOT ")
                    .push(source_made(alias))
                    .push(format!(
                        " OR split_part({alias}.creation_source, '.', 1) = "
                    ))
                    .push_bind(plugin.to_owned())
                    .push(")");
            }
        }
    }
}

/// The SQL condition that says a record of `directory.person` or `directory.organization` exists
/// only because a creation source made it. The CRM's claim counts besides the mark: a release
/// that does not know the mark adopts a record without clearing it.
pub(crate) fn source_made(alias: &str) -> String {
    format!(
        "({alias}.creation_source IS NOT NULL AND NOT ('{}' = ANY({alias}.sources)))",
        crate::writes::RULE_SOURCE
    )
}

/// The source `id` of the writing plugin, for what it creates.
pub(crate) fn declared<'a>(
    provides: &'a ProvidesDirectory,
    id: &str,
    creates: CreatedRecord,
) -> Done<&'a CreationSource> {
    provides
        .sources
        .iter()
        .find(|s| s.id == id && s.creates == creates)
        .ok_or_else(|| {
            Fail::Dir(DirectoryError::Invalid(
                "the plugin declares no such creation source".to_owned(),
            ))
        })
}

/// Which of `ids` only a creation source made, with the source.
pub(crate) async fn source_made_of(
    c: &mut PgConnection,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, String>, sqlx::Error> {
    let sql = format!(
        "SELECT t.id, t.creation_source FROM directory.person t WHERE t.id = ANY($1) AND {made} \
         UNION ALL SELECT t.id, t.creation_source FROM directory.organization t \
         WHERE t.id = ANY($1) AND {made}",
        made = source_made("t")
    );
    let rows: Vec<(Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(c)
        .await?;
    Ok(rows.into_iter().collect())
}

/// Makes the record an ordinary one: the mark goes, and with it the data class the source gave
/// it. Its change time moves, so a plugin that follows the changed records sees it.
pub(crate) async fn take_over(graph: &Graph, tx: &mut Tx, who: &Who<'_>, id: Uuid) -> Done<()> {
    for (table, event) in [
        ("person", "directory.person.updated"),
        ("organization", "directory.organization.updated"),
    ] {
        let row: Option<(String, Vec<Uuid>)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "UPDATE directory.{table} SET creation_source = NULL, data_class = NULL, \
             updated_at = now() WHERE id = $1 AND creation_source IS NOT NULL \
             RETURNING visibility, acl_principals"
        )))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((visibility, principals)) = row else {
            continue;
        };
        who.touch(id);
        let acl = Acl {
            visibility: if visibility == Visibility::Restricted.as_str() {
                wrapt_graph::Visibility::Restricted
            } else {
                wrapt_graph::Visibility::Org
            },
            principals,
            data_class: None,
        };
        settled(
            graph
                .set_acl(tx, id, &acl, DataClassSet::empty())
                .await
                .map(|_| ()),
        )?;
        if who.emit
            && let Some(about) = about(tx, id).await?
        {
            who.push(draft(
                event,
                &about,
                &EntityUpdatedV1 {
                    id,
                    reference: about.reference.clone(),
                    source_plugin: who.source.to_owned(),
                },
            ));
        }
        return Ok(());
    }
    Ok(())
}

/// [`DirectoryWrites::claim_source_made`](wrapt_directory_api::DirectoryWrites::claim_source_made).
pub(crate) async fn claim(
    graph: &Graph,
    tx: &mut Tx,
    who: &Who<'_>,
    claim: &ClaimRecord,
) -> Done<Option<ClaimedRecord>> {
    let (table, kind) = match claim.kind {
        EntityKind::Person => ("person", IdentifierKind::Email),
        EntityKind::Organization => ("organization", IdentifierKind::Domain),
    };
    let sql = format!(
        "SELECT t.id, t.number FROM directory.identifier i \
         JOIN directory.{table} t ON t.id = i.entity_id \
         WHERE i.project_id = $1 AND i.kind = $2 AND i.valid_to IS NULL \
           AND (i.value_norm = ANY($3) OR i.match_key = ANY($4)) \
           AND t.status = 'active' AND {} \
         ORDER BY i.value_norm = ANY($3) DESC, t.number LIMIT 1 FOR UPDATE OF t",
        source_made("t")
    );
    let found: Option<(Uuid, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(claim.project)
        .bind(kind.as_str())
        .bind(&claim.values)
        .bind(&claim.match_keys)
        .fetch_optional(&mut **tx)
        .await?;
    let Some((id, number)) = found else {
        return Ok(None);
    };
    take_over(graph, tx, who, id).await?;
    crate::legacy::delete_unadopted(tx, &[id]).await?;
    settled(
        graph
            .update_entity(
                tx,
                id,
                EntityMetaPatch {
                    title: Some(claim.title.clone()),
                    ..EntityMetaPatch::default()
                },
            )
            .await,
    )?;
    Ok(Some(ClaimedRecord { id, number }))
}

/// Since when the source creates records, `None` while it does not. Read in the caller's
/// transaction: a switch-off waits for the creations that saw it on, and a creation that starts
/// after the switch-off committed sees it off.
pub(crate) async fn on_since(
    c: &mut PgConnection,
    source: &CreationSource,
) -> Done<Option<Timestamp>> {
    let since: Option<Option<Timestamp>> = sqlx::query_scalar(
        "SELECT changed_at FROM directory.creation_source \
         WHERE id = $1 AND enabled AND statement_version = $2 FOR SHARE",
    )
    .bind(&source.id)
    .bind(source.statement_version())
    .fetch_optional(c)
    .await?;
    Ok(since.flatten())
}

/// Whether the source creates a record for this arrival: it is on, and the arrival is not older
/// than the switch.
pub(crate) async fn takes(
    c: &mut PgConnection,
    source: &CreationSource,
    arrival: SourceArrival,
) -> Done<bool> {
    let since = on_since(c, source).await?;
    Ok(match arrival {
        SourceArrival::At(at) => since.is_some_and(|since| at >= since),
        SourceArrival::Backfill => since.is_some(),
    })
}

/// Forgets the switches of a purged plugin, and then its back-fills: installed again, its
/// sources start off.
pub(crate) async fn forget_plugin(c: &mut PgConnection, plugin: &str) -> Done<()> {
    sqlx::query("DELETE FROM directory.creation_source WHERE split_part(id, '.', 1) = $1")
        .bind(plugin)
        .execute(&mut *c)
        .await?;
    crate::backfill::forget_plugin(c, plugin).await
}

/// The sources of the installed plugins, for administrators.
#[derive(Clone)]
pub(crate) struct Sources {
    pub(crate) db: Db,
    pub(crate) plugins: Arc<dyn PluginLabels>,
    pub(crate) extensions: Arc<dyn ExtensionCatalog>,
}

/// The creation sources as the Record of Processing Activities lists them (ADR-0126 section 9):
/// what each one's plugin states, and whether it runs now. The privacy service authorizes the
/// reader.
pub struct SourceActivities(Sources);

impl SourceActivities {
    /// Over the sources of the installed plugins.
    #[must_use]
    pub fn new(
        db: Db,
        plugins: Arc<dyn PluginLabels>,
        extensions: Arc<dyn ExtensionCatalog>,
    ) -> Self {
        Self(Sources {
            db,
            plugins,
            extensions,
        })
    }
}

#[async_trait::async_trait]
impl ActivitySource for SourceActivities {
    async fn activities(&self, cx: &Ctx) -> Result<Vec<RopaActivity>, String> {
        let listed = self.0.read(cx).await.map_err(|e| format!("{e:?}"))?;
        Ok(listed
            .into_iter()
            .map(|l| RopaActivity {
                state: l.state(),
                since: l.switch.changed_at,
                id: l.source.id,
                module: l.plugin,
                label: l.source.label,
                purpose: l.source.purpose,
                legal_basis: match l.source.lawful_basis {
                    LawfulBasis::Contract => LegalBasis::Contract,
                    LawfulBasis::LegitimateInterest => LegalBasis::LegitimateInterest,
                    LawfulBasis::LegalObligation => LegalBasis::LegalObligation,
                    LawfulBasis::Consent => LegalBasis::Consent,
                }
                .as_str()
                .to_owned(),
                data: l.source.collects,
                grant_class: Some(l.source.data_class),
            })
            .collect())
    }
}

/// Only a person who is an administrator, in their own session: no token, no agent, no service
/// account and no plugin.
pub(crate) fn admin_session(cx: &Ctx) -> Result<(), Refusal> {
    let p = cx.principal();
    if p.kind == PrincipalKind::Session && crate::peek::is_admin(cx) {
        Ok(())
    } else {
        Err(Refusal::Forbidden)
    }
}

impl Sources {
    /// Every declared source, in the order of the plugins and their manifests.
    pub(crate) async fn list(&self, cx: &Ctx) -> Result<Vec<Listed>, Refusal> {
        admin_session(cx)?;
        self.read(cx).await
    }

    /// As [`list`](Self::list), for a caller that was authorized elsewhere.
    pub(crate) async fn read(&self, cx: &Ctx) -> Result<Vec<Listed>, Refusal> {
        let declared: Vec<(String, bool, CreationSource)> = self
            .extensions
            .installed(cx)
            .await?
            .into_iter()
            .flat_map(|p| {
                let (plugin, enabled) = (p.plugin, p.enabled);
                p.provides
                    .sources
                    .into_iter()
                    .map(move |s| (plugin.clone(), enabled, s))
            })
            .collect();
        let ids: Vec<String> = declared.iter().map(|(_, _, s)| s.id.clone()).collect();
        let mut plugins: Vec<String> = declared.iter().map(|(p, _, _)| p.clone()).collect();
        plugins.dedup();
        let names: HashMap<String, String> = self
            .plugins
            .labels(&plugins)
            .await
            .into_iter()
            .map(|l| (l.id, l.name))
            .collect();
        let mut tx = self.begin(cx).await?;
        let mut switches = switches(&mut tx, &ids).await?;
        tx.rollback()
            .await
            .map_err(|e| crate::writes::db_error(&e))?;
        Ok(declared
            .into_iter()
            .map(|(plugin, available, source)| Listed {
                plugin_name: names
                    .get(&plugin)
                    .cloned()
                    .unwrap_or_else(|| plugin.clone()),
                available,
                switch: switches
                    .remove(&source.id)
                    .unwrap_or_else(Switch::untouched),
                plugin,
                source,
            })
            .collect())
    }

    /// Switches `id` on or off. `expected` is the version the administrator saw; switching on
    /// takes the version of the statement they confirmed.
    pub(crate) async fn switch(
        &self,
        cx: &Ctx,
        id: &str,
        expected: Option<Version>,
        enabled: bool,
        statement: Option<&str>,
    ) -> Result<Listed, Refusal> {
        admin_session(cx)?;
        let mut tx = self.begin(cx).await?;
        let done = self
            .switch_in(&mut tx, cx, id, expected, enabled, statement)
            .await;
        if let Err(refused) = done {
            let _ = tx.rollback().await;
            return Err(refused);
        }
        tx.commit().await.map_err(|e| crate::writes::db_error(&e))?;
        self.read(cx)
            .await?
            .into_iter()
            .find(|s| s.source.id == id)
            .ok_or(Refusal::NotFound)
    }

    async fn switch_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: &str,
        expected: Option<Version>,
        enabled: bool,
        statement: Option<&str>,
    ) -> Result<(), Refusal> {
        // The plugins stay as they are read here until the commit: the statement that is
        // confirmed is the one that runs.
        self.extensions.hold(tx).await?;
        let (available, source) = self.declared(cx, id).await?;
        let expected = expected.ok_or(Refusal::NoVersion)?;
        ensure_open(tx).await?;
        let now = lock(tx, id).await?;
        if now.version() != expected {
            return Err(Refusal::Stale(now.version()));
        }
        let stated = source.statement_version();
        if enabled {
            let confirmed = statement.ok_or(Refusal::NoStatement)?;
            if confirmed != stated {
                return Err(Refusal::Conflict(
                    "statement_changed",
                    "What the source collects changed since it was shown. Read it again.",
                ));
            }
            if !available {
                return Err(PLUGIN_OFF);
            }
        }
        let same = if enabled {
            now.confirms(&source)
        } else {
            !now.enabled
        };
        if same {
            return Ok(());
        }
        // A switch-off keeps the statement that was confirmed: it says what the source did.
        let confirmed = if enabled {
            Some(stated)
        } else {
            now.statement_version
        };
        sqlx::query(
            "UPDATE directory.creation_source SET enabled = $2, statement_version = $3, \
             changed_by = $4, changed_at = $5, version = version + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(enabled)
        .bind(&confirmed)
        .bind(cx.principal().user_id.as_uuid())
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        let action = if enabled { "enabled" } else { "disabled" };
        record(
            tx,
            cx,
            &format!("directory.source.{action}"),
            json!({"source": id, "statement_version": confirmed}),
        )
        .await
    }

    /// The source `id` as its plugin declares it now, and whether the plugin is enabled.
    pub(crate) async fn declared(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<(bool, CreationSource), Refusal> {
        self.extensions
            .installed(cx)
            .await?
            .into_iter()
            .find_map(|p| {
                let enabled = p.enabled;
                p.provides
                    .sources
                    .into_iter()
                    .find(|s| s.id == id)
                    .map(|s| (enabled, s))
            })
            .ok_or(Refusal::NotFound)
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, Refusal> {
        Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| crate::writes::db_error(&e).into())
    }
}

/// Records `action` in the audit trail, in `tx`: ids, versions and counts, never an address or a
/// name.
pub(crate) async fn record(
    tx: &mut Tx,
    cx: &Ctx,
    action: &str,
    details: serde_json::Value,
) -> Result<(), Refusal> {
    let mut draft =
        AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success).details(details);
    draft.request_id = Some(cx.request_id());
    audit::record(tx, draft)
        .await
        .map_err(|e| Refusal::Directory(DirectoryError::Internal(e.to_string())))?;
    Ok(())
}

async fn switches(
    c: &mut PgConnection,
    ids: &[String],
) -> Result<HashMap<String, Switch>, sqlx::Error> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        #[sqlx(flatten)]
        switch: Switch,
    }
    let sql = format!("SELECT id, {COLUMNS} FROM directory.creation_source WHERE id = ANY($1)");
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(c)
        .await?;
    Ok(rows.into_iter().map(|r| (r.id, r.switch)).collect())
}

/// The switch of `id`, locked for the transaction; a source nobody has touched gets its row.
pub(crate) async fn lock(c: &mut PgConnection, id: &str) -> Result<Switch, sqlx::Error> {
    sqlx::query(
        "INSERT INTO directory.creation_source (id, enabled) VALUES ($1, false) \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .execute(&mut *c)
    .await?;
    let sql = format!("SELECT {COLUMNS} FROM directory.creation_source WHERE id = $1 FOR UPDATE");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_one(c)
        .await
}
