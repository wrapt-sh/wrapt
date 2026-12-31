//! Tasks' C15 privacy handler and registry entry (ADR-0019, SV7 plan D3, D5, D6 and D11
//! "tasks").
//!
//! * **Own records**: in [`EraseMode::Delete`] the subject's subscriptions and MCP tool-request
//!   ledger rows are deleted; in `Pseudonymize` they stay (keyed by the user id).
//! * **Shared records**: tasks are kept in both modes; free text is redacted wherever the
//!   subject's identifiers occur (`title`, `description_md`, `description_history`,
//!   `source_excerpt`, `suggestion`, `source_meta`, `custom`) and the task's graph title is
//!   updated in the same transaction. Redaction bumps `version` and emits no event and no
//!   activity (an event diff would carry the old text again).
//! * **Code links** (WK3): `author_login` is nulled for the logins the `tasks.github` setting
//!   maps to the subject, then the mapping is forgotten **after** that transaction committed.
//! * **Legal holds**: held tasks are skipped by `erase` (reported `Retained`) and by `expire`.
//! * [`PrivacyHandler::expire`] runs the `tasks.trash` and `tasks.description_history` rules,
//!   which moved out of `tasks.housekeeping` so holds apply.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_db::Tx;
use wrapt_graph::{EntityAcl, EntityMetaPatch, GraphError};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};
use wrapt_tasks_api::TasksError;

use crate::github::privacy as links;
use crate::github::settings::GITHUB;
use crate::service::{Failure, Service};
use crate::{PREFIX, SCHEMA, TasksDeps};

/// The module name of the entry.
pub const MODULE: &str = "tasks";

const TASK: &str = "tasks.task";
const HISTORY: &str = "tasks.description_history";
const SUBSCRIPTION: &str = "tasks.subscription";
const FAVOURITE: &str = "tasks.favourite";
const CODE_LINK: &str = "tasks.code_link";
const TOOL_REQUEST: &str = "tasks.tool_request";

/// Rows rewritten per transaction.
const PAGE: i64 = 200;
/// `tasks.task.title` and the graph title hold at most this many characters.
const TITLE_CHARS: usize = 255;
/// `tasks.task.source_excerpt` holds at most this many characters.
const EXCERPT_CHARS: usize = 500;
/// `tasks.task.description_md` holds at most this many bytes.
const DESCRIPTION_BYTES: usize = 102_400;
/// `tasks.task.custom` holds at most this many bytes of JSON text.
const CUSTOM_BYTES: usize = 16_384;

/// The Tasks registry entry: every table of the `tasks` schema, the retention rules and the
/// handler.
#[must_use]
pub fn privacy_entry(handler: Arc<TasksPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Work,
            "Track work: tasks with their text (title, description, source excerpt, suggestion and custom fields), creator, assignee, relations and labels",
            LegalBasis::LegitimateInterest,
            &[
                TASK,
                "tasks.relation",
                "tasks.label",
                "tasks.task_label",
                // Which person or organization key a merge replaced in a task's ref field or
                // source (keys only, no names), kept 90 days; the person's erasure deletes the
                // rows that name their key.
                "tasks.merge_move",
            ],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Keep earlier versions of a task's description so an edit can be compared and undone",
            LegalBasis::LegitimateInterest,
            &[HISTORY],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Notify people who follow a task",
            LegalBasis::LegitimateInterest,
            &[SUBSCRIPTION],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Remember which tasks a person marked as favourites for their sidebar",
            LegalBasis::LegitimateInterest,
            &[FAVOURITE],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Link a task to the GitHub branches and pull requests that work on it: the pull request author's login, tied to a person by the `tasks.github` setting's `people` map",
            LegalBasis::LegitimateInterest,
            &[CODE_LINK],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Replay an agent's write tool call for 24 hours and remember which proposals were applied",
            LegalBasis::LegitimateInterest,
            &[TOOL_REQUEST, "tasks.apply_ledger"],
        ))
        .not_personal(&[
            "tasks.custom_field_def",
            "tasks.demo_record",
            // The watermark of the directory merge reconciler: a cursor and a timestamp.
            "tasks.directory_merged_state",
            "tasks.processed_event",
            "tasks.purge_fence",
            "tasks.task_type",
            "tasks.type_field",
        ])
        .rule(RetentionRule::new(
            "tasks.trash",
            Category::Work,
            "tasks in the trash, after they were deleted",
            Retention::Days(30),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            crate::MERGE_MOVE_RULE,
            Category::Work,
            "the fields a merge of two people or companies re-pointed in tasks, with their before values; the rows of a held task stay",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            "tasks.description_history",
            Category::Work,
            "earlier versions of task descriptions",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .rule(
            RetentionRule::new(
                TOOL_REQUEST,
                Category::Staff,
                "stored results of agent write tool calls",
                Retention::Hours(24),
                Enforcement::ModuleJob("tasks.housekeeping"),
            )
            .hold_exempt("a replay ledger, not evidence about any task"),
        )
        .handler(handler)
}

/// Tasks' side of the C15 operations.
#[derive(Clone)]
pub struct TasksPrivacy {
    service: Service,
}

impl std::fmt::Debug for TasksPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TasksPrivacy").finish_non_exhaustive()
    }
}

