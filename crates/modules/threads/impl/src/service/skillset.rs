//! Skillsets and thread skill records (ADR-0094 decisions 6, 7, 11): resolving library skill
//! names to the latest live version, the `project_skill` and `thread_skill` rows, and the
//! views by name. A thread pins its versions when it is created and never follows the library
//! afterwards.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::Row;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_threads_api::{SkillOption, ThreadSkillView, ThreadsError};

use super::{Failure, invalid, unavailable};
use crate::builtin_skills;

/// The most library skills a project or a thread holds (ADR-0094 decision 2).
pub(crate) const MAX_SKILLS: usize = 20;

/// A library skill at the version a thread pins.
#[derive(Debug, Clone)]
pub(crate) struct Pinned {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) version: i32,
    pub(crate) digest: String,
}

/// The live skills among `names` (matched case-insensitively), by lowercase name, each at its
/// latest version.
async fn live_by_name(
    tx: &mut Tx,
    names: &[String],
) -> Result<BTreeMap<String, Pinned>, ThreadsError> {
    let lower: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    let rows = sqlx::query(
        "SELECT s.id, s.name, s.latest_version, v.digest
         FROM threads.skill s
         JOIN threads.skill_version v ON v.skill_id = s.id AND v.version = s.latest_version
         WHERE s.deleted_at IS NULL AND lower(s.name) = ANY($1)",
    )
    .bind(&lower)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut out = BTreeMap::new();
    for r in &rows {
        let name: String = r.try_get("name").map_err(unavailable)?;
        out.insert(
            name.to_lowercase(),
            Pinned {
                id: r.try_get("id").map_err(unavailable)?,
                name,
                version: r.try_get("latest_version").map_err(unavailable)?,
                digest: r.try_get("digest").map_err(unavailable)?,
            },
        );
    }
    Ok(out)
}

/// Resolves the names a person chose: at most [`MAX_SKILLS`], no duplicates, every one a live
/// library skill; otherwise `422` at `/skills` or `/skills/<i>`. The order is kept.
pub(crate) async fn resolve_names(
    tx: &mut Tx,
    names: &[String],
) -> Result<Vec<Pinned>, ThreadsError> {
    if names.len() > MAX_SKILLS {
        return Err(invalid(
            "/skills",
            &format!("Pick at most {MAX_SKILLS} skills."),
        ));
    }
    let mut seen = BTreeSet::new();
    for (i, n) in names.iter().enumerate() {
        if !seen.insert(n.to_lowercase()) {
            return Err(invalid(&format!("/skills/{i}"), "List each skill once."));
        }
    }
    let live = live_by_name(tx, names).await?;
    names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            live.get(&n.to_lowercase())
                .cloned()
                .ok_or_else(|| invalid(&format!("/skills/{i}"), "Choose a skill in the library."))
        })
        .collect()
}

/// A loop version's skill names split into the live library skills (pinned) and the others,
/// which stay image names (ADR-0094 decision 11).
pub(crate) async fn partition_live(
    tx: &mut Tx,
    names: &[String],
) -> Result<(Vec<Pinned>, Vec<String>), ThreadsError> {
    let live = live_by_name(tx, names).await?;
    let mut pinned: Vec<Pinned> = Vec::new();
    let mut image = Vec::new();
    for n in names {
        match live.get(&n.to_lowercase()) {
            Some(p) if !pinned.iter().any(|q| q.id == p.id) => pinned.push(p.clone()),
            Some(_) => {}
            None => image.push(n.clone()),
        }
    }
    Ok((pinned, image))
}

/// Records the skills a thread starts with, in order.
pub(crate) async fn pin(tx: &mut Tx, thread: Uuid, skills: &[Pinned]) -> Result<(), Failure> {
    for (i, s) in skills.iter().enumerate() {
        sqlx::query(
            "INSERT INTO threads.thread_skill (thread_id, position, skill_id, name, version, digest)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(thread)
        .bind(i16::try_from(i).map_err(unavailable)?)
        .bind(s.id)
        .bind(&s.name)
        .bind(s.version)
        .bind(&s.digest)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// The skillset setting of a platform project (ADR-0112 "Skills save contract"): whether threads
/// list the built-in image skills and the row's version. A project with no row has the defaults,
/// built-ins on and version 1.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Setting {
    pub(crate) include_builtins: bool,
    pub(crate) version: wrapt_core::Version,
}

pub(crate) async fn setting(tx: &mut Tx, project: Uuid) -> Result<Setting, ThreadsError> {
    let row = sqlx::query(
        "SELECT include_builtins, version FROM threads.project_skillset_setting
         WHERE platform_project_id = $1",
    )
    .bind(project)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    match row {
        None => Ok(Setting {
            include_builtins: true,
            version: wrapt_core::Version::INITIAL,
        }),
        Some(r) => Ok(Setting {
            include_builtins: r.try_get("include_builtins").map_err(unavailable)?,
            version: r.try_get("version").map_err(unavailable)?,
        }),
    }
}

/// The live skills of a platform project's skillset, in order, each at its latest version (a
/// deleted library skill drops out). This is what a new thread pins.
pub(crate) async fn project_pinned(
    tx: &mut Tx,
    project: Uuid,
) -> Result<Vec<Pinned>, ThreadsError> {
    let rows = sqlx::query(
        "SELECT s.id, s.name, s.latest_version, v.digest
         FROM threads.project_skillset ps
         JOIN threads.skill s ON s.id = ps.skill_id AND s.deleted_at IS NULL
         JOIN threads.skill_version v ON v.skill_id = s.id AND v.version = s.latest_version
         WHERE ps.platform_project_id = $1 ORDER BY ps.position",
    )
    .bind(project)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok(Pinned {
                id: r.try_get("id").map_err(unavailable)?,
                name: r.try_get("name").map_err(unavailable)?,
                version: r.try_get("latest_version").map_err(unavailable)?,
                digest: r.try_get("digest").map_err(unavailable)?,
            })
        })
        .collect()
}

