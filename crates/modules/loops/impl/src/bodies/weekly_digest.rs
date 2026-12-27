//! *Weekly work digest* (PRD-05 §5.10, AG7 §5.4, D10, D15): once a week, a note that lists what
//! changed in Tasks and Notes.
//!
//! * `precondition`: something changed in the period, as the run's agent sees it; else the run
//!   ends `skipped`.
//! * `collect`: reads both modules as the run's agent (at most 200 rows each), keeps only items
//!   with `org` visibility and no data class (D15: the note is readable by the space, not by the
//!   owner alone), groups them, and keeps **keys only** in the run's working state.
//! * `write`: builds Markdown of `[[KEY]]` chips (the chips render the titles for each reader, so
//!   no title is copied), creates the note in the owner-chosen space through the run writer, and
//!   reports "N tasks, M notes".
//!
//! A refusal by Notes (a destination space whose agent policy is not `direct`, a missing space)
//! is recorded as a `failed` output and ends the run `failed` with class `executor_error`: the
//! digest's only job is its note, so a run that could not write it did not succeed (D6).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use wrapt_core::time::Timestamp;
use wrapt_loops_api::{ErrorClass, OutputState, RunMode};
use wrapt_notes_api::{CreateNote, NoteChange, NoteVisibility, NotesError, SpaceId};
use wrapt_tasks_api::{StatusCategory, TaskChange, TaskVisibility, TasksError};

use crate::engine::{BodyNext, RunBody, RunCx, RunError};
use crate::loop_steps;

/// The most rows of one section the note lists; the rest is counted.
const SECTION_LIMIT: usize = 50;
/// The most rows read from each module.
const READ_LIMIT: u32 = 200;
/// The default period.
const DEFAULT_PERIOD_DAYS: i64 = 7;

/// The weekly digest body. Register it with `Bodies::add`.
#[derive(Debug, Clone, Copy, Default)]
pub struct WeeklyDigest;

impl WeeklyDigest {
    /// A new body.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// The digest's inputs.
struct Params {
    space: SpaceId,
    parent: Option<String>,
    period_days: i64,
}

/// One list of keys in the note, with the count of the rows beyond the listing bound.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Section {
    heading: String,
    keys: Vec<String>,
    more: u32,
}

impl Section {
    fn new(heading: &str) -> Self {
        Self {
            heading: heading.to_owned(),
            ..Self::default()
        }
    }

    fn push(&mut self, key: String) {
        if self.keys.len() < SECTION_LIMIT {
            self.keys.push(key);
        } else {
            self.more += 1;
        }
    }

    fn total(&self) -> u32 {
        u32::try_from(self.keys.len()).unwrap_or(u32::MAX) + self.more
    }
}

/// What `collect` hands to `write`: keys and counts, no titles.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Collected {
    since: Timestamp,
    until: Timestamp,
    /// Done, in progress and new tasks, then new and updated notes.
    sections: Vec<Section>,
    /// Rows that changed but are not listed because they are restricted or carry a data class.
    restricted: u32,
    /// Whether Tasks was enabled when the digest was collected; without it the tasks sections
    /// are omitted (PL7-0).
    #[serde(default = "yes")]
    tasks_enabled: bool,
}

fn yes() -> bool {
    true
}

impl Collected {
    fn tasks(&self) -> u32 {
        self.sections[..3].iter().map(Section::total).sum()
    }

    fn notes(&self) -> u32 {
        self.sections[3..].iter().map(Section::total).sum()
    }
}

fn date(at: Timestamp) -> String {
    at.as_jiff()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .to_string()
}

fn params(cx: &RunCx<'_>) -> Result<Params, RunError> {
    let inputs = &cx.definition().inputs;
    let space = inputs
        .get("space")
        .and_then(|v| v.as_str())
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
        .map(SpaceId::from_uuid)
        .ok_or_else(|| RunError::InvalidDefinition("the `space` input is not a space id".into()))?;
    let parent = inputs
        .get("parent")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let period_days = inputs
        .get("period_days")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(DEFAULT_PERIOD_DAYS)
        .clamp(1, 90);
    Ok(Params {
        space,
        parent,
        period_days,
    })
}