fn unavailable(_: impl std::fmt::Debug) -> PrivacyError {
    // The cause is logged where it happened; it can name row content, so it is not repeated.
    PrivacyError::Unavailable("the tasks store is unavailable".to_owned())
}

fn failure(e: Failure) -> PrivacyError {
    match e {
        Failure::Error(TasksError::Invalid(_)) => {
            PrivacyError::Invalid("tasks refused the operation".to_owned())
        }
        other => unavailable(other),
    }
}

fn link_failure(e: &links::LinkPrivacyError) -> PrivacyError {
    PrivacyError::Unavailable(e.to_string())
}

fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn retained() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

/// `text` cut to at most `max` characters.
fn cut_chars(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        text
    } else {
        text.chars().take(max).collect()
    }
}

/// `text` cut at a character boundary to at most `max` bytes.
fn cut_bytes(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// The subject's identifiers as redaction needles plus the `ILIKE` patterns that select
/// candidate rows.
struct Needles {
    redactor: Redactor,
    patterns: Vec<String>,
}

impl Needles {
    fn new(s: &SubjectIdentifiers) -> Result<Self, PrivacyError> {
        let redactor = Redactor::new(&s.normalized())?;
        let patterns = redactor.like_patterns();
        Ok(Self { redactor, patterns })
    }

    fn json(&self, value: &mut Option<Value>) -> bool {
        value
            .as_mut()
            .is_some_and(|value| self.redactor.redact_json(value))
    }

    fn text(&self, value: &mut Option<String>) -> bool {
        let Some(text) = value.as_deref() else {
            return false;
        };
        match self.redactor.redact(text) {
            Some(new) => {
                *value = Some(new);
                true
            }
            None => false,
        }
    }
}

#[derive(Default)]
struct Pass {
    redacted: u64,
    held: u64,
}

type TaskRow = (
    Uuid,
    String,
    String,
    Option<String>,
    Option<Value>,
    Option<Value>,
    Value,
);

/// The ACL an export row carries: the task's graph entity, with every data class a reader must
/// hold (`EntityAcl::classes`, ADR-0009 multi-class entities). An entity the graph no longer
/// knows is withheld from everyone.
fn acl_of(acls: &HashMap<Uuid, EntityAcl>, task: Uuid) -> RowAcl {
    match acls.get(&task) {
        Some(e) => RowAcl {
            visibility: match e.acl.visibility {
                Visibility::Org => RowVisibility::Org,
                Visibility::Restricted => RowVisibility::Restricted,
            },
            principals: e.acl.principals.clone(),
            data_classes: e.classes.iter().collect(),
            entity_id: Some(task),
        },
        None => RowAcl {
            visibility: RowVisibility::Restricted,
            principals: Vec::new(),
            data_classes: Vec::new(),
            entity_id: Some(task),
        },
    }
}

impl TasksPrivacy {
    /// A handler over Tasks' platform handles.
    #[must_use]
    pub fn new(deps: TasksDeps) -> Self {
        Self {
            service: Service::new(deps),
        }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        let mut tx = Tx::begin(&self.service.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        // Erasure and access run while a failed purge leaves the fence set.
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        Ok(tx)
    }

    /// The code-link logins of the subject: the setting's mapped ones united with the ones the
    /// subject connected through `github_user` (OB3).
    async fn logins(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<String>, PrivacyError> {
        let settings = self.service.deps.settings.get(&GITHUB);
        links::logins(
            &settings,
            self.service.deps.people.as_ref(),
            self.service.deps.github.as_ref(),
            &cx.ctx,
            s,
        )
        .await
        .map_err(|e| link_failure(&e))
    }

    async fn redact_tasks(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<TaskRow> = sqlx::query_as(
                "SELECT id, title, description_md, source_excerpt, suggestion, source_meta, custom \
                 FROM tasks.task \
                 WHERE id > $2 AND (title ILIKE ANY($1) OR description_md ILIKE ANY($1) \
                     OR source_excerpt ILIKE ANY($1) OR suggestion::text ILIKE ANY($1) \
                     OR source_meta::text ILIKE ANY($1) OR custom::text ILIKE ANY($1)) \
                 ORDER BY id LIMIT $3 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, title, description, excerpt, mut suggestion, mut meta, custom) in rows {
                let (mut title, mut description) = (Some(title), Some(description));
                let (mut excerpt, mut custom) = (excerpt, Some(custom));
                let changed = n.text(&mut title)
                    | n.text(&mut description)
                    | n.text(&mut excerpt)
                    | n.json(&mut suggestion)
                    | n.json(&mut meta)
                    | n.json(&mut custom);
                if !changed {
                    continue;
                }
                if cx.holds.is_held(id) {
                    pass.held += 1;
                    continue;
                }
                let title = cut_chars(title.unwrap_or_default(), TITLE_CHARS);
                let description = cut_bytes(description.unwrap_or_default(), DESCRIPTION_BYTES);
                let excerpt = excerpt.map(|e| cut_chars(e, EXCERPT_CHARS));
                let custom = custom.unwrap_or(Value::Null);
                if custom.to_string().len() > CUSTOM_BYTES {
                    return Err(PrivacyError::Invalid(
                        "a redacted custom field value no longer fits its limit".to_owned(),
                    ));
                }
                sqlx::query(
                    "UPDATE tasks.task SET title = $2, description_md = $3, source_excerpt = $4, \
                     suggestion = $5, source_meta = $6, custom = $7, version = version + 1 \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(&title)
                .bind(description)
                .bind(excerpt)
                .bind(suggestion)
                .bind(meta)
                .bind(custom)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                // The graph title mirrors the task's; an ACL-less patch emits no event.
                match self
                    .service
                    .deps
                    .graph
                    .update_entity(
                        &mut tx,
                        id,
                        EntityMetaPatch {
                            title: Some(title),
                            ..EntityMetaPatch::default()
                        },
                    )
                    .await
                {
                    Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                    Err(e) => return Err(unavailable(e)),
                }
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    async fn redact_history(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let (mut after, mut after_rev) = (Uuid::nil(), -1_i64);
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, i64, String)> = sqlx::query_as(
                "SELECT task_id, rev, markdown FROM tasks.description_history \
                 WHERE (task_id, rev) > ($2, $3) AND markdown ILIKE ANY($1) \
                 ORDER BY task_id, rev LIMIT $4 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(after_rev)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(&(last, last_rev, _)) = rows.last() else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (task, rev, markdown) in rows {
                let mut markdown = Some(markdown);
                if !n.text(&mut markdown) {
                    continue;
                }
                if cx.holds.is_held(task) {
                    pass.held += 1;
                    continue;
                }
                sqlx::query(
                    "UPDATE tasks.description_history SET markdown = $3 \
                     WHERE task_id = $1 AND rev = $2",
                )
                .bind(task)
                .bind(rev)
                .bind(cut_bytes(markdown.unwrap_or_default(), DESCRIPTION_BYTES))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            (after, after_rev) = (last, last_rev);
        }
    }
}

#[derive(sqlx::FromRow)]
struct ExportedTask {
    id: Uuid,
    number: i64,
    title: String,
    status: String,
    created_at: String,
    updated_at: String,
    deleted: bool,
    created: bool,
    assigned: bool,
    description_md: Option<String>,
}

#[async_trait]
impl PrivacyHandler for TasksPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let needles = Needles::new(s)?;
        let logins = self.logins(cx, s).await?;
        let mut tx = self.begin(cx).await?;
        let text_ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
        let c: (i64, i64, i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT \
             (SELECT count(*) FROM tasks.task WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM tasks.task WHERE assignee_id = ANY($1)), \
             (SELECT count(*) FROM tasks.subscription WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM tasks.tool_request WHERE right(actor_key, 36) = ANY($2)), \
             (SELECT count(*) FROM tasks.relation WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM tasks.label WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM tasks.task WHERE title ILIKE ANY($3) \
                 OR description_md ILIKE ANY($3) OR source_excerpt ILIKE ANY($3) \
                 OR suggestion::text ILIKE ANY($3) OR source_meta::text ILIKE ANY($3) \
                 OR custom::text ILIKE ANY($3)), \
             (SELECT count(*) FROM tasks.description_history WHERE markdown ILIKE ANY($3)), \
             (SELECT count(*) FROM tasks.task WHERE updated_by = ANY($1)), \
             (SELECT count(*) FROM tasks.favourite WHERE user_id = ANY($1))",
        )
        .bind(&s.user_ids)
        .bind(&text_ids)
        .bind(&needles.patterns)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let link_count = links::count(&mut tx, &logins)
            .await
            .map_err(|e| link_failure(&e))?;
        tx.rollback().await.map_err(unavailable)?;
        let mut out = Vec::new();
        for (store, relation, n) in [
            (TASK, "created_by", c.0),
            (TASK, "assignee", c.1),
            (TASK, "updated_by", c.8),
            (SUBSCRIPTION, "subscriber", c.2),
            (FAVOURITE, "owner", c.9),
            (TOOL_REQUEST, "actor", c.3),
            ("tasks.relation", "created_by", c.4),
            ("tasks.label", "created_by", c.5),
            (TASK, "text", c.6),
            (HISTORY, "text", c.7),
            (CODE_LINK, "author", link_count),
        ] {
            if n > 0 {
                out.push(Finding {
                    store: store.to_owned(),
                    relation: relation.to_owned(),
                    count: count(n),
                });
            }
        }
        Ok(out)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let logins = self.logins(cx, s).await?;
        let mut tx = self.begin(cx).await?;
        let tasks: Vec<ExportedTask> = sqlx::query_as(
            "SELECT id, number, title, status, created_at::text AS created_at, \
                 updated_at::text AS updated_at, deleted_at IS NOT NULL AS deleted, \
                 created_by = ANY($1) AS created, \
                 COALESCE(assignee_id = ANY($1), false) AS assigned, \
                 CASE WHEN created_by = ANY($1) THEN description_md END AS description_md \
             FROM tasks.task WHERE created_by = ANY($1) OR assignee_id = ANY($1) \
             ORDER BY created_at, id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let subscriptions: Vec<(Uuid, i64, String, String)> = sqlx::query_as(
            "SELECT t.id, t.number, s.reason, s.created_at::text \
                 FROM tasks.subscription s JOIN tasks.task t ON t.id = s.task_id \
                 WHERE s.user_id = ANY($1) ORDER BY s.created_at, t.number",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let favourites: Vec<(Uuid, i64, String)> = sqlx::query_as(
            "SELECT t.id, t.number, f.created_at::text \
                 FROM tasks.favourite f JOIN tasks.task t ON t.id = f.task_id \
                 WHERE f.user_id = ANY($1) ORDER BY f.created_at, t.number",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let code_links = links::export(&mut tx, &logins)
            .await
            .map_err(|e| link_failure(&e))?;
        let mut ids: Vec<Uuid> = tasks
            .iter()
            .map(|t| t.id)
            .chain(subscriptions.iter().map(|s| s.0))
            .chain(favourites.iter().map(|f| f.0))
            .chain(code_links.iter().map(|l| l.task_id))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let acls = self
            .service
            .deps
            .graph
            .entity_acl_any(&mut tx, &ids)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;

        let task_rows: Vec<ExportRow> = tasks
            .into_iter()
            .map(|t| {
                let mut data = json!({
                    "ref": format!("{PREFIX}-{}", t.number),
                    "title": t.title,
                    "status": t.status,
                    "created_at": t.created_at,
                    "updated_at": t.updated_at,
                    "in_trash": t.deleted,
                    "relation": match (t.created, t.assigned) {
                        (true, true) => "creator and assignee",
                        (true, false) => "creator",
                        _ => "assignee",
                    },
                });
                if let Some(text) = t.description_md {
                    data["description_md"] = Value::String(text);
                }
                ExportRow {
                    acl: Some(acl_of(&acls, t.id)),
                    data,
                }
            })
            .collect();
        let subscription_rows: Vec<ExportRow> = subscriptions
            .into_iter()
            .map(|(task, number, reason, at)| ExportRow {
                acl: Some(acl_of(&acls, task)),
                data: json!({"ref": format!("{PREFIX}-{number}"), "reason": reason, "created_at": at}),
            })
            .collect();
        let favourite_rows: Vec<ExportRow> = favourites
            .into_iter()
            .map(|(task, number, at)| ExportRow {
                acl: Some(acl_of(&acls, task)),
                data: json!({"ref": format!("{PREFIX}-{number}"), "created_at": at}),
            })
            .collect();
        let link_rows: Vec<ExportRow> = code_links
            .into_iter()
            .map(|l| ExportRow {
                acl: Some(acl_of(&acls, l.task_id)),
                data: l.data,
            })
            .collect();

        let mut bundle = ExportBundle::new(MODULE);
        for (store, rows) in [
            (TASK, task_rows),
            (SUBSCRIPTION, subscription_rows),
            (FAVOURITE, favourite_rows),
            (CODE_LINK, link_rows),
        ] {
            if !rows.is_empty() {
                bundle.sections.push(ExportSection {
                    store: store.to_owned(),
                    rows,
                });
            }
        }
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let needles = Needles::new(s)?;
        let mut report = EraseReport::new();

        if mode == EraseMode::Delete && !s.user_ids.is_empty() {
            let mut tx = self.begin(cx).await?;
            let text_ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
            let subscriptions =
                sqlx::query("DELETE FROM tasks.subscription WHERE user_id = ANY($1)")
                    .bind(&s.user_ids)
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?
                    .rows_affected();
            let favourites = sqlx::query("DELETE FROM tasks.favourite WHERE user_id = ANY($1)")
                .bind(&s.user_ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            let requests =
                sqlx::query("DELETE FROM tasks.tool_request WHERE right(actor_key, 36) = ANY($1)")
                    .bind(&text_ids)
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?
                    .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            report.add(SUBSCRIPTION, EraseAction::Deleted, subscriptions);
            report.add(FAVOURITE, EraseAction::Deleted, favourites);
            report.add(TOOL_REQUEST, EraseAction::Deleted, requests);
        }

        // The log of merges that replaced the subject's key in a task: it goes with the person.
        let person_refs = s.normalized().person_refs;
        if !person_refs.is_empty() {
            let mut tx = self.begin(cx).await?;
            let held: Vec<Uuid> = cx.holds.iter().collect();
            let logged = sqlx::query(
                "DELETE FROM tasks.merge_move WHERE task_id <> ALL($2) \
                 AND (before_value = ANY($1) OR after_value = ANY($1))",
            )
            .bind(&person_refs)
            .bind(&held)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            report.add("tasks.merge_move", EraseAction::Deleted, logged);
        }

        for (store, pass) in [
            (TASK, self.redact_tasks(cx, &needles).await?),
            (HISTORY, self.redact_history(cx, &needles).await?),
        ] {
            report.add(store, EraseAction::Redacted, pass.redacted);
            if pass.held > 0 {
                report.add(store, retained(), pass.held);
            }
        }

        // Code links: null the author, commit, and only then forget the mapping the retry needs.
        let logins = self.logins(cx, s).await?;
        if !logins.is_empty() {
            let mut tx = self.begin(cx).await?;
            let nulled = links::erase(&mut tx, &logins)
                .await
                .map_err(|e| link_failure(&e))?;
            tx.commit().await.map_err(unavailable)?;
            links::forget_people(&cx.ctx, &self.service.deps.settings, &logins)
                .await
                .map_err(|e| link_failure(&e))?;
            report.add(CODE_LINK, EraseAction::Redacted, nulled);
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        let mut report = ExpireReport::new();
        let result: Result<(), Failure> = async {
            if let Some(before) = cutoffs.cutoff("tasks.trash") {
                let purged = self
                    .service
                    .purge_trash(&cx.ctx, before, &cutoffs.holds)
                    .await?;
                report.add("tasks.trash", TASK, purged);
            }
            if let Some(before) = cutoffs.cutoff(crate::MERGE_MOVE_RULE) {
                let held: Vec<Uuid> = cutoffs.holds.iter().collect();
                let mut tx = Tx::begin(&self.service.deps.db, SCHEMA, &cx.ctx).await?;
                crate::fence::exempt(&mut tx).await?;
                let deleted = sqlx::query(
                    "DELETE FROM tasks.merge_move WHERE at < $1 AND task_id <> ALL($2)",
                )
                .bind(before)
                .bind(&held)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                tx.commit().await?;
                report.add(crate::MERGE_MOVE_RULE, "tasks.merge_move", deleted);
            }
            if let Some(before) = cutoffs.cutoff("tasks.description_history") {
                let pruned = self
                    .service
                    .prune_history(&cx.ctx, before, &cutoffs.holds)
                    .await?;
                report.add("tasks.description_history", HISTORY, pruned);
            }
            Ok(())
        }
        .await;
        match result {
            // Tasks is switched off: its maintenance pauses with it, as it always has.
            Err(Failure::Error(TasksError::Disabled)) => Ok(ExpireReport::new()),
            Err(other) => Err(failure(other)),
            Ok(()) => Ok(report),
        }
    }
}
