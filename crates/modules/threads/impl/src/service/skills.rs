//! The skills library (ADR-0094; THR-FR-160 to 169). Members read built-in and live library
//! skills; writes are a human administrator's. A save never edits a version: it adds the next
//! one. Events carry names and versions only (never content) and are organisation-visible, and
//! every write leaves an audit row.

use std::collections::BTreeMap;

use async_trait::async_trait;
use base64::Engine;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::id::UserId;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, Timestamp, Version, principal::Role};
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, AuditCategory, AuditDraft, AuditOutcome, EventDraft, Subject, audit,
};
use wrapt_threads_api::{
    CreateSkill, ImportSkill, Skill, SkillEventV1, SkillFile, SkillId, SkillSource, SkillSummary,
    SkillVersion, SkillVersionSummary, SkillsService, ThreadsError, UpdateSkill,
};

use super::{Failure, Service, denied, invalid, is_agent, unavailable};
use crate::builtin_skills;
use crate::skills_format::{self, Checked};

fn skill_ref(id: Uuid) -> Result<Ref, ThreadsError> {
    ExternalRef::new("thread_skill", &id.to_string())
        .map(Ref::External)
        .map_err(unavailable)
}

fn db_code(e: &sqlx::Error) -> Option<String> {
    match e {
        sqlx::Error::Database(d) => d.code().map(|c| c.to_string()),
        _ => None,
    }
}

fn clean_note(note: Option<&str>) -> Result<String, ThreadsError> {
    let note = note.unwrap_or_default().trim();
    if note.chars().count() > 500 {
        return Err(invalid("/change_note", "Use at most 500 characters."));
    }
    Ok(note.to_owned())
}

/// The skill row, before the names are resolved.
struct Head {
    id: Uuid,
    name: String,
    description: String,
    latest_version: i32,
    version: Version,
    deleted_at: Option<Timestamp>,
    updated_at: Timestamp,
    updated_by: Uuid,
}

/// What an event and its audit row say about a write.
#[derive(Clone, Copy)]
struct Change<'a> {
    id: Uuid,
    name: &'a str,
    version: i32,
    entity: Version,
}

/// A request to save the next version.
struct Save<'a> {
    files: &'a [SkillFile],
    note: &'a str,
    expected: Option<Version>,
    pointer: &'a str,
}

impl Head {
    fn read(r: &sqlx::postgres::PgRow) -> Result<Self, ThreadsError> {
        Ok(Self {
            id: r.try_get("id").map_err(unavailable)?,
            name: r.try_get("name").map_err(unavailable)?,
            description: r.try_get("description").map_err(unavailable)?,
            latest_version: r.try_get("latest_version").map_err(unavailable)?,
            version: r.try_get("version").map_err(unavailable)?,
            deleted_at: r.try_get("deleted_at").map_err(unavailable)?,
            updated_at: r.try_get("updated_at").map_err(unavailable)?,
            updated_by: r.try_get("updated_by").map_err(unavailable)?,
        })
    }
}

/// `SELECT` of a skill row, completed by `$tail` (a literal), as one static string.
macro_rules! head_sql {
    ($tail:literal) => {
        concat!(
            "SELECT id, name, description, latest_version, version, deleted_at, updated_at, ",
            "updated_by FROM threads.skill ",
            $tail
        )
    };
}

impl Service {
    fn skill_reader(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if is_agent(cx) || cx.principal().role == Role::Guest {
            return Err(ThreadsError::Forbidden);
        }
        // A token scoped away from this module reads nothing here (ADR-0009).
        if !wrapt_authz::module_readable(cx.principal(), "threads") {
            return Err(ThreadsError::Forbidden);
        }
        Ok(())
    }

    fn skill_admin(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        require_admin(cx.principal()).map_err(denied)
    }

    fn is_admin(cx: &Ctx) -> bool {
        cx.principal().role == Role::Admin
    }

    /// Display names of people, by id; an unknown person shows as `Unknown`.
    async fn person_names(&self, ids: &[Uuid]) -> BTreeMap<Uuid, String> {
        let mut out = BTreeMap::new();
        for id in ids {
            if out.contains_key(id) {
                continue;
            }
            let name = match self.deps.identity.user(UserId::from_uuid(*id)).await {
                Ok(Some(u)) => u.display_name,
                _ => "Unknown".to_owned(),
            };
            out.insert(*id, name);
        }
        out
    }