fn since(cx: &RunCx<'_>, period_days: i64) -> Timestamp {
    let now = cx.now();
    Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(period_days * 86_400))
            .unwrap_or(now.as_jiff()),
    )
}

fn tasks_error(error: &TasksError) -> RunError {
    match error {
        TasksError::Disabled | TasksError::Unavailable => {
            RunError::transient(ErrorClass::ExecutorError, "Tasks is unavailable.")
        }
        TasksError::Forbidden | TasksError::NotFound => {
            RunError::PermissionRevoked("The owner can no longer read tasks.".to_owned())
        }
        _ => RunError::ExecutorError("Tasks refused the read.".to_owned()),
    }
}

fn notes_error(error: &NotesError) -> RunError {
    match error {
        NotesError::Disabled | NotesError::Unavailable | NotesError::RateLimited => {
            RunError::transient(ErrorClass::ExecutorError, "Notes is unavailable.")
        }
        NotesError::Forbidden | NotesError::NotFound | NotesError::NotForAgents => {
            RunError::PermissionRevoked("The owner can no longer read notes.".to_owned())
        }
        _ => RunError::ExecutorError("Notes refused the read.".to_owned()),
    }
}

/// Groups the changed rows. Only `org` rows without a data class are listed (D15).
fn group(
    since: Timestamp,
    until: Timestamp,
    tasks: &[TaskChange],
    notes: &[NoteChange],
) -> Collected {
    let mut done = Section::new("Tasks done");
    let mut doing = Section::new("Tasks in progress");
    let mut new_tasks = Section::new("New tasks");
    let mut new_notes = Section::new("New notes");
    let mut updated = Section::new("Updated notes");
    let mut restricted = 0_u32;
    for t in tasks {
        if t.visibility != TaskVisibility::Org || t.data_class.is_some() {
            restricted += 1;
            continue;
        }
        match t.status_category {
            StatusCategory::Completed if t.completed_at.is_some_and(|c| c >= since) => {
                done.push(t.key.clone());
            }
            StatusCategory::Started => doing.push(t.key.clone()),
            StatusCategory::Unstarted | StatusCategory::Backlog if t.created_at >= since => {
                new_tasks.push(t.key.clone());
            }
            _ => {}
        }
    }
    for n in notes {
        if n.visibility != NoteVisibility::Org || n.data_class.is_some() {
            restricted += 1;
        } else if n.created_at >= since {
            new_notes.push(n.key.clone());
        } else {
            updated.push(n.key.clone());
        }
    }
    Collected {
        since,
        until,
        sections: vec![done, doing, new_tasks, new_notes, updated],
        restricted,
        tasks_enabled: true,
    }
}

/// The note's Markdown: headings and `[[KEY]]` chips, no copied titles.
fn markdown(c: &Collected) -> String {
    let mut out = format!(
        "Changes in {} from {} to {}.\n",
        if c.tasks_enabled {
            "Tasks and Notes"
        } else {
            "Notes"
        },
        date(c.since),
        date(c.until)
    );
    let skip = if c.tasks_enabled { 0 } else { 3 };
    for section in c.sections.iter().skip(skip).filter(|s| s.total() > 0) {
        out.push_str(&format!(
            "\n## {} ({})\n\n",
            section.heading,
            section.total()
        ));
        for key in &section.keys {
            out.push_str(&format!("- [[{key}]]\n"));
        }
        if section.more > 0 {
            out.push_str(&format!("- and {} more\n", section.more));
        }
    }
    if c.restricted > 0 {
        out.push_str(&format!(
            "\n{} restricted items not listed.\n",
            c.restricted
        ));
    }
    out
}

