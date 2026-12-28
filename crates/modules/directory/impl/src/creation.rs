//! The creation sources (ADR-0126 section 6): the switches that let a plugin create people or
//! organizations beyond the rules that always apply. A plugin's manifest declares a source with
//! its statement (what it creates and collects, why, on what basis); an administrator confirms
//! the statement when switching it on. Every source starts off, and a source without a row is
//! off.
//!
//! A source creates records only while its plugin is enabled, its switch is on and the statement
//! the administrator confirmed is still the installed one: an update that changes the statement
//! stops the source until somebody confirms the new one.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{DirectoryError, PluginLabels};
use wrapt_events::audit;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};
use wrapt_plugin_sdk::directory::CreationSource;

use crate::SCHEMA;
use crate::extensions::ExtensionCatalog;
use crate::writes::{Done, Fail, ensure_open, finish};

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

/// Whether the source creates records now, read in the caller's transaction: a switch-off waits
/// for the creations that saw it on, and a creation that starts after the switch-off committed
/// sees it off.
pub(crate) async fn is_on(c: &mut PgConnection, source: &CreationSource) -> Done<bool> {
    let row: Option<bool> = sqlx::query_scalar(
        "SELECT enabled AND statement_version IS NOT DISTINCT FROM $2 \
         FROM directory.creation_source WHERE id = $1 FOR SHARE",
    )
    .bind(&source.id)
    .bind(source.statement_version())
    .fetch_optional(c)
    .await?;
    Ok(row.unwrap_or(false))
}

/// Forgets the switches of a purged plugin: installed again, its sources start off.
pub(crate) async fn forget_plugin(c: &mut PgConnection, plugin: &str) -> Done<()> {
    sqlx::query("DELETE FROM directory.creation_source WHERE split_part(id, '.', 1) = $1")
        .bind(plugin)
        .execute(c)
        .await?;
    Ok(())
}

/// The sources of the installed plugins, for administrators.
#[derive(Clone)]
pub(crate) struct Sources {
    pub(crate) db: Db,
    pub(crate) plugins: Arc<dyn PluginLabels>,
    pub(crate) extensions: Arc<dyn ExtensionCatalog>,
}

/// Only a person who is an administrator, in their own session: no token, no agent, no service
/// account and no plugin.
fn admin_session(cx: &Ctx) -> Result<(), Refusal> {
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
                return Err(Refusal::Conflict(
                    "plugin_not_enabled",
                    "The plugin of this source is not enabled.",
                ));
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
             changed_by = $4, changed_at = now(), version = version + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(enabled)
        .bind(&confirmed)
        .bind(cx.principal().user_id.as_uuid())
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
    async fn declared(&self, cx: &Ctx, id: &str) -> Result<(bool, CreationSource), Refusal> {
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
async fn record(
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
async fn lock(c: &mut PgConnection, id: &str) -> Result<Switch, sqlx::Error> {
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
