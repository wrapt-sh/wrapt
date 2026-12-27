//! "Continue on another runner" (OV4e plan D7): a thread that waits for its runner is moved to
//! another one while nothing is pinned, and continued in a new thread from its work branch once
//! it is. Only the owner, never silently, never an agent (ADR-0057).

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{
    Ctx, Version,
    principal::Role,
    refs::{Prefix, Ref},
};
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_graph::{EntityState, LinkDirection, LinksQuery, ResolveState};
use wrapt_threads_api::{
    ContinueOnRunner, ContinueOnRunnerResult, ContinueOutcome, CreateThread, FieldChange,
    QueueReason, ThreadStatus, ThreadsError,
};

use super::transition::Extra;
use super::{Failure, Service, invalid, unavailable};
use crate::chat::{self, Appended};
use crate::repo::{self, ThreadRow};

/// The longest context note (`add_context`).
const NOTE_LIMIT: usize = 1000;

/// `text` on one line, cut to `max` characters with an ellipsis.
fn shorten(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// What the core knows of the old thread, for the summary note.
pub(crate) struct SummaryInput<'a> {
    pub(crate) title: &'a str,
    pub(crate) goal: &'a str,
    pub(crate) result: Option<&'a str>,
    pub(crate) failure: Option<String>,
    pub(crate) branch: Option<&'a str>,
    pub(crate) pull_requests: &'a [String],
    pub(crate) last_reply: Option<&'a str>,
}

/// The summary note of the continued thread: title, goal, result or failure, branch, pull
/// requests and the last agent reply, at most [`NOTE_LIMIT`] characters.
pub(crate) fn summary(input: &SummaryInput<'_>) -> String {
    let mut text = format!("Title: {}", shorten(input.title, 100));
    if !input.goal.trim().is_empty() {
        text.push_str(&format!("\nGoal: {}", shorten(input.goal, 250)));
    }
    if let Some(result) = input.result.filter(|r| !r.trim().is_empty()) {
        text.push_str(&format!("\nResult: {}", shorten(result, 150)));
    }
    if let Some(failure) = &input.failure {
        text.push_str(&format!("\nFailed: {}", shorten(failure, 150)));
    }
    if let Some(branch) = input.branch {
        text.push_str(&format!("\nBranch: {branch}"));
    }
    if !input.pull_requests.is_empty() {
        text.push_str(&format!(
            "\nPull requests: {}",
            shorten(&input.pull_requests.join(", "), 120)
        ));
    }
    if let Some(reply) = input.last_reply.filter(|r| !r.trim().is_empty()) {
        let used = text.chars().count() + "\nLast reply: ".len();
        let room = NOTE_LIMIT.saturating_sub(used);
        if room >= 20 {
            text.push_str(&format!("\nLast reply: {}", shorten(reply, room)));
        }
    }
    text.chars().take(NOTE_LIMIT).collect()
}

fn is_runner_reason(reason: QueueReason) -> bool {
    matches!(
        reason,
        QueueReason::RunnerBusy
            | QueueReason::RunnerOffline
            | QueueReason::RunnerNotAllowed
            | QueueReason::RunnerUnavailable
            | QueueReason::LocalModelElsewhere
    )
}