    async fn skill_head(tx: &mut Tx, id: Uuid) -> Result<Head, ThreadsError> {
        let row = sqlx::query(head_sql!("WHERE id = $1"))
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?
            .ok_or(ThreadsError::NotFound)?;
        Head::read(&row)
    }

    /// The row for a caller: members never see a deleted skill.
    async fn visible_head(tx: &mut Tx, cx: &Ctx, id: Uuid) -> Result<Head, ThreadsError> {
        let head = Self::skill_head(tx, id).await?;
        if head.deleted_at.is_some() && !Self::is_admin(cx) {
            return Err(ThreadsError::NotFound);
        }
        Ok(head)
    }

    async fn version_files(
        tx: &mut Tx,
        id: Uuid,
        version: i32,
    ) -> Result<Vec<SkillFile>, ThreadsError> {
        let rows = sqlx::query(
            "SELECT path, content, executable FROM threads.skill_file
             WHERE skill_id = $1 AND version = $2 ORDER BY path COLLATE \"C\"",
        )
        .bind(id)
        .bind(version)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        rows.iter()
            .map(|r| {
                Ok(SkillFile {
                    path: r.try_get("path").map_err(unavailable)?,
                    content: r.try_get("content").map_err(unavailable)?,
                    executable: r.try_get("executable").map_err(unavailable)?,
                })
            })
            .collect()
    }

    fn version_summary(
        r: &sqlx::postgres::PgRow,
    ) -> Result<(SkillVersionSummary, Uuid), ThreadsError> {
        let by: Uuid = r.try_get("created_by").map_err(unavailable)?;
        Ok((
            SkillVersionSummary {
                version: r.try_get("version").map_err(unavailable)?,
                description: r.try_get("description").map_err(unavailable)?,
                digest: r.try_get("digest").map_err(unavailable)?,
                change_note: r.try_get("change_note").map_err(unavailable)?,
                size_bytes: i64::from(r.try_get::<i32, _>("size_bytes").map_err(unavailable)?),
                file_count: r.try_get("file_count").map_err(unavailable)?,
                created_at: r.try_get("created_at").map_err(unavailable)?,
                created_by: String::new(),
            },
            by,
        ))
    }

    async fn version_row(
        &self,
        tx: &mut Tx,
        id: Uuid,
        version: i32,
    ) -> Result<SkillVersionSummary, ThreadsError> {
        let row = sqlx::query(
            "SELECT version, description, digest, change_note, size_bytes, file_count,
                    created_at, created_by
             FROM threads.skill_version WHERE skill_id = $1 AND version = $2",
        )
        .bind(id)
        .bind(version)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(ThreadsError::NotFound)?;
        let (mut summary, by) = Self::version_summary(&row)?;
        summary.created_by = self
            .person_names(&[by])
            .await
            .remove(&by)
            .unwrap_or_default();
        Ok(summary)
    }

    /// The skill as it is at content version `version`.
    async fn skill_at(
        &self,
        tx: &mut Tx,
        head: &Head,
        version: i32,
    ) -> Result<Skill, ThreadsError> {
        let v = self.version_row(tx, head.id, version).await?;
        let files = Self::version_files(tx, head.id, version).await?;
        Ok(Skill {
            id: SkillId::from_uuid(head.id),
            name: head.name.clone(),
            description: v.description,
            version: head.version,
            content_version: version,
            latest_version: head.latest_version,
            digest: v.digest,
            change_note: v.change_note,
            files,
            updated_at: v.created_at,
            updated_by: v.created_by,
            deleted_at: head.deleted_at,
        })
    }

