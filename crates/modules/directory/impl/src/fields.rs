//! The door of plugins that run as their own service (ADR-0126 sections 4 and 7): their token
//! sets the fields their approved manifest declares, on records it can read, and nothing else. A
//! native plugin writes its fields through `DirectoryWrites` in its own transaction.
//!
//! The request is one replacement per field, so it carries no version: the field has one writer,
//! and what other plugins and people change on the record is not touched.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;
use wrapt_authz::effective_classes;
use wrapt_core::principal::{DataClass, ScopeLevel};
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;
use wrapt_directory_api::DirectoryError;
use wrapt_events::Events;
use wrapt_plugin_sdk::directory::{DirectoryEntity, ProvidesDirectory};
use wrapt_projects_api::ProjectDirectory;

use crate::SCHEMA;
use crate::extensions::{ACCOUNT_PROJECT, check_values, entity_of, write_attributes};
use crate::http::dto::{DirectoryAttribute, DirectoryFields};
use crate::peek::{Reader, attributes_of, may_read, parse_ref, row_by_number};
use crate::writes::{Done, Fail, Who, ensure_open, finish};

/// Why the fields were not set.
#[derive(Debug)]
pub(crate) enum Denied {
    /// The caller is no plugin, or may not write here.
    Forbidden(&'static str),
    /// No such record for the caller.
    NotFound,
    /// The values break the plugin's declaration.
    Fields(Vec<FieldError>),
    /// The record is merged away or in the trash.
    Gone(&'static str),
    /// The record's project is archived.
    Archived,
    /// The Directory did not take the write.
    Directory(DirectoryError),
}

impl From<DirectoryError> for Denied {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

/// What the door writes with.
#[derive(Clone)]
pub(crate) struct Door {
    pub(crate) events: Events,
    pub(crate) projects: Option<Arc<dyn ProjectDirectory>>,
}

/// The record a request names.
struct Target {
    kind: DirectoryEntity,
    id: Uuid,
    project: Uuid,
}

impl Reader {
    /// Sets `values` (a `null` removes one) of the calling plugin on `reference` and answers the
    /// plugin's fields there.
    pub(crate) async fn set_fields(
        &self,
        door: &Door,
        cx: &Ctx,
        reference: &str,
        values: &BTreeMap<String, Value>,
    ) -> Result<DirectoryFields, Denied> {
        let p = cx.principal();
        let Some(plugin) = p.plugin_id.as_deref().filter(|_| p.agent.is_none()) else {
            return Err(Denied::Forbidden("Only a plugin sets its own fields."));
        };
        // `crm:write` opens the CRM's records; a plugin's fields take the Directory's own scope.
        let writes = p
            .scopes
            .as_ref()
            .is_some_and(|s| s.grants_module_named("directory", ScopeLevel::Write));
        if !writes {
            return Err(Denied::Forbidden("The plugin needs directory:write."));
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| crate::writes::db_error(&e))?;
        let done = self
            .set_in(&mut tx, door, cx, plugin, reference, values)
            .await;
        let id = match done {
            Ok(id) => id,
            Err(denied) => {
                let _ = tx.rollback().await;
                return Err(denied);
            }
        };
        tx.commit().await.map_err(|e| crate::writes::db_error(&e))?;
        let attributes = self.own_fields(cx, plugin, id).await?;
        Ok(DirectoryFields {
            reference: reference.to_owned(),
            attributes,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn set_in(
        &self,
        tx: &mut Tx,
        door: &Door,
        cx: &Ctx,
        plugin: &str,
        reference: &str,
        values: &BTreeMap<String, Value>,
    ) -> Result<Uuid, Denied> {
        let failed = |fail: Fail| Denied::Directory(finish(fail));
        // The plugin stays as it is read here until the commit, so its purge comes after this
        // write and takes it, or before it and refuses it.
        self.extensions.hold(tx).await?;
        let provides = &self.provided(cx, plugin).await?;
        ensure_open(tx).await.map_err(failed)?;
        let target = self.target(tx, cx, reference).await?;
        let held = effective_classes(cx.principal());
        let refused_class = provides
            .attributes
            .iter()
            .filter(|a| values.contains_key(&a.key))
            .filter_map(|a| a.data_class.as_deref())
            .any(|c| !c.parse::<DataClass>().is_ok_and(|c| held.contains(c)));
        if refused_class {
            return Err(Denied::Forbidden(
                "The plugin was not given the data class of this field.",
            ));
        }
        check_values(provides, target.kind, values).map_err(Denied::Fields)?;
        crate::merge::writable(door.projects.as_deref(), cx, target.project)
            .await
            .map_err(|e| match e {
                DirectoryError::Refused(_) => Denied::Archived,
                other => Denied::Directory(other),
            })?;
        let who = Who {
            source: plugin,
            actor: tx.actor().map(|a| a.user_id().as_uuid()),
            emit: true,
            out: Mutex::new(Vec::new()),
        };
        write_attributes(tx, &who, provides, target.id, values)
            .await
            .map_err(failed)?;
        for event in who.take() {
            door.events
                .emit(tx, event)
                .await
                .map_err(|e| failed(e.into()))?;
        }
        Ok(target.id)
    }

    /// What the calling plugin declares; nothing when its manifest adds nothing.
    async fn provided(&self, cx: &Ctx, plugin: &str) -> Result<ProvidesDirectory, Denied> {
        let installed = self.extensions.installed(cx).await?;
        match installed.into_iter().find(|e| e.plugin == plugin) {
            Some(e) if e.enabled => Ok(e.provides),
            Some(_) => Err(Denied::Forbidden("The plugin is not enabled.")),
            None => Ok(ProvidesDirectory::default()),
        }
    }

    /// The record `reference` names, as far as the caller may read it.
    async fn target(
        &self,
        c: &mut PgConnection,
        cx: &Ctx,
        reference: &str,
    ) -> Result<Target, Denied> {
        let p = cx.principal();
        let module = self.module_for(p);
        let failed = |e: sqlx::Error| Denied::Directory(finish(Fail::from(e)));
        if let Some((kind, number)) = parse_ref(reference) {
            let e = row_by_number(c, kind, number)
                .await
                .map_err(failed)?
                .filter(|e| e.status != "erased" && may_read(p, module, e))
                .ok_or(Denied::NotFound)?;
            match e.status.as_str() {
                "merged" => return Err(Denied::Gone("merged")),
                "trashed" => return Err(Denied::Gone("trashed")),
                _ => {}
            }
            return Ok(Target {
                kind: entity_of(kind),
                id: e.id,
                project: e.project,
            });
        }
        // A product account, by its key. It carries no access rules of its own: it is as open as
        // the Directory is to the caller, in its project.
        let row = account_by_key(c, reference).await.map_err(finish)?;
        let (id, project) = row.ok_or(Denied::NotFound)?;
        if !account_readable(p, module, id, project) {
            return Err(Denied::NotFound);
        }
        Ok(Target {
            kind: DirectoryEntity::Account,
            id,
            project,
        })
    }

    async fn own_fields(
        &self,
        cx: &Ctx,
        plugin: &str,
        id: Uuid,
    ) -> Result<Vec<DirectoryAttribute>, Denied> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| crate::writes::db_error(&e))?;
        let rows = attributes_of(&mut tx, &[id], None).await;
        let _ = tx.rollback().await;
        let rows: Vec<_> = rows
            .map_err(|e| finish(Fail::from(e)))?
            .into_iter()
            .filter(|a| a.source.plugin == plugin)
            .collect();
        Ok(self.attribute_views(cx, &rows).await)
    }
}

/// The account `<namespace>:<account id>` that has a project.
async fn account_by_key(c: &mut PgConnection, key: &str) -> Done<Option<(Uuid, Uuid)>> {
    let row: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT a.id, {ACCOUNT_PROJECT} FROM directory.account a WHERE a.external_key = $1"
    )))
    .bind(key)
    .fetch_optional(c)
    .await?;
    Ok(row.and_then(|(id, project)| Some((id, project?))))
}

fn account_readable(
    p: &wrapt_core::principal::Principal,
    module: &str,
    id: Uuid,
    project: Uuid,
) -> bool {
    matches!(
        wrapt_authz::decide_in_project(
            p,
            wrapt_authz::Action::Read,
            &wrapt_authz::Resource {
                id,
                module,
                visibility: wrapt_authz::Visibility::Org,
                acl_principals: &[],
                data_class: None,
            },
            &wrapt_authz::ProjectFacts::in_project(project),
        ),
        wrapt_authz::ProjectDecision::Allow
    )
}
