//! The `meetings.crm_match` job (CC3 plan D6): asks the CRM which companies and persons the
//! external participants of a meeting belong to, and stores the answer.
//!
//! The job reads the input generation, calls the CRM without a transaction open, and writes with
//! the generation still equal to the one it read. A newer generation means a
//! participant, the owner or a flag changed during the call: the result is discarded and the job
//! runs again shortly. A job lost between a change and its enqueue is found by the hourly sweep
//! (`crm_matched_gen < crm_input_gen`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{
    CreatePolicy, CrmError, CrmService, MatchFlags, MatchRequest, Matches, Participant,
};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_meetings_api::MeetingCategory;

use super::{Inputs, enqueue_match, guests, inputs};
use crate::SCHEMA;
use crate::deps::{DirectoryLinkError, MeetingsDeps};
use crate::failure::Failure;
use crate::meeting::{self, MeetingRow};
use crate::settings::ensure_enabled;

/// The match job kind.
pub const CRM_MATCH_KIND: &str = "meetings.crm_match";
/// The daily retry of disabled and failed matches.
pub const CRM_REMATCH_KIND: &str = "meetings.crm_rematch";
/// The hourly catch-up of unmatched input generations.
pub const CRM_SWEEP_KIND: &str = "meetings.crm_sweep";

/// How long a discarded run waits before it matches again.
const STALE_DELAY: Duration = Duration::from_secs(5);
/// How many meetings one rematch run handles at most.
const BATCH: i64 = 500;
/// Days back the daily run retries disabled and failed matches.
const RETRY_DAYS: i64 = 90;

#[derive(Deserialize)]
struct MatchArgs {
    meeting_id: Uuid,
}

struct Match(MeetingsDeps);

impl JobHandler for Match {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: MatchArgs = job.args()?;
            let cx = Ctx::system(CRM_MATCH_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.0, &cx, args.meeting_id) => result,
            }
        })
    }
}

/// `meetings.crm_match {meeting_id}`: unique per meeting while pending or running.
#[must_use]
pub fn crm_match_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CRM_MATCH_KIND,
            queue: "default",
            max_attempts: 8,
            timeout: Duration::from_secs(2 * 60),
            critical: false,
        },
        Arc::new(Match(deps)),
    )
}

/// What a match run ended with.
enum Done {
    /// The result was stored (or there was nothing to store).
    Stored,
    /// The inputs changed during the call: run again.
    Stale,
}

enum Stop {
    /// The CRM or the store is unavailable: retry with backoff.
    Retry,
    Failed(Failure),
}

impl<E: Into<Failure>> From<E> for Stop {
    fn from(e: E) -> Self {
        Self::Failed(e.into())
    }
}

async fn run(deps: &MeetingsDeps, cx: &Ctx, id: Uuid) -> Result<(), JobError> {
    match attempt(deps, cx, id).await {
        Ok(Done::Stored) => Ok(()),
        Ok(Done::Stale) => Err(JobError::snooze(STALE_DELAY)),
        Err(Stop::Retry) => Err(JobError::retryable("the CRM is unavailable")),
        Err(Stop::Failed(f)) => Err(f.job_error()),
    }
}

/// The result of asking the CRM.
enum Answer {
    /// Nothing to ask: no external participant.
    Empty,
    /// The CRM answered.
    Matched(Matches, HashMap<String, (String, String)>),
    /// The CRM could not answer and the Directory did: the known organizations and people only.
    /// The meeting stays `disabled`, so the daily re-match runs it through the CRM once the CRM is
    /// back (creation, suggestions and the relationship category catch up there).
    Linked(Matches, HashMap<String, (String, String)>),
    /// The CRM module is off.
    Disabled,
    /// The CRM refused for a reason retrying does not fix.
    Failed,
    /// The meeting has nobody to ask on behalf of.
    NoOwner,
}

/// A hook run once, right after the match job read a meeting (test builds with the `test-hooks`
/// feature only): it changes the meeting between the job's reads.
#[cfg(feature = "test-hooks")]
pub mod hooks {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    use futures_core::future::BoxFuture;
    use uuid::Uuid;

    type Hook = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