    async fn emit_skill(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        kind: &str,
        change: &Change<'_>,
    ) -> Result<(), Failure> {
        let Change {
            id,
            name,
            version,
            entity,
        } = *change;
        let subject = Subject {
            reference: skill_ref(id)?,
            id,
            version: Some(entity),
        };
        let payload = SkillEventV1 {
            id,
            name: name.to_owned(),
            version,
            actor: cx.principal().user_id.as_uuid(),
        };
        let draft =
            EventDraft::new(kind, subject, &payload, AclSnapshot::org()).map_err(unavailable)?;
        self.deps.events.emit(tx, draft).await?;
        audit::record(
            tx,
            AuditDraft::new(AuditCategory::Security, kind, AuditOutcome::Success)
                .subject(skill_ref(id)?, id)
                .details(json!({"skill": name, "version": version})),
        )
        .await?;
        Ok(())
    }

    async fn insert_version(
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        version: i32,
        checked: &Checked,
        note: &str,
    ) -> Result<(), Failure> {
        let size = i32::try_from(checked.size).map_err(unavailable)?;
        let count = i32::try_from(checked.files.len()).map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO threads.skill_version
                 (skill_id, version, description, digest, change_note, size_bytes, file_count,
                  created_at, created_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(id)
        .bind(version)
        .bind(&checked.description)
        .bind(&checked.digest)
        .bind(note)
        .bind(size)
        .bind(count)
        .bind(cx.now())
        .bind(cx.principal().user_id.as_uuid())
        .execute(&mut **tx)
        .await?;
        for f in &checked.files {
            sqlx::query(
                "INSERT INTO threads.skill_file (skill_id, version, path, content, executable)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(version)
            .bind(&f.path)
            .bind(&f.content)
            .bind(f.executable)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    async fn create_skill_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: CreateSkill,
    ) -> Result<Skill, Failure> {
        let name = input.name.trim().to_owned();
        if builtin_skills::is_reserved(&self.deps.company_modules, &name) {
            return Err(invalid("/name", "That name belongs to a built-in skill.").into());
        }
        let checked = skills_format::check(&name, &input.files)?;
        let note = clean_note(input.change_note.as_deref())?;
        let id = Uuid::now_v7();
        let user = cx.principal().user_id.as_uuid();
        let inserted = sqlx::query(
            "INSERT INTO threads.skill
                 (id, name, description, created_at, created_by, updated_at, updated_by)
             VALUES ($1, $2, $3, $4, $5, $4, $5)",
        )
        .bind(id)
        .bind(&name)
        .bind(&checked.description)
        .bind(cx.now())
        .bind(user)
        .execute(&mut **tx)
        .await;
        match inserted {
            Ok(_) => {}
            Err(e) if db_code(&e).as_deref() == Some("23505") => {
                return Err(ThreadsError::SkillNameTaken.into());
            }
            Err(e) => return Err(e.into()),
        }
        Self::insert_version(tx, cx, id, 1, &checked, &note).await?;
        let head = Self::skill_head(tx, id).await?;
        self.emit_skill(
            tx,
            cx,
            "threads.skill.created",
            &Change {
                id,
                name: &name,
                version: 1,
                entity: head.version,
            },
        )
        .await?;
        Ok(self.skill_at(tx, &head, 1).await?)
    }

    /// Saves `files` as the next version of a live skill, locking the row first.
    async fn save_next(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        save: &Save<'_>,
    ) -> Result<Skill, Failure> {
        let Save {
            files,
            note,
            expected,
            pointer,
        } = *save;
        let row = sqlx::query(head_sql!("WHERE id = $1 FOR UPDATE"))
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ThreadsError::NotFound)?;
        let head = Head::read(&row)?;
        if head.deleted_at.is_some() {
            return Err(ThreadsError::Conflict("The skill was deleted.".into()).into());
        }
        if expected.is_some_and(|e| e != head.version) {
            return Err(ThreadsError::VersionConflict {
                current: head.version,
            }
            .into());
        }
        let checked = skills_format::check(&head.name, files)?;
        let latest: String = sqlx::query_scalar(
            "SELECT digest FROM threads.skill_version WHERE skill_id = $1 AND version = $2",
        )
        .bind(id)
        .bind(head.latest_version)
        .fetch_one(&mut **tx)
        .await?;
        if latest == checked.digest {
            return Err(invalid(pointer, "Nothing changed from the latest version.").into());
        }
        let version = head
            .latest_version
            .checked_add(1)
            .ok_or_else(|| unavailable("version"))?;
        let next = head.version.next().ok_or_else(|| unavailable("version"))?;
        Self::insert_version(tx, cx, id, version, &checked, note).await?;
        sqlx::query(
            "UPDATE threads.skill SET description = $2, latest_version = $3, version = $4,
                    updated_at = $5, updated_by = $6 WHERE id = $1",
        )
        .bind(id)
        .bind(&checked.description)
        .bind(version)
        .bind(next)
        .bind(cx.now())
        .bind(cx.principal().user_id.as_uuid())
        .execute(&mut **tx)
        .await?;
        self.emit_skill(
            tx,
            cx,
            "threads.skill.updated",
            &Change {
                id,
                name: &head.name,
                version,
                entity: next,
            },
        )
        .await?;
        let head = Self::skill_head(tx, id).await?;
        Ok(self.skill_at(tx, &head, version).await?)
    }

    async fn restore_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        version: i32,
        expected: Option<Version>,
    ) -> Result<Skill, Failure> {
        let files = Self::version_files(tx, id, version).await?;
        if files.is_empty() {
            return Err(ThreadsError::NotFound.into());
        }
        let note = format!("Restored from v{version}");
        let save = Save {
            files: &files,
            note: &note,
            expected,
            pointer: "/version",
        };
        self.save_next(tx, cx, id, &save).await
    }

    async fn delete_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), Failure> {
        let row = sqlx::query(head_sql!("WHERE id = $1 FOR UPDATE"))
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ThreadsError::NotFound)?;
        let head = Head::read(&row)?;
        if head.deleted_at.is_some() {
            return Err(ThreadsError::NotFound.into());
        }
        if expected.is_some_and(|e| e != head.version) {
            return Err(ThreadsError::VersionConflict {
                current: head.version,
            }
            .into());
        }
        let next = head.version.next().ok_or_else(|| unavailable("version"))?;
        sqlx::query(
            "UPDATE threads.skill SET deleted_at = $2, version = $3, updated_at = $2,
                    updated_by = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(cx.now())
        .bind(next)
        .bind(cx.principal().user_id.as_uuid())
        .execute(&mut **tx)
        .await?;
        self.emit_skill(
            tx,
            cx,
            "threads.skill.deleted",
            &Change {
                id,
                name: &head.name,
                version: head.latest_version,
                entity: next,
            },
        )
        .await
    }
}

