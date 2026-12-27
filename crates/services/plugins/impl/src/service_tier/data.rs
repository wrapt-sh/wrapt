//! `plugin_data` (PL8 D7, amendments A3 and A10): namespaced JSON documents of a service plugin,
//! scoped to one project.
//!
//! Who may call:
//! * the **service door** (`DataAccess::Service`): the plugin's own token, whose plugin id comes
//!   from the credential (never the request) and must be the path's, or a workspace admin;
//!   agents are refused;
//! * the **viewer door** (`DataAccess::Viewer`): a member (not a guest, not an agent, not a plugin
//!   token) acting through the host, in a project they belong to.
//!
//! Every call: the plugin must be an enabled HTTP service plugin; the collection is one its
//! approved manifest declares in `permissions.data_collections`; the caller holds the collection's
//! data class (`internal` needs none); the project comes from `resolve_project` and, while project
//! isolation is on, is also one the plugin's live token holds. Every statement filters on the plugin id and the project id.

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::principal::{
    DataClass, ModuleName, PrincipalKind, Role, ScopeLevel, register_plugin_module,
};
use wrapt_core::{Ctx, FieldError};
use wrapt_plugins_api::{
    DataAccess, DataAddress, DataDoc, DataPage, DataWrite, DataWritten, PluginData, PluginsError,
};
use wrapt_projects_api::{ProjectsError, resolve_project};

use super::repo::{self as tier_repo, DataAddr, DataPut, DataRow};
use crate::error::{db, internal, sqlx_err};
use crate::repo;
use crate::service::{Plugins, gate, is_http_service};

/// The largest document, serialized.
pub const MAX_DOC_BYTES: usize = 256 * 1024;
const DEFAULT_PAGE: u32 = 50;
const MAX_PAGE: u32 = 200;
/// The class that needs no grant: ordinary workspace-internal data.
const INTERNAL: &str = "internal";