    static AFTER_MEETING_READ: LazyLock<Mutex<HashMap<Uuid, Hook>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    /// Runs `hook` once after the next match attempt for `meeting` read the meeting row.
    #[allow(clippy::unwrap_used)]
    pub fn after_meeting_read(
        meeting: Uuid,
        hook: impl FnOnce() -> BoxFuture<'static, ()> + Send + 'static,
    ) {
        AFTER_MEETING_READ
            .lock()
            .unwrap()
            .insert(meeting, Box::new(hook));
    }

    #[allow(clippy::unwrap_used)]
    pub(super) async fn run_after_meeting_read(meeting: Uuid) {
        let hook = AFTER_MEETING_READ.lock().unwrap().remove(&meeting);
        if let Some(hook) = hook {
            hook().await;
        }
    }
}

async fn attempt(deps: &MeetingsDeps, cx: &Ctx, id: Uuid) -> Result<Done, Stop> {
    // (a) The generation and the inputs, read in one transaction from one snapshot:
    // under READ COMMITTED a privacy or owner change between the meeting read and the generation
    // read would pair the old flags with the new generation, and the final check would accept
    // the stale match as current. The writers bump the generation in the transaction that
    // changes the inputs, so one snapshot never shows one without the other.
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let row: Option<MeetingRow> = sqlx::query_as("SELECT * FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(Done::Stored);
    };
    if row.merged_into.is_some() {
        tx.rollback().await?;
        return Ok(Done::Stored);
    }
    #[cfg(feature = "test-hooks")]
    hooks::run_after_meeting_read(id).await;
    let generation: i64 =
        sqlx::query_scalar("SELECT crm_input_gen FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let input = inputs(&mut tx, &row).await?;
    tx.rollback().await?;

    // (b) The CRM, with no transaction open.
    let answer = ask(deps, cx, &row, &input).await?;

    // (c) The result, for the generation that was read.
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let locked = meeting::load(&mut tx, id, true).await?;
    let now_gen: i64 =
        sqlx::query_scalar("SELECT crm_input_gen FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if now_gen != generation {
        tx.rollback().await?;
        return Ok(Done::Stale);
    }
    if locked.merged_into.is_some() {
        tx.rollback().await?;
        return Ok(Done::Stored);
    }
    let guests = matches!(answer, Answer::Matched(..) | Answer::Linked(..))
        .then(|| guests::of_meeting(&row, &input))
        .flatten();
    let mut late_link = false;
    match answer {
        // A private meeting keeps the companies it was matched to before it turned private: the
        // CRM skips matching it, and the feed shows the link as a "Private meeting" (OR-25).
        Answer::Matched(..) | Answer::Empty if input.private => {
            state_only(&mut tx, cx, id, generation, "matched").await?;
        }
        // A private meeting has nothing to link: it waits for the CRM like a disabled one.
        Answer::Linked(..) if input.private => {
            state_only(&mut tx, cx, id, generation, "disabled").await?;
        }
        Answer::Disabled => state_only(&mut tx, cx, id, generation, "disabled").await?,
        Answer::Failed => state_only(&mut tx, cx, id, generation, "failed").await?,
        Answer::NoOwner => state_only(&mut tx, cx, id, generation, "pending").await?,
        Answer::Empty => {
            store(
                deps,
                &mut tx,
                cx,
                &locked,
                generation,
                &no_matches(),
                &HashMap::new(),
                Via::Crm,
            )
            .await?;
        }
        Answer::Matched(matches, persons) => {
            store(
                deps,
                &mut tx,
                cx,
                &locked,
                generation,
                &matches,
                &persons,
                Via::Crm,
            )
            .await?;
            late_link = !matches.companies.is_empty();
        }
        Answer::Linked(matches, persons) => {
            store(
                deps,
                &mut tx,
                cx,
                &locked,
                generation,
                &matches,
                &persons,
                Via::Directory,
            )
            .await?;
            late_link = !matches.companies.is_empty();
        }
    }
    tx.commit().await?;
    if late_link {
        // After the commit, like the purge: a call into Tasks never runs inside this
        // transaction, and the link is best effort (A1-9).
        let system = Ctx::system("meetings", deps.clock.clone());
        crate::process::suggest::link_company(deps, &system, id).await;
    }
    if let Some(guests) = guests {
        // Last, so a match never waits for it: what failed here is asked again with the job.
        match deps.directory.create_guests(cx, &guests).await {
            Ok(()) => {}
            Err(DirectoryLinkError::Unavailable) => return Err(Stop::Retry),
            Err(DirectoryLinkError::Forbidden) => {
                tracing::warn!("the Directory refused the guests of a meeting");
            }
        }
    }
    Ok(Done::Stored)
}

fn no_matches() -> Matches {
    Matches {
        persons: Vec::new(),
        companies: Vec::new(),
        primary_company: None,
        suggestions: Vec::new(),
    }
}

/// Asks the CRM about the external participants. Persons are mapped to participants by
/// `resolve_person` with a never-create policy per external address: `Matches.persons` carries
/// no address, so the only sound way to say which participant is which person is to ask the
/// CRM again about each address (matching names would guess). The call runs after
/// `match_participants`, so persons it created are found.
async fn ask(
    deps: &MeetingsDeps,
    cx: &Ctx,
    row: &MeetingRow,
    input: &Inputs,
) -> Result<Answer, Stop> {
    if input.participants.is_empty() {
        return Ok(Answer::Empty);
    }
    let Some(owner) = input.owner else {
        return Ok(Answer::NoOwner);
    };
    if !deps.availability.crm() {
        // The CRM is not enabled (PL5): the Directory links what it knows, else the state becomes
        // `disabled`, which the daily re-match picks up again once the CRM is back.
        return without_crm(deps, cx, row, input).await;
    }
    let Some(crm) = deps.crm_service() else {
        // The composition root has not bound the CRM yet.
        return Err(Stop::Retry);
    };
    let request = request_of(row, input, owner);
    let matches = match crm.match_participants(cx, request).await {
        Ok(m) => m,
        Err(CrmError::Disabled) => return without_crm(deps, cx, row, input).await,
        // Two meetings that name the same new person or company are matched at the same time;
        // the second one meets the first one's row. Asking again finds it.
        Err(
            CrmError::Unavailable | CrmError::Conflict { .. } | CrmError::VersionConflict { .. },
        ) => {
            return Err(Stop::Retry);
        }
        Err(e) => {
            tracing::warn!(error = %e, "the CRM refused to match a meeting");
            return Ok(Answer::Failed);
        }
    };
    let mut persons = HashMap::new();
    if !matches.persons.is_empty() {
        for (email, name) in &input.participants {
            match resolve(crm, cx, email, name).await {
                Ok(Some(p)) => {
                    persons.insert(email.clone(), p);
                }
                Ok(None) => {}
                Err(
                    CrmError::Unavailable
                    | CrmError::Conflict { .. }
                    | CrmError::VersionConflict { .. },
                ) => return Err(Stop::Retry),
                Err(CrmError::Disabled) => return without_crm(deps, cx, row, input).await,
                Err(e) => {
                    tracing::warn!(error = %e, "the CRM could not resolve a participant");
                }
            }
        }
    }
    // The people the CRM matched also record Meetings as a source in the Directory (release R2).
    if !persons.is_empty() && deps.directory.serves(cx).await {
        let emails: Vec<String> = persons.keys().cloned().collect();
        match deps.directory.assert_matched(cx, &emails).await {
            Ok(()) => {}
            Err(DirectoryLinkError::Unavailable) => return Err(Stop::Retry),
            Err(DirectoryLinkError::Forbidden) => {
                tracing::warn!("the Directory refused to record the meeting's source");
            }
        }
    }
    Ok(Answer::Matched(matches, persons))
}

fn request_of(row: &MeetingRow, input: &Inputs, owner: Uuid) -> MatchRequest {
    MatchRequest {
        meeting_ref: row.key(),
        owner_id: UserId::from_uuid(owner),
        participants: input
            .participants
            .iter()
            .map(|(email, name)| Participant {
                email: email.clone(),
                display_name: Some(name.clone()).filter(|n| !n.trim().is_empty()),
            })
            .collect(),
        flags: MatchFlags {
            private: input.private,
            recruiting: input.recruiting,
        },
    }
}

/// The CRM cannot answer (its plugin is off or its kill switch is): the Directory links the known
/// people and organizations when it serves, else the meeting waits (`disabled`) as before.
async fn without_crm(
    deps: &MeetingsDeps,
    cx: &Ctx,
    row: &MeetingRow,
    input: &Inputs,
) -> Result<Answer, Stop> {
    let Some(owner) = input.owner else {
        return Ok(Answer::NoOwner);
    };
    if !deps.directory.serves(cx).await {
        tracing::info!("the CRM is unavailable; the meeting is not matched now");
        return Ok(Answer::Disabled);
    }
    match deps.directory.link(cx, request_of(row, input, owner)).await {
        Ok(links) => Ok(Answer::Linked(links.matches, links.persons)),
        Err(DirectoryLinkError::Unavailable) => Err(Stop::Retry),
        Err(DirectoryLinkError::Forbidden) => {
            tracing::warn!("the Directory refused to link a meeting");
            Ok(Answer::Failed)
        }
    }
}

async fn resolve(
    crm: &Arc<dyn CrmService>,
    cx: &Ctx,
    email: &str,
    name: &str,
) -> Result<Option<(String, String)>, CrmError> {
    let display = Some(name).filter(|n| !n.trim().is_empty());
    let r = crm
        .resolve_person(cx, email, display, CreatePolicy::Never)
        .await?;
    Ok(r.person.map(|p| (p.key, p.name)))
}

/// One company of a stored result.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Company {
    reference: String,
    name: String,
    relationship: Option<String>,
    primary: bool,
    participants: i32,
}