impl Service {
    pub(crate) async fn continue_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: ContinueOnRunner,
        expected: Option<Version>,
    ) -> Result<(ContinueOnRunnerResult, Vec<Appended>), Failure> {
        if super::is_agent(cx) {
            return Err(ThreadsError::Forbidden.into());
        }
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, expected)?;
        if !caps.owner() {
            return Err(ThreadsError::Forbidden.into());
        }
        super::not_a_loop_run(&row)?;
        let waiting = if row.status == ThreadStatus::Queued {
            crate::admission::queue_reason(tx, &self.deps, &row).await?
        } else {
            None
        };
        let Some((reason, Some(waits_for))) = waiting.filter(|(r, _)| is_runner_reason(*r)) else {
            return Err(ThreadsError::NotWaitingForRunner.into());
        };
        let picked = self
            .pick_runner(tx, cx, &waits_for.name, &input.runner)
            .await?;
        // A local model stays on this computer (OS5d-1 D4).
        if crate::pool::is_local_model(row.agent, &row.model)
            && super::catalog::place_of_runner(tx, &picked).await? != super::catalog::Place::Host
        {
            return Err(invalid("/runner", crate::pool::LOCAL_MODEL_ELSEWHERE).into());
        }
        let pinned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.sandbox WHERE thread_id = $1)",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await?;
        let _ = reason;
        let by = self.owner_display_name(row.owner_id).await;
        if pinned {
            self.continue_pinned(tx, cx, &row, &picked, &by).await
        } else {
            self.move_thread(tx, cx, &mut row, &waits_for.name, &picked, &by)
                .await
        }
    }

    /// The picked runner when it is open, permitted for the person and not the waited-for one.
    async fn pick_runner(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        waits_for: &str,
        name: &str,
    ) -> Result<String, Failure> {
        let owner = cx.principal().user_id.as_uuid();
        let profile = crate::runner::repo::get(tx, name, false).await?;
        let Some(p) = profile else {
            return Err(invalid("/runner", "That runner is not available.").into());
        };
        if p.retired_at.is_some() {
            return Err(ThreadsError::RunnerRetired.into());
        }
        if !p.enabled {
            return Err(invalid("/runner", "That runner is not available.").into());
        }
        if !p
            .allowed_for
            .permits(owner, cx.principal().role == Role::Admin)
        {
            return Err(invalid("/runner", "You may not use that runner.").into());
        }
        if !p.open() {
            return Err(invalid(
                "/runner",
                &format!("{} is draining and takes no new threads.", p.name),
            )
            .into());
        }
        if p.name == waits_for {
            return Err(invalid(
                "/runner",
                &format!(
                    "The thread already waits for {}. Pick another runner.",
                    p.name
                ),
            )
            .into());
        }
        Ok(p.name)
    }

    async fn owner_display_name(&self, id: Uuid) -> String {
        match self
            .deps
            .identity
            .user(wrapt_core::id::UserId::from_uuid(id))
            .await
        {
            Ok(Some(u)) => u.display_name,
            _ => "Unknown".to_owned(),
        }
    }

    /// The thread has no sandbox: the runner it asks for changes, nothing else.
    async fn move_thread(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        from: &str,
        to: &str,
        by: &str,
    ) -> Result<(ContinueOnRunnerResult, Vec<Appended>), Failure> {
        sqlx::query("UPDATE threads.thread SET requested_runner = $2 WHERE id = $1")
            .bind(row.id)
            .bind(to)
            .execute(&mut **tx)
            .await?;
        repo::save(tx, cx, row).await?;
        self.graph_update(tx, row).await?;
        let mut changes = std::collections::BTreeMap::new();
        changes.insert(
            "runner".to_owned(),
            FieldChange {
                from: json!(from),
                to: json!(to),
            },
        );
        self.emit_updated(tx, row, changes).await?;
        audit::record(
            tx,
            AuditDraft::new(
                AuditCategory::Security,
                "threads.thread_runner_moved",
                AuditOutcome::Success,
            )
            .subject(row.key().parse().map_err(unavailable)?, row.id)
            .details(json!({"thread": row.key(), "from": from, "to": to})),
        )
        .await?;
        let note = chat::append_system(
            tx,
            row.id,
            row.number,
            0,
            cx.now(),
            "runner.moved",
            &format!("Moved from {from} to {to} by {by}. It had not started."),
        )
        .await?;
        let extra = Extra {
            reason: "admitted",
            ..Extra::default()
        };
        self.admit_or_queue(tx, cx, row, &extra).await?;
        let detail = self.detail(tx, cx, row).await?;
        Ok((
            ContinueOnRunnerResult {
                outcome: ContinueOutcome::Moved,
                thread: detail.summary,
            },
            vec![note],
        ))
    }

    /// The thread is pinned: a new thread on the picked runner, from the old one's work branch.
    async fn continue_pinned(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        old: &ThreadRow,
        to: &str,
        by: &str,
    ) -> Result<(ContinueOnRunnerResult, Vec<Appended>), Failure> {
        let principal = cx.principal();
        let old_key = old.key();
        // The task, as the owner reads it (the oldest `works_on` link).
        let works_on = self
            .deps
            .graph
            .links(
                tx,
                principal,
                old.id,
                &LinksQuery {
                    direction: LinkDirection::Out,
                    kind: Some("works_on".to_owned()),
                    prefix: Some(Prefix::new("T")),
                    limit: LinksQuery::MAX_LIMIT,
                    ..LinksQuery::default()
                },
            )
            .await?;
        let task_item = works_on
            .items
            .last()
            .filter(|i| matches!(i.other.state, EntityState::Active));
        let task = task_item.map(|i| i.other.canonical_ref.to_string());
        let task_id = task_item.map(|i| i.other.id);
        // The other context refs that are still readable, with their notes.
        let rows = sqlx::query(
            "SELECT ref, entity_id, note FROM threads.context_ref
             WHERE thread_id = $1 AND removed_at IS NULL ORDER BY added_at, ref",
        )
        .bind(old.id)
        .fetch_all(&mut **tx)
        .await?;
        let parsed: Vec<Ref> = rows
            .iter()
            .map(|r| {
                r.try_get::<String, _>("ref")?
                    .parse::<Ref>()
                    .map_err(|_| sqlx::Error::Decode("ref".into()))
            })
            .collect::<Result<_, sqlx::Error>>()?;
        let resolved = self.deps.graph.resolve(tx, principal, &parsed).await?;
        let mut context = Vec::new();
        let mut notes: Vec<(Uuid, String)> = Vec::new();
        for (r, res) in rows.iter().zip(resolved) {
            let entity: Uuid = r.try_get("entity_id")?;
            if task_id == Some(entity)
                || !matches!(res.state, ResolveState::Active | ResolveState::Archived)
            {
                continue;
            }
            context.push(r.try_get::<String, _>("ref")?);
            let note: String = r.try_get("note")?;
            if !note.trim().is_empty() {
                notes.push((entity, note));
            }
        }
        context.push(old_key.clone());
        // The skills that are still in the library, in order.
        let skill_names: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM threads.thread_skill WHERE thread_id = $1 ORDER BY position",
        )
        .bind(old.id)
        .fetch_all(&mut **tx)
        .await?;
        let (live, _) = super::skillset::partition_live(tx, &skill_names).await?;
        let builtins: bool =
            sqlx::query_scalar("SELECT skills_builtins FROM threads.thread WHERE id = $1")
                .bind(old.id)
                .fetch_one(&mut **tx)
                .await?;
        // The work branch, the same in every repository.
        let branch: Option<String> = sqlx::query_scalar(
            "SELECT branch FROM threads.thread_repo WHERE thread_id = $1 ORDER BY repo LIMIT 1",
        )
        .bind(old.id)
        .fetch_optional(&mut **tx)
        .await?;
        let create = CreateThread {
            goal: Some(old.goal.clone()).filter(|g| !g.trim().is_empty()),
            title: Some(old.title.clone()),
            task,
            agent: Some(old.agent),
            model: Some(old.model.clone()),
            autonomy: Some(old.autonomy),
            size: Some(old.size),
            image_channel: Some(old.image_channel),
            project: old.platform_project_id.map(|p| p.to_string()),
            branch: branch.clone(),
            context,
            private: old.private,
            skills: Some(live.into_iter().map(|s| s.name).collect()),
            include_builtins: Some(builtins),
            runner: Some(to.to_owned()),
            ..CreateThread::default()
        };
        let new = self.create_in(tx, cx, create).await?;
        let new_key = new.summary.key.clone();
        // The old notes carry over; the old thread's own ref carries the summary.
        for (entity, note) in notes {
            sqlx::query(
                "UPDATE threads.context_ref SET note = $3
                 WHERE thread_id = $1 AND entity_id = $2 AND note = '' AND removed_at IS NULL",
            )
            .bind(new.summary.id.as_uuid())
            .bind(entity)
            .bind(note)
            .execute(&mut **tx)
            .await?;
        }
        let prs: Vec<String> = crate::view::pr_links(tx, old.id)
            .await?
            .into_iter()
            .map(|p| format!("{}#{}", p.repo, p.number))
            .collect();
        let last_reply: Option<String> = sqlx::query_scalar(
            "SELECT payload ->> 'text' FROM threads.event
             WHERE thread_id = $1 AND kind = 'message.agent' AND parent IS NULL AND payload ->> 'text' <> ''
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(old.id)
        .fetch_optional(&mut **tx)
        .await?;
        let failure = old.failure_class.map(|class| match &old.failure_detail {
            Some(detail) => format!("{}: {detail}", class.as_str()),
            None => class.as_str().to_owned(),
        });
        let text = summary(&SummaryInput {
            title: &old.title,
            goal: &old.goal,
            result: old.result.as_deref(),
            failure,
            branch: branch.as_deref(),
            pull_requests: &prs,
            last_reply: last_reply.as_deref(),
        });
        sqlx::query(
            "UPDATE threads.context_ref SET note = $3
             WHERE thread_id = $1 AND entity_id = $2 AND removed_at IS NULL",
        )
        .bind(new.summary.id.as_uuid())
        .bind(old.id)
        .bind(text)
        .execute(&mut **tx)
        .await?;
        audit::record(
            tx,
            AuditDraft::new(
                AuditCategory::Security,
                "threads.thread_continued",
                AuditOutcome::Success,
            )
            .subject(old_key.parse().map_err(unavailable)?, old.id)
            .details(json!({"from": old_key, "to": new_key, "runner": to})),
        )
        .await?;
        let now = cx.now();
        let old_gen = self.generation(tx, old.id).await?;
        let on_old = chat::append_system(
            tx,
            old.id,
            old.number,
            old_gen,
            now,
            "runner.continued",
            &format!("Continued as {new_key} on {to} by {by}."),
        )
        .await?;
        let from_branch = branch.map_or_else(String::new, |b| {
            format!(", from branch `{b}` where it was pushed, else from the base branch")
        });
        let new_row =
            repo::read_system(tx, repo::Which::Id(new.summary.id.as_uuid()), false).await?;
        let new_gen = self.generation(tx, new_row.id).await?;
        let on_new = chat::append_system(
            tx,
            new_row.id,
            new_row.number,
            new_gen,
            now,
            "runner.continued_from",
            &format!("Continued from {old_key} on {to} by {by}{from_branch}."),
        )
        .await?;
        Ok((
            ContinueOnRunnerResult {
                outcome: ContinueOutcome::Continued,
                thread: new.summary,
            },
            vec![on_old, on_new],
        ))
    }

    async fn generation(&self, tx: &mut Tx, thread: Uuid) -> Result<i64, Failure> {
        Ok(
            sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                .bind(thread)
                .fetch_optional(&mut **tx)
                .await?
                .unwrap_or(0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_never_exceeds_the_note_limit() {
        let long = "word ".repeat(2000);
        let prs: Vec<String> = (1..60).map(|n| format!("acme/app#{n}")).collect();
        let text = summary(&SummaryInput {
            title: &long,
            goal: &long,
            result: Some(&long),
            failure: Some(long.clone()),
            branch: Some(&"b".repeat(255)),
            pull_requests: &prs,
            last_reply: Some(&long),
        });
        assert!(text.chars().count() <= NOTE_LIMIT);
        assert!(text.contains("Last reply: ") || text.chars().count() > 900);
    }
}