/// The live skills among `ids`, in the order given: at most [`MAX_SKILLS`], no duplicates, every
/// one a live library skill; otherwise `422` at `/skills` or `/skills/<i>`.
pub(crate) async fn resolve_ids(tx: &mut Tx, ids: &[Uuid]) -> Result<Vec<Pinned>, ThreadsError> {
    if ids.len() > MAX_SKILLS {
        return Err(invalid(
            "/skills",
            &format!("Pick at most {MAX_SKILLS} skills."),
        ));
    }
    let mut seen = BTreeSet::new();
    for (i, id) in ids.iter().enumerate() {
        if !seen.insert(*id) {
            return Err(invalid(&format!("/skills/{i}"), "List each skill once."));
        }
    }
    let rows = sqlx::query(
        "SELECT s.id, s.name, s.latest_version, v.digest
         FROM threads.skill s
         JOIN threads.skill_version v ON v.skill_id = s.id AND v.version = s.latest_version
         WHERE s.deleted_at IS NULL AND s.id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut live = BTreeMap::new();
    for r in &rows {
        let id: Uuid = r.try_get("id").map_err(unavailable)?;
        live.insert(
            id,
            Pinned {
                id,
                name: r.try_get("name").map_err(unavailable)?,
                version: r.try_get("latest_version").map_err(unavailable)?,
                digest: r.try_get("digest").map_err(unavailable)?,
            },
        );
    }
    ids.iter()
        .enumerate()
        .map(|(i, id)| {
            live.get(id)
                .cloned()
                .ok_or_else(|| invalid(&format!("/skills/{i}"), "Choose a skill in the library."))
        })
        .collect()
}

/// Replaces the skills of a platform project's skillset.
pub(crate) async fn set_skillset(
    tx: &mut Tx,
    project: Uuid,
    skills: &[Pinned],
) -> Result<(), Failure> {
    sqlx::query("DELETE FROM threads.project_skillset WHERE platform_project_id = $1")
        .bind(project)
        .execute(&mut **tx)
        .await?;
    for (i, s) in skills.iter().enumerate() {
        sqlx::query(
            "INSERT INTO threads.project_skillset (platform_project_id, position, skill_id)
             VALUES ($1, $2, $3)",
        )
        .bind(project)
        .bind(i16::try_from(i).map_err(unavailable)?)
        .bind(s.id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// What the thread detail says: the pinned library skills with their versions, then the
/// built-ins when the thread lists them.
pub(crate) async fn thread_views(
    tx: &mut Tx,
    modules: &[crate::grants::CompanyModule],
    thread: Uuid,
) -> Result<Vec<ThreadSkillView>, ThreadsError> {
    let rows = sqlx::query(
        "SELECT name, version FROM threads.thread_skill WHERE thread_id = $1 ORDER BY position",
    )
    .bind(thread)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(ThreadSkillView {
            name: r.try_get("name").map_err(unavailable)?,
            version: Some(r.try_get("version").map_err(unavailable)?),
            builtin: false,
        });
    }
    let builtins: bool =
        sqlx::query_scalar("SELECT skills_builtins FROM threads.thread WHERE id = $1")
            .bind(thread)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
    if builtins {
        out.extend(
            builtin_skills::summaries(modules)
                .into_iter()
                .map(|b| ThreadSkillView {
                    name: b.name,
                    version: None,
                    builtin: true,
                }),
        );
    }
    Ok(out)
}

/// The live library skills the start dialog offers, by name.
pub(crate) async fn options(tx: &mut Tx) -> Result<Vec<SkillOption>, ThreadsError> {
    let rows = sqlx::query(
        "SELECT name, description, latest_version FROM threads.skill
         WHERE deleted_at IS NULL ORDER BY lower(name), id",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok(SkillOption {
                name: r.try_get("name").map_err(unavailable)?,
                description: r.try_get("description").map_err(unavailable)?,
                latest_version: r.try_get("latest_version").map_err(unavailable)?,
            })
        })
        .collect()
}
