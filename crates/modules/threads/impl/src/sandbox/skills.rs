//! `GET /sandbox/{id}/skills/{name}/{version}` (ADR-0094 decision 8): the files of one library
//! skill version for threadd, relayed by the control plane.
//!
//! The core answers only for a name and version in that thread's own `thread_skill` record and
//! only for the sandbox's current generation, so a machine can never read a skill it was not
//! given. The pinned version is served even after the skill was edited or deleted. The answer is
//! `Cache-Control: no-store` (set by the route) and its content is never logged.

use base64::Engine;
use sqlx::Row;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_threads_api::ThreadsError;
use wrapt_threads_api::internal::{
    InternalErrorCode, SandboxHarnessSkill, SandboxSkill, SandboxSkillFile, SkillQuery,
};

use super::{InternalError, fence, locate, number_of, system};
use crate::SCHEMA;
use crate::ThreadsDeps;
use crate::service::{Failure, unavailable};

/// The pinned skill version of a sandbox's thread.
///
/// # Errors
/// `StaleGeneration`; `NotFound` for an unknown sandbox, or a name and version the thread did
/// not pin; `Unavailable`.
pub async fn skill(
    deps: &ThreadsDeps,
    sandbox: &str,
    name: &str,
    version: i32,
    query: &SkillQuery,
) -> Result<SandboxSkill, InternalError> {
    number_of(sandbox)?;
    if query.plugin.is_some() || query.plugin_version.is_some() {
        return Err(InternalError::new(
            InternalErrorCode::InvalidRequest,
            "a plugin skill is fetched from the harness-skills route",
        ));
    }
    let cx = system(deps);
    let sandbox = sandbox.to_owned();
    let name = name.to_owned();
    let generation = query.generation;
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let sandbox = sandbox.clone();
        let name = name.clone();
        Box::pin(async move {
            let (row, sb) = locate(tx, &sandbox, false).await?;
            fence(&sb, generation)?;
            let pinned = sqlx::query(
                "SELECT skill_id, name, digest FROM threads.thread_skill
                 WHERE thread_id = $1 AND lower(name) = lower($2) AND version = $3",
            )
            .bind(row.id)
            .bind(&name)
            .bind(version)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ThreadsError::NotFound)?;
            let skill_id: uuid::Uuid = pinned.try_get("skill_id")?;
            let files = sqlx::query(
                "SELECT path, content, executable FROM threads.skill_file
                 WHERE skill_id = $1 AND version = $2 ORDER BY path COLLATE \"C\"",
            )
            .bind(skill_id)
            .bind(version)
            .fetch_all(&mut **tx)
            .await?;
            let files = files
                .iter()
                .map(|f| {
                    let content: String = f.try_get("content")?;
                    Ok(SandboxSkillFile {
                        path: f.try_get("path")?,
                        executable: f.try_get("executable")?,
                        content_b64: base64::engine::general_purpose::STANDARD
                            .encode(content.as_bytes()),
                    })
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()?;
            if files.is_empty() {
                return Err(unavailable("skill files").into());
            }
            Ok::<_, Failure>(SandboxSkill {
                name: pinned.try_get("name")?,
                version,
                digest: pinned.try_get("digest")?,
                files,
            })
        })
    })
    .await
    .map_err(|e| ThreadsError::from(e).into())
}

/// The files of one skill of a plugin harness the sandbox's thread pinned (PL6, amendment A3):
/// `GET /sandbox/{id}/harness-skills/{plugin}/{version}/{name}`. Answered only for a plugin and
/// version in that thread's own `thread_harness` pins and for the sandbox's current generation,
/// from the content store, so a machine can never read plugin content it was not given. The
/// pinned version is served after the plugin was upgraded or disabled; after a purge the answer
/// is `harness_content_gone`.
///
/// # Errors
/// `StaleGeneration`; `NotFound` for an unknown sandbox or a plugin, version or skill the thread
/// did not pin; `InvalidRequest` when the query names another plugin or version;
/// `HarnessContentGone`; `Unavailable`.
pub async fn harness_skill(
    deps: &ThreadsDeps,
    sandbox: &str,
    plugin: &str,
    version: &str,
    name: &str,
    query: &SkillQuery,
) -> Result<SandboxHarnessSkill, InternalError> {
    number_of(sandbox)?;
    if query.plugin.as_deref().is_some_and(|p| p != plugin)
        || query
            .plugin_version
            .as_deref()
            .is_some_and(|v| v != version)
    {
        return Err(InternalError::new(
            InternalErrorCode::InvalidRequest,
            "the query names another plugin or version than the path",
        ));
    }
    let cx = system(deps);
    let (sandbox, plugin, version, name) = (
        sandbox.to_owned(),
        plugin.to_owned(),
        version.to_owned(),
        name.to_owned(),
    );
    let generation = query.generation;
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (sandbox, plugin, version, name) = (
            sandbox.clone(),
            plugin.clone(),
            version.clone(),
            name.clone(),
        );
        let deps = deps.clone();
        let cx = cx.clone();
        Box::pin(async move {
            let (row, sb) = locate(tx, &sandbox, false).await?;
            fence(&sb, generation)?;
            let pinned = sqlx::query_scalar::<_, String>(
                "SELECT sha256 FROM threads.thread_harness
                 WHERE thread_id = $1 AND plugin_id = $2 AND version = $3",
            )
            .bind(row.id)
            .bind(&plugin)
            .bind(&version)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ThreadsError::NotFound)?;
            let bundle = match deps.harness.pinned(&cx, &plugin, &version).await? {
                Some(b) if b.sha256 == pinned => b,
                _ => return Err(ThreadsError::HarnessContentGone.into()),
            };
            let skill = bundle
                .pieces
                .skills
                .iter()
                .find(|s| s.name == name)
                .ok_or(ThreadsError::NotFound)?;
            if skill.files.is_empty() {
                return Err(unavailable("skill files").into());
            }
            Ok::<_, Failure>(SandboxHarnessSkill {
                plugin,
                plugin_version: version,
                name: skill.name.clone(),
                digest: skill.digest.clone(),
                files: skill
                    .files
                    .iter()
                    .map(|f| SandboxSkillFile {
                        path: f.path.clone(),
                        executable: f.executable,
                        content_b64: base64::engine::general_purpose::STANDARD
                            .encode(f.content.as_bytes()),
                    })
                    .collect(),
            })
        })
    })
    .await
    .map_err(|e| ThreadsError::from(e).into())
}