async fn state_only(
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    generation: i64,
    state: &str,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE meetings.meeting SET crm_state = $2, crm_matched_gen = $3, crm_matched_at = $4 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(state)
    .bind(generation)
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Who answered the match a result is stored for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    /// The CRM: the whole result, and the meeting is `matched`.
    Crm,
    /// The Directory while the CRM cannot answer: only the links. What the CRM alone knows (the
    /// relationship and so the category, the suggestions, the feed) is kept as it was, and the
    /// meeting stays `disabled`, so the daily re-match hands it to the CRM later.
    Directory,
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
async fn store(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    row: &MeetingRow,
    generation: i64,
    matches: &Matches,
    persons: &HashMap<String, (String, String)>,
    via: Via,
) -> Result<(), Failure> {
    let id = row.id;
    // The new state.
    let primary_key = matches.primary_company.as_ref().map(|p| p.key.clone());
    let mut companies: Vec<Company> = matches
        .companies
        .iter()
        .map(|c| Company {
            reference: c.company.key.clone(),
            name: c.company.name.clone(),
            relationship: c.relationship.map(|r| r.as_str().to_owned()),
            primary: primary_key.as_deref() == Some(c.company.key.as_str()),
            participants: i32::try_from(c.participants).unwrap_or(i32::MAX),
        })
        .collect();
    if !companies.iter().any(|c| c.primary)
        && let Some(first) = companies.first_mut()
    {
        first.primary = true;
    }
    companies.sort_by_key(|c| std::cmp::Reverse(c.primary));
    let suggestions: Vec<serde_json::Value> = matches
        .suggestions
        .iter()
        .map(|s| serde_json::json!({"domain": s.domain, "derived_name": s.derived_name}))
        .collect();
    let suggestions = serde_json::Value::Array(suggestions);

    // The stored state.
    let stored_rows = sqlx::query(
        "SELECT company_ref, company_name, relationship, is_primary, participants \
         FROM meetings.meeting_company WHERE meeting_id = $1 \
         ORDER BY is_primary DESC, company_ref",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let mut stored: Vec<Company> = stored_rows
        .iter()
        .map(|r| {
            Ok(Company {
                reference: r.try_get("company_ref")?,
                name: r.try_get("company_name")?,
                relationship: r.try_get("relationship")?,
                primary: r.try_get("is_primary")?,
                participants: r.try_get("participants")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()?;
    if via == Via::Directory {
        for c in &mut companies {
            c.relationship = stored
                .iter()
                .find(|s| s.reference == c.reference)
                .and_then(|s| s.relationship.clone());
        }
    }
    let mut wanted = companies.clone();
    wanted.sort_by(|a, b| {
        b.primary
            .cmp(&a.primary)
            .then(a.reference.cmp(&b.reference))
    });
    stored.sort_by(|a, b| {
        b.primary
            .cmp(&a.primary)
            .then(a.reference.cmp(&b.reference))
    });
    let stored_persons: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT email, person_ref, COALESCE(person_name, '') FROM meetings.participant \
         WHERE meeting_id = $1 AND person_ref IS NOT NULL AND email IS NOT NULL ORDER BY email",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let mut wanted_persons: Vec<(String, String, String)> = persons
        .iter()
        .map(|(e, (r, n))| (e.clone(), r.clone(), n.clone()))
        .collect();
    wanted_persons.sort();
    let (stored_suggestions, was_fed): (serde_json::Value, bool) =
        sqlx::query_as("SELECT crm_suggestions, crm_fed FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    // The Directory knows no relationship and raises no suggestion: what the CRM said stays.
    let suggestions = if via == Via::Directory {
        stored_suggestions.clone()
    } else {
        suggestions
    };

    // The category of an external meeting follows the primary company; `candidate` is kept.
    let category = if via == Via::Crm && row.kind == "external" && row.category != "candidate" {
        companies
            .iter()
            .find(|c| c.primary)
            .and_then(|c| c.relationship.as_deref())
            .and_then(MeetingCategory::parse)
            .unwrap_or(MeetingCategory::Unknown)
            .as_str()
            .to_owned()
    } else {
        row.category.clone()
    };
    let category_changed = category != row.category;

    let companies_changed = wanted != stored;
    let persons_changed = wanted_persons != stored_persons;
    let suggestions_changed = suggestions != stored_suggestions;

    if companies_changed {
        sqlx::query("DELETE FROM meetings.meeting_company WHERE meeting_id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        let refs: Vec<(String, Ref)> = companies
            .iter()
            .filter_map(|c| {
                c.reference
                    .parse::<Ref>()
                    .ok()
                    .map(|r| (c.reference.clone(), r))
            })
            .collect();
        let ids = resolve_ids(deps, tx, &refs).await?;
        for c in &companies {
            sqlx::query(
                "INSERT INTO meetings.meeting_company \
                   (meeting_id, company_ref, company_id, company_name, relationship, is_primary, \
                    participants) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id)
            .bind(&c.reference)
            .bind(ids.get(&c.reference))
            .bind(&c.name)
            .bind(&c.relationship)
            .bind(c.primary)
            .bind(c.participants)
            .execute(&mut **tx)
            .await?;
        }
    }
    if persons_changed {
        sqlx::query(
            "UPDATE meetings.participant SET person_ref = NULL, person_name = NULL \
             WHERE meeting_id = $1 AND person_ref IS NOT NULL",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
        for (email, reference, name) in &wanted_persons {
            sqlx::query(
                "UPDATE meetings.participant SET person_ref = $3, person_name = $4 \
                 WHERE meeting_id = $1 AND email = $2",
            )
            .bind(id)
            .bind(email)
            .bind(reference)
            .bind(name)
            .execute(&mut **tx)
            .await?;
        }
    }
    let fed = !companies.is_empty() && via == Via::Crm;
    // A meeting the Directory linked is told to the CRM's timeline by the first CRM match even
    // when the links did not change: the feed starts with this event.
    let first_feed = fed && !was_fed;
    let changed = companies_changed
        || persons_changed
        || suggestions_changed
        || category_changed
        || first_feed;
    let state = match via {
        Via::Crm => "matched",
        Via::Directory => "disabled",
    };
    sqlx::query(
        "UPDATE meetings.meeting SET crm_state = $8, crm_matched_gen = $2, \
           crm_matched_at = $3, crm_suggestions = $4, category = $5, \
           crm_fed = crm_fed OR $6, \
           crm_fact_version = crm_fact_version + CASE WHEN $7 THEN 1 ELSE 0 END, \
           version = version + CASE WHEN $7 THEN 1 ELSE 0 END, \
           updated_at = CASE WHEN $7 THEN $3 ELSE updated_at END \
         WHERE id = $1",
    )
    .bind(id)
    .bind(generation)
    .bind(cx.now())
    .bind(&suggestions)
    .bind(&category)
    .bind(fed)
    .bind(changed)
    .bind(state)
    .execute(&mut **tx)
    .await?;
    if changed {
        let fields: &[&str] = if category_changed {
            &["crm", "category"]
        } else {
            &["crm"]
        };
        crate::events::emit_updated(deps, tx, id, fields).await?;
    }
    Ok(())
}

/// The graph ids of the companies, through the platform key lookup. A company the graph does
/// not know (yet) has no id, and then no legal hold subject.
async fn resolve_ids(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    refs: &[(String, Ref)],
) -> Result<HashMap<String, Uuid>, Failure> {
    if refs.is_empty() {
        return Ok(HashMap::new());
    }
    let only: Vec<Ref> = refs.iter().map(|(_, r)| r.clone()).collect();
    let resolved = deps.graph.resolve(tx, &Principal::system(), &only).await?;
    Ok(refs
        .iter()
        .zip(resolved)
        .filter_map(|((key, _), r)| r.id.map(|id| (key.clone(), id)))
        .collect())
}

// ---- the daily retry and the hourly sweep ----------------------------------------------------

/// What a rematch run catches up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Retries disabled and failed matches of the last 90 days.
    Daily,
    /// Enqueues the meetings whose latest input has not been matched.
    Sweep,
}

struct Rematch(MeetingsDeps, Mode);

impl JobHandler for Rematch {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let kind = if self.1 == Mode::Daily {
                CRM_REMATCH_KIND
            } else {
                CRM_SWEEP_KIND
            };
            let cx = Ctx::system(kind, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = rematch(&self.0, &cx, self.1) => result.map_err(|e| e.job_error()),
            }
        })
    }
}

fn rematch_spec(kind: &'static str) -> JobSpec {
    JobSpec {
        kind,
        queue: "maintenance",
        max_attempts: 3,
        timeout: Duration::from_secs(5 * 60),
        critical: false,
    }
}

/// `meetings.crm_rematch`: the daily retry of the meetings the CRM could not match.
#[must_use]
pub fn crm_rematch_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        rematch_spec(CRM_REMATCH_KIND),
        Arc::new(Rematch(deps, Mode::Daily)),
    )
}

/// `meetings.crm_sweep`: the hourly catch-up of unmatched input generations.
#[must_use]
pub fn crm_sweep_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        rematch_spec(CRM_SWEEP_KIND),
        Arc::new(Rematch(deps, Mode::Sweep)),
    )
}

fn schedule(kind: &'static str, cron: &'static str) -> StaticSchedule {
    StaticSchedule {
        name: kind,
        cron,
        timezone: "UTC",
        kind,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Every day: retry the meetings the CRM could not match.
#[must_use]
pub fn crm_rematch_daily_schedule() -> StaticSchedule {
    schedule(CRM_REMATCH_KIND, "40 3 * * *")
}

/// Every hour: catch up the meetings with an unmatched input generation.
#[must_use]
pub fn crm_rematch_hourly_schedule() -> StaticSchedule {
    schedule(CRM_SWEEP_KIND, "17 * * * *")
}

async fn rematch(deps: &MeetingsDeps, cx: &Ctx, mode: Mode) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    if mode == Mode::Sweep {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM meetings.meeting \
             WHERE crm_matched_gen < crm_input_gen AND merged_into IS NULL \
             ORDER BY id LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        for id in ids {
            enqueue_match(deps, &mut tx, id).await?;
        }
    } else {
        let since = Timestamp::from_jiff(
            cx.now().as_jiff() - jiff::SignedDuration::from_hours(24 * RETRY_DAYS),
        );
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM meetings.meeting \
             WHERE crm_state IN ('disabled', 'failed') AND merged_into IS NULL \
               AND COALESCE(scheduled_start, created_at) >= $1 \
             ORDER BY id LIMIT $2",
        )
        .bind(since)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        for id in ids {
            super::rematch(deps, &mut tx, id).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