#[async_trait]
impl RunBody for WeeklyDigest {
    const ID: &'static str = "weekly_digest";
    const KIND: &'static str = "loops.execute.weekly_digest";
    const STEPS: &'static [&'static str] = loop_steps!["collect", "write"];

    async fn precondition(&self, cx: &RunCx<'_>) -> Result<bool, RunError> {
        let p = params(cx)?;
        let from = since(cx, p.period_days);
        // The context is rebuilt before every service call (D3): a revocation or a freeze between
        // the two reads stops the second one.
        // Notes is the digest's required neighbour; Tasks is optional (PL7-0).
        let Some(notes_service) = cx.deps.notes.get() else {
            return Err(RunError::module_unavailable("notes", "Notes"));
        };
        if let Some(tasks_service) = cx.deps.tasks.get() {
            let agent = cx.agent_cx().await?;
            let tasks = tasks_service
                .changed_since(
                    &agent,
                    wrapt_tasks_api::ChangedSince {
                        since: from,
                        limit: 1,
                    },
                )
                .await
                .map_err(|e| tasks_error(&e))?;
            if !tasks.is_empty() {
                return Ok(true);
            }
        }
        let agent = cx.agent_cx().await?;
        let notes = notes_service
            .changed_since(
                &agent,
                wrapt_notes_api::ChangedSince {
                    since: from,
                    limit: 1,
                },
            )
            .await
            .map_err(|e| notes_error(&e))?;
        Ok(!notes.is_empty())
    }

    async fn step(&self, name: &str, cx: &mut RunCx<'_>) -> Result<BodyNext, RunError> {
        match name {
            "collect" => collect(cx).await,
            "write" => write(cx).await,
            other => Err(RunError::ExecutorError(format!("unknown step `{other}`"))),
        }
    }
}

async fn collect(cx: &mut RunCx<'_>) -> Result<BodyNext, RunError> {
    let p = params(cx)?;
    let until = cx.now();
    let from = since(cx, p.period_days);
    let Some(notes_service) = cx.deps.notes.get() else {
        return Err(RunError::module_unavailable("notes", "Notes"));
    };
    // Tasks is optional: without it the tasks sections are left out of the note.
    let tasks_service = cx.deps.tasks.get();
    let tasks = match &tasks_service {
        Some(service) => {
            let agent = cx.agent_cx().await?;
            service
                .changed_since(
                    &agent,
                    wrapt_tasks_api::ChangedSince {
                        since: from,
                        limit: READ_LIMIT,
                    },
                )
                .await
                .map_err(|e| tasks_error(&e))?
        }
        None => Vec::new(),
    };
    let agent = cx.agent_cx().await?;
    let notes = notes_service
        .changed_since(
            &agent,
            wrapt_notes_api::ChangedSince {
                since: from,
                limit: READ_LIMIT,
            },
        )
        .await
        .map_err(|e| notes_error(&e))?;
    let mut collected = group(from, until, &tasks, &notes);
    collected.tasks_enabled = tasks_service.is_some();
    cx.log(
        "digest",
        json!({
            "tasks_read": tasks.len(),
            "notes_read": notes.len(),
            "restricted": collected.restricted,
        }),
    )
    .await?;
    cx.set_scratch(serde_json::to_value(&collected).map_err(RunError::store)?)?;
    Ok(BodyNext::Goto("write"))
}

async fn write(cx: &mut RunCx<'_>) -> Result<BodyNext, RunError> {
    let p = params(cx)?;
    let collected: Collected = serde_json::from_value(cx.scratch().clone())
        .map_err(|_| RunError::ExecutorError("The digest has nothing collected.".to_owned()))?;
    let title = format!(
        "Weekly work digest, {} \u{2013} {}",
        date(collected.since),
        date(collected.until)
    );
    let note = CreateNote {
        space_id: p.space,
        parent: p.parent,
        title: Some(title),
        icon: None,
        markdown: Some(markdown(&collected)),
        attach_to: Vec::new(),
        after: None,
        before: None,
        project: None,
        idempotency_key: None,
    };
    let written = cx.writer().create_note("digest", note).await?;
    if written.state == OutputState::Failed {
        return Err(RunError::ExecutorError(
            written
                .reason
                .unwrap_or_else(|| "Notes refused the digest.".to_owned()),
        ));
    }
    let summary = format!("{} tasks, {} notes", collected.tasks(), collected.notes());
    let result = json!({
        "note": (cx.mode() == RunMode::Normal).then_some(written.target_ref),
        "tasks": collected.tasks(),
        "notes": collected.notes(),
        "restricted_not_listed": collected.restricted,
    });
    cx.writer().report(&summary, Some(&result)).await?;
    Ok(BodyNext::Done)
}