fn invalid(pointer: &str, code: &str, message: &str) -> PluginsError {
    PluginsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn name_ok(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

fn view(row: DataRow) -> DataDoc {
    DataDoc {
        project_id: row.project_id,
        collection: row.collection,
        key: row.key,
        doc: row.doc,
        version: row.version,
        subject_user_id: row.subject_user_id,
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

fn projects_err(e: ProjectsError) -> PluginsError {
    match e {
        ProjectsError::NotFound | ProjectsError::ModuleDisabled => PluginsError::NotFound,
        ProjectsError::Required => invalid(
            "/project",
            "project.required",
            "Name the project: the caller reaches more than one.",
        ),
        ProjectsError::Invalid(errors) => PluginsError::Invalid(errors),
        ProjectsError::Archived => PluginsError::InvalidState("project_archived"),
        ProjectsError::Forbidden | ProjectsError::AgentUnsupported => PluginsError::Forbidden,
        ProjectsError::Unavailable => PluginsError::Unavailable,
        other => internal(&other),
    }
}

/// The door's gate (A10 for the viewer).
fn authorize(cx: &Ctx, at: DataAccess, plugin: &str, write: bool) -> Result<(), PluginsError> {
    let p = cx.principal();
    match at {
        DataAccess::Service => match &p.plugin_id {
            Some(own) if own == plugin => Ok(()),
            Some(_) => Err(PluginsError::Forbidden),
            None => gate(cx, true),
        },
        DataAccess::Viewer => {
            if p.plugin_id.is_some() {
                return Err(PluginsError::Forbidden);
            }
            if p.kind == PrincipalKind::System {
                return Ok(());
            }
            if p.kind == PrincipalKind::Agent || p.role == Role::Guest {
                return Err(PluginsError::Forbidden);
            }
            if let Some(scopes) = &p.scopes {
                let level = if write {
                    ScopeLevel::Write
                } else {
                    ScopeLevel::Read
                };
                let ok = register_plugin_module(wrapt_plugins_api::MODULE)
                    .ok()
                    .and_then(|m| m.parse::<ModuleName>().ok())
                    .is_some_and(|m| scopes.grants_module(m, level));
                if !ok {
                    return Err(PluginsError::Forbidden);
                }
            }
            Ok(())
        }
    }
}

impl Plugins {
    /// The checks every call makes, in one transaction `tx`: the door, the plugin, its approved
    /// collection, the caller's class, the project. Returns the project.
    async fn data_checks(
        &self,
        cx: &Ctx,
        tx: &mut wrapt_db::Tx,
        at: &DataAddress<'_>,
        write: bool,
    ) -> Result<Uuid, PluginsError> {
        authorize(cx, at.access, at.plugin, write)?;
        if !name_ok(at.collection) {
            return Err(invalid(
                "/collection",
                "collection_invalid",
                "A collection is 1 to 64 characters of a-z, 0-9, underscore, dot and hyphen.",
            ));
        }
        let rows = repo::all(tx, false).await.map_err(sqlx_err)?;
        let row = rows
            .iter()
            .find(|r| r.id == at.plugin)
            .ok_or(PluginsError::NotFound)?;
        if !is_http_service(row) {
            return Err(PluginsError::InvalidState("not_a_service_plugin"));
        }
        let service = self
            .approved_service_of(tx, row)
            .await?
            .ok_or(PluginsError::InvalidState("not_enabled"))?;
        let declared = service
            .manifest
            .permissions
            .data_collections
            .iter()
            .find(|c| c.name == at.collection)
            .ok_or_else(|| {
                invalid(
                    "/collection",
                    "not_declared",
                    "The plugin's approved manifest does not declare this collection.",
                )
            })?;
        // The class: `internal` needs no grant; any other class must be held (an unknown class
        // is held by no one).
        if declared.data_class != INTERNAL {
            let held = declared
                .data_class
                .parse::<DataClass>()
                .is_ok_and(|class| cx.principal().data_classes.contains(class));
            if !held {
                return Err(PluginsError::Forbidden);
            }
        }
        let directory = self
            .projects
            .get()
            .ok_or(PluginsError::Unavailable)?
            .clone();
        let resolved = resolve_project(
            directory.as_ref(),
            cx.principal(),
            at.project,
            at.plugin,
            write,
        )
        .await
        .map_err(projects_err)?;
        let project = resolved.project.id.as_uuid();
        // While project isolation is on, the project must be one the plugin's live token holds
        // (the admin approved it for these). While it is off no project term applies anywhere.
        if cx.principal().projects.is_scoped() {
            let held = tier_repo::live_credential(tx, at.plugin)
                .await
                .map_err(sqlx_err)?
                .is_some_and(|c| c.project_ids.contains(&project));
            if !held {
                return Err(PluginsError::NotFound);
            }
        }
        Ok(project)
    }
}

fn check_key(key: &str) -> Result<(), PluginsError> {
    if name_ok(key) {
        Ok(())
    } else {
        Err(invalid(
            "/key",
            "key_invalid",
            "A key is 1 to 64 characters of a-z, 0-9, underscore, dot and hyphen.",
        ))
    }
}

#[async_trait]
impl PluginData for Plugins {
    async fn data_get(
        &self,
        cx: &Ctx,
        at: DataAddress<'_>,
        key: &str,
    ) -> Result<DataDoc, PluginsError> {
        check_key(key)?;
        let mut tx = self.begin(cx).await?;
        let project = self.data_checks(cx, &mut tx, &at, false).await?;
        let row = tier_repo::data_get(
            &mut tx,
            &DataAddr {
                plugin_id: at.plugin,
                project_id: project,
                collection: at.collection,
                key,
            },
        )
        .await
        .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        row.map(view).ok_or(PluginsError::NotFound)
    }

    async fn data_put(
        &self,
        cx: &Ctx,
        at: DataAddress<'_>,
        key: &str,
        write: DataWrite,
        expected_version: Option<i64>,
    ) -> Result<DataWritten, PluginsError> {
        check_key(key)?;
        // `Some(0)` is create-only (a patch of an absent document); a client that sends `0` can
        // only create, never overwrite.
        if expected_version.is_some_and(|v| v < 0) {
            return Err(invalid(
                "/version",
                "version_invalid",
                "A version is a positive number.",
            ));
        }
        let size = serde_json::to_vec(&write.doc)
            .map_err(|e| internal(&e))?
            .len();
        if size > MAX_DOC_BYTES {
            return Err(PluginsError::Refused {
                code: "data_too_large",
                message: "A document is at most 256 KiB.".to_owned(),
                details: None,
            });
        }
        if at.access == DataAccess::Viewer && write.subject_user_id.is_some() {
            return Err(invalid(
                "/subject_user_id",
                "not_allowed",
                "Only the plugin's own token attaches a document to a person.",
            ));
        }
        let mut tx = self.begin(cx).await?;
        let project = self.data_checks(cx, &mut tx, &at, true).await?;
        let addr = DataAddr {
            plugin_id: at.plugin,
            project_id: project,
            collection: at.collection,
            key,
        };
        // A write through the host keeps the subject the plugin set.
        let subject = if at.access == DataAccess::Viewer {
            tier_repo::data_get(&mut tx, &addr)
                .await
                .map_err(sqlx_err)?
                .and_then(|d| d.subject_user_id)
        } else {
            write.subject_user_id
        };
        let outcome = tier_repo::data_put(
            &mut tx,
            &addr,
            &write.doc,
            subject,
            expected_version,
            cx.now(),
        )
        .await
        .map_err(sqlx_err)?;
        let written = match outcome {
            DataPut::Created(row) => DataWritten {
                doc: view(row),
                created: true,
            },
            DataPut::Updated(row) => DataWritten {
                doc: view(row),
                created: false,
            },
            DataPut::Conflict(current) => {
                tx.rollback().await.map_err(|e| db(&e))?;
                return Err(PluginsError::VersionConflict { current });
            }
            DataPut::Missing => {
                tx.rollback().await.map_err(|e| db(&e))?;
                return Err(PluginsError::NotFound);
            }
            DataPut::LimitReached => {
                tx.rollback().await.map_err(|e| db(&e))?;
                return Err(PluginsError::Refused {
                    code: "data_limit_reached",
                    message: "A plugin keeps at most 10000 documents in a project.".to_owned(),
                    details: None,
                });
            }
        };
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(written)
    }

    async fn data_delete(
        &self,
        cx: &Ctx,
        at: DataAddress<'_>,
        key: &str,
        expected_version: Option<i64>,
    ) -> Result<(), PluginsError> {
        check_key(key)?;
        let mut tx = self.begin(cx).await?;
        let project = self.data_checks(cx, &mut tx, &at, true).await?;
        let addr = DataAddr {
            plugin_id: at.plugin,
            project_id: project,
            collection: at.collection,
            key,
        };
        let deleted = tier_repo::data_delete(&mut tx, &addr, expected_version)
            .await
            .map_err(sqlx_err)?;
        if !deleted {
            // Not deleted: no document, or another version than the one expected.
            let current = tier_repo::data_get(&mut tx, &addr)
                .await
                .map_err(sqlx_err)?;
            tx.rollback().await.map_err(|e| db(&e))?;
            return Err(match current {
                Some(c) => PluginsError::VersionConflict { current: c.version },
                None => PluginsError::NotFound,
            });
        }
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(())
    }

    async fn data_list(
        &self,
        cx: &Ctx,
        at: DataAddress<'_>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<DataPage, PluginsError> {
        if let Some(c) = cursor {
            check_key(c)
                .map_err(|_| invalid("/cursor", "cursor_invalid", "The cursor is not valid."))?;
        }
        let limit = if limit == 0 {
            DEFAULT_PAGE
        } else {
            limit.min(MAX_PAGE)
        };
        let mut tx = self.begin(cx).await?;
        let project = self.data_checks(cx, &mut tx, &at, false).await?;
        let mut rows = tier_repo::data_list(
            &mut tx,
            at.plugin,
            project,
            at.collection,
            cursor,
            i64::from(limit) + 1,
        )
        .await
        .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let next_cursor = if rows.len() > limit as usize {
            rows.truncate(limit as usize);
            rows.last().map(|r| r.key.clone())
        } else {
            None
        };
        Ok(DataPage {
            items: rows.into_iter().map(view).collect(),
            next_cursor,
        })
    }
}