#[async_trait]
impl SkillsService for Service {
    async fn list(&self, cx: &Ctx, deleted: bool) -> Result<Vec<SkillSummary>, ThreadsError> {
        self.skill_reader(cx)?;
        if deleted && !Self::is_admin(cx) {
            return Err(ThreadsError::Forbidden);
        }
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(head_sql!(
            "WHERE $1 OR deleted_at IS NULL ORDER BY lower(name), deleted_at NULLS FIRST, id"
        ))
        .bind(deleted)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let heads: Vec<Head> = rows.iter().map(Head::read).collect::<Result<_, _>>()?;
        let ids: Vec<Uuid> = heads.iter().map(|h| h.updated_by).collect();
        let names = self.person_names(&ids).await;
        let mut out = builtin_skills::summaries(&self.deps.company_modules);
        out.extend(heads.into_iter().map(|h| SkillSummary {
            id: Some(SkillId::from_uuid(h.id)),
            name: h.name,
            description: h.description,
            source: SkillSource::Library,
            origin: None,
            latest_version: Some(h.latest_version),
            version: Some(h.version),
            updated_at: Some(h.updated_at),
            updated_by: names.get(&h.updated_by).cloned(),
            deleted_at: h.deleted_at,
        }));
        out.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.deleted_at.is_some().cmp(&b.deleted_at.is_some()))
        });
        Ok(out)
    }

    async fn get(&self, cx: &Ctx, id: SkillId) -> Result<Skill, ThreadsError> {
        self.skill_reader(cx)?;
        let mut tx = self.begin(cx).await?;
        let head = Self::visible_head(&mut tx, cx, id.as_uuid()).await?;
        self.skill_at(&mut tx, &head, head.latest_version).await
    }

    async fn create(&self, cx: &Ctx, input: CreateSkill) -> Result<Skill, ThreadsError> {
        self.skill_admin(cx)?;
        in_tx!(self, cx, [input], |s, tx, c| s
            .create_skill_in(tx, &c, input)
            .await)
    }

    async fn import(&self, cx: &Ctx, input: ImportSkill) -> Result<Skill, ThreadsError> {
        self.skill_admin(cx)?;
        let ptr = "/zip_base64";
        if input.zip_base64.len() > skills_format::MAX_ZIP / 3 * 4 + 8 {
            return Err(invalid(ptr, "The zip has at most 512 KiB."));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(input.zip_base64.trim())
            .map_err(|_| invalid(ptr, "Send the zip as standard base64."))?;
        let files = skills_format::read_zip(&bytes)?;
        let name = match input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            Some(n) => n.to_owned(),
            None => {
                let md = files.iter().find(|f| f.path == "SKILL.md").ok_or_else(|| {
                    invalid(
                        ptr,
                        "The zip needs a SKILL.md at its top (or in one folder).",
                    )
                })?;
                skills_format::parse_frontmatter(&md.content)
                    .map_err(|m| invalid(ptr, &m))?
                    .name
            }
        };
        let input = CreateSkill {
            name,
            files,
            change_note: Some("Imported from a zip".to_owned()),
        };
        in_tx!(self, cx, [input], |s, tx, c| s
            .create_skill_in(tx, &c, input)
            .await)
    }

    async fn update(
        &self,
        cx: &Ctx,
        id: SkillId,
        input: UpdateSkill,
        expected: Option<Version>,
    ) -> Result<Skill, ThreadsError> {
        self.skill_admin(cx)?;
        let note = clean_note(input.change_note.as_deref())?;
        let files = input.files;
        in_tx!(self, cx, [files, note, expected], |s, tx, c| s
            .save_next(
                tx,
                &c,
                id.as_uuid(),
                &Save {
                    files: &files,
                    note: &note,
                    expected,
                    pointer: "/files"
                }
            )
            .await)
    }

    async fn delete(
        &self,
        cx: &Ctx,
        id: SkillId,
        expected: Option<Version>,
    ) -> Result<(), ThreadsError> {
        self.skill_admin(cx)?;
        in_tx!(self, cx, [expected], |s, tx, c| s
            .delete_in(tx, &c, id.as_uuid(), expected)
            .await)
    }

    async fn versions(
        &self,
        cx: &Ctx,
        id: SkillId,
    ) -> Result<Vec<SkillVersionSummary>, ThreadsError> {
        self.skill_reader(cx)?;
        let mut tx = self.begin(cx).await?;
        Self::visible_head(&mut tx, cx, id.as_uuid()).await?;
        let rows = sqlx::query(
            "SELECT version, description, digest, change_note, size_bytes, file_count,
                    created_at, created_by
             FROM threads.skill_version WHERE skill_id = $1 ORDER BY version DESC",
        )
        .bind(id.as_uuid())
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut parsed = rows
            .iter()
            .map(Self::version_summary)
            .collect::<Result<Vec<_>, _>>()?;
        let ids: Vec<Uuid> = parsed.iter().map(|(_, by)| *by).collect();
        let names = self.person_names(&ids).await;
        for (summary, by) in &mut parsed {
            summary.created_by = names.get(by).cloned().unwrap_or_default();
        }
        Ok(parsed.into_iter().map(|(s, _)| s).collect())
    }

    async fn version(
        &self,
        cx: &Ctx,
        id: SkillId,
        version: i32,
    ) -> Result<SkillVersion, ThreadsError> {
        self.skill_reader(cx)?;
        let mut tx = self.begin(cx).await?;
        Self::visible_head(&mut tx, cx, id.as_uuid()).await?;
        let summary = self.version_row(&mut tx, id.as_uuid(), version).await?;
        let files = Self::version_files(&mut tx, id.as_uuid(), version).await?;
        Ok(SkillVersion { summary, files })
    }

    async fn restore_version(
        &self,
        cx: &Ctx,
        id: SkillId,
        version: i32,
        expected: Option<Version>,
    ) -> Result<Skill, ThreadsError> {
        self.skill_admin(cx)?;
        in_tx!(self, cx, [expected], |s, tx, c| s
            .restore_in(tx, &c, id.as_uuid(), version, expected)
            .await)
    }
}
