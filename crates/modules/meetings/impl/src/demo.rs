//! The demo dataset (OS6f, ADR-0120 section 7): two fictional, neutral meetings in the first
//! project with a short transcript and a summary, tagged in `meetings.demo_record`, removable
//! again. No recording files and no action items exist, so no task is suggested or created. The
//! attendees are free-text speaker names (people without an address); the note-taker is a
//! placeholder address on an `.example` domain, and the applying person becomes the owner.
//!
//! The meetings go through the module's own import, with the fictional notes served in place of
//! the notes provider and no jobs bound (so no workflow runs). Each apply uses fresh note ids: a
//! deleted meeting is a tombstone that a repeated note id would never replace.
//!
//! `apply_demo` holds a transaction-scoped advisory lock for the whole run (a second apply waits,
//! finds the tags and skips) and tags each meeting straight after creating it (a crash between the
//! two leaves an untagged ordinary meeting, which is never removed). It uses no idempotency keys:
//! the tag table is the guard.
//!
//! `remove_demo` takes each tag in reverse creation order in one fenced transaction that locks the
//! meeting row at the tagged version, refuses a held meeting, deletes through the module's own
//! delete code (the tombstone with key, title and date stays) and drops the tag. An edited,
//! missing or held meeting is kept and its tag dropped.
use std::collections::HashMap;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_db::Tx;
use wrapt_integrations_api::granola::{
    GranolaNote, GranolaNoteRead, GranolaPerson, GranolaSpeaker, GranolaTranscriptLine,
    SpeakerAttribution, SpeakerSource,
};
use wrapt_integrations_api::{GranolaNotes, IntegrationsError};
use wrapt_jobs::LateJobs;
use wrapt_meetings_api::MeetingsError;

use crate::SCHEMA;
use crate::access::is_owner;
use crate::delete::{BY_ADMIN, BY_OWNER, delete_in_tx, settle_after};
use crate::deps::MeetingsDeps;
use crate::events::emit_updated;
use crate::failure::Failure;
use crate::import::import_note_now;
use crate::recordings::meetings_held;
use crate::write::{Need, lock_in};

/// The advisory lock that serializes the module's demo applies.
const APPLY_LOCK: &str = "meetings.demo.apply";
/// The tag kind of a meeting.
const KIND: &str = "meeting";
/// The note-taker's placeholder address.
const HOST: (&str, &str) = ("Meeting host", "host@meadow-demo.example");

/// What `remove_demo` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DemoRemoval {
    /// Meetings deleted (the tombstone stays).
    pub removed: u32,
    /// Tagged meetings kept (edited, held, gone).
    pub kept: u32,
}

enum By {
    Host,
    Name(&'static str),
}

struct Story {
    slug: &'static str,
    title: &'static str,
    start: &'static str,
    minutes: i64,
    summary: &'static str,
    lines: &'static [(i64, By, &'static str)],
}

const STORIES: &[Story] = &[
    Story {
        slug: "kickoff",
        title: "Spring open house kickoff",
        start: "2026-03-10T10:00:00Z",
        minutes: 30,
        summary: "The team agreed the date for the open house, split the preparation into three small jobs and chose a quiet Thursday morning for the walk-through of the venue.",
        lines: &[
            (
                5,
                By::Host,
                "Welcome, everyone. Today we fix the date for the open house and share out the preparation.",
            ),
            (
                30,
                By::Name("Wren Ashdown"),
                "The venue is free on the second Saturday of April. I would book it today.",
            ),
            (
                75,
                By::Name("Teo Marlowe"),
                "I can draft the invitation text this week and send it to everyone for a read.",
            ),
            (
                120,
                By::Host,
                "Good. Isla, can you look after the guest list and the printed signs?",
            ),
            (
                150,
                By::Name("Isla Penhale"),
                "Yes, I will have the list ready by Friday and order the signs on Monday.",
            ),
            (
                200,
                By::Host,
                "Then we are done. We meet again next Thursday for the walk-through.",
            ),
        ],
    },
    Story {
        slug: "checkin",
        title: "Weekly check-in",
        start: "2026-03-17T09:30:00Z",
        minutes: 20,
        summary: "A short check-in: the invitations went out, the guest list is nearly complete and the signs are ordered. One open question about parking remains.",
        lines: &[
            (
                4,
                By::Host,
                "Quick round: what is done and what is stuck? Teo, the invitations first.",
            ),
            (
                25,
                By::Name("Teo Marlowe"),
                "They went out on Monday. Eleven people have already answered.",
            ),
            (
                60,
                By::Name("Isla Penhale"),
                "The list is nearly complete and the signs are ordered. Parking is the open question.",
            ),
            (
                100,
                By::Name("Bram Oakley"),
                "I will ask the neighbours whether we can use their yard for the day.",
            ),
            (
                140,
                By::Host,
                "Great. Let us close here and meet again next week.",
            ),
        ],
    },
];

#[allow(clippy::expect_used)] // fixed fictional constants
fn ts(s: &str) -> Timestamp {
    s.parse().expect("a fixed fictional timestamp")
}

fn at(start: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(start.as_jiff() + jiff::SignedDuration::from_secs(secs))
}

fn note_of(story: &Story, id: &str) -> GranolaNote {
    let start = ts(story.start);
    let lines = story
        .lines
        .iter()
        .enumerate()
        .map(|(i, (secs, by, text))| {
            let next = story.lines.get(i + 1).map_or(secs + 20, |n| n.0);
            let speaker = match by {
                By::Host => GranolaSpeaker {
                    source: SpeakerSource::Microphone,
                    attribution: Some(SpeakerAttribution::Me),
                    diarization_label: None,
                    name: None,
                },
                By::Name(n) => GranolaSpeaker {
                    source: SpeakerSource::Speaker,
                    attribution: Some(SpeakerAttribution::Them),
                    diarization_label: None,
                    name: Some((*n).to_owned()),
                },
            };
            GranolaTranscriptLine {
                speaker,
                text: (*text).to_owned(),
                start_time: at(start, *secs),
                end_time: at(start, (*secs + 18).min(next - 1).max(*secs)),
            }
        })
        .collect();
    GranolaNote {
        id: id.to_owned(),
        title: Some(story.title.to_owned()),
        owner: GranolaPerson {
            name: Some(HOST.0.to_owned()),
            email: HOST.1.to_owned(),
        },
        created_at: start,
        updated_at: at(start, story.minutes * 60),
        web_url: format!("https://notes.example/d/{id}"),
        calendar_event: None,
        attendees: Vec::new(),
        folders: Vec::new(),
        summary_text: story.summary.to_owned(),
        summary_markdown: Some(format!("## {}\n\n{}", story.title, story.summary)),
        transcript: lines,
    }
}

/// Serves the fixture notes in place of the notes provider.
struct DemoNotes(HashMap<String, GranolaNote>);

#[async_trait]
impl GranolaNotes for DemoNotes {
    async fn note(&self, _cx: &Ctx, note_id: &str) -> Result<GranolaNoteRead, IntegrationsError> {
        Ok(self.0.get(note_id).map_or(GranolaNoteRead::NotFound, |n| {
            GranolaNoteRead::Found(Box::new(n.clone()))
        }))
    }
}

fn store(e: impl std::fmt::Debug) -> MeetingsError {
    tracing::warn!(error = ?e, "the meetings demo failed");
    MeetingsError::Unavailable
}

/// A failure as the public error: a set purge fence is `Disabled`.
fn public(f: Failure) -> MeetingsError {
    match f {
        Failure::Fenced => MeetingsError::Disabled,
        Failure::Meetings(e) => e,
        other => store(other),
    }
}

async fn begin(deps: &MeetingsDeps, cx: &Ctx) -> Result<Tx, MeetingsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
    crate::fence::ensure_open(&mut tx).await.map_err(public)?;
    Ok(tx)
}

/// Creates the demo meetings that have no tag yet, in the first project, owned by the caller, and
/// tags each. Returns how many it created.
///
/// # Errors
/// `Disabled` while the purge fence is set or the module is off, or a store failure.
pub async fn apply_demo(deps: &MeetingsDeps, cx: &Ctx) -> Result<u32, MeetingsError> {
    crate::settings::ensure_enabled(&deps.settings, cx.principal())?;
    let mut lock = begin(deps, cx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(APPLY_LOCK)
        .execute(&mut *lock)
        .await
        .map_err(store)?;
    let result = run_apply(deps, cx).await;
    lock.rollback().await.map_err(store)?;
    result
}

async fn run_apply(deps: &MeetingsDeps, cx: &Ctx) -> Result<u32, MeetingsError> {
    let mut tx = begin(deps, cx).await?;
    let tagged: Vec<String> = sqlx::query_scalar("SELECT slug FROM meetings.demo_record")
        .fetch_all(&mut *tx)
        .await
        .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    let todo: Vec<&Story> = STORIES
        .iter()
        .filter(|s| !tagged.iter().any(|t| t == s.slug))
        .collect();
    if todo.is_empty() {
        return Ok(0);
    }
    // Fresh note ids: a deleted meeting is a tombstone a repeated id would never replace.
    let ids: Vec<(String, &Story)> = todo
        .iter()
        .map(|s| {
            (
                format!("not_demo_{}_{}", s.slug, Uuid::now_v7().simple()),
                *s,
            )
        })
        .collect();
    let notes = DemoNotes(
        ids.iter()
            .map(|(id, s)| (id.clone(), note_of(s, id)))
            .collect(),
    );
    // No workflow runs from the demo (no model is called): an unbound jobs handle keeps the import
    // from starting one.
    let local = MeetingsDeps {
        granola: std::sync::Arc::new(notes),
        jobs: LateJobs::new(),
        ..deps.clone()
    };
    let mut made = 0_u32;
    for (note, story) in &ids {
        import_note_now(&local, cx, note, 1)
            .await
            .map_err(|e| store(format!("{e:?}")))?;
        let mut tx = begin(deps, cx).await?;
        let found: Option<(Uuid, i64)> = sqlx::query_as(
            "SELECT m.id, m.number FROM meetings.meeting m \
             JOIN meetings.capture c ON c.meeting_id = m.id \
             WHERE c.provider = 'granola' AND c.provider_ref = $1 AND m.deleted_at IS NULL",
        )
        .bind(note)
        .fetch_optional(&mut *tx)
        .await
        .map_err(store)?;
        let Some((id, number)) = found else {
            tx.rollback().await.map_err(store)?;
            return Err(store("the demo note was not imported"));
        };
        // The applying person owns the meeting; the insights are marked done (nothing runs).
        sqlx::query(
            "UPDATE meetings.meeting SET owner_user_id = $2, insights_state = 'done', \
             version = version + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(cx.principal().user_id.as_uuid())
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        emit_updated(deps, &mut tx, id, &["demo"])
            .await
            .map_err(public)?;
        let version: i64 = sqlx::query_scalar("SELECT version FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(store)?;
        sqlx::query(
            "INSERT INTO meetings.demo_record (slug, entity_key, kind, version, doc_seq, created_at) \
             VALUES ($1, $2, $3, $4, NULL, clock_timestamp())",
        )
        .bind(story.slug)
        .bind(format!("M-{number}"))
        .bind(KIND)
        .bind(version)
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        tx.commit().await.map_err(store)?;
        made += 1;
    }
    Ok(made)
}

/// Deletes the demo meetings that nobody edited, newest first; keeps and reports the rest.
///
/// # Errors
/// `Disabled` while the purge fence is set or the module is off, or a store failure.
pub async fn remove_demo(deps: &MeetingsDeps, cx: &Ctx) -> Result<DemoRemoval, MeetingsError> {
    crate::settings::ensure_enabled(&deps.settings, cx.principal())?;
    let mut tx = begin(deps, cx).await?;
    let slugs: Vec<String> = sqlx::query_scalar(
        "SELECT slug FROM meetings.demo_record ORDER BY created_at DESC, slug DESC",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    let mut out = DemoRemoval::default();
    for slug in slugs {
        match remove_one(deps, cx, &slug).await? {
            Some(true) => out.removed += 1,
            Some(false) => out.kept += 1,
            None => {}
        }
    }
    Ok(out)
}

/// One tag's removal in one fenced transaction. `Some(true)` removed, `Some(false)` kept, `None`
/// another removal took the tag.
async fn remove_one(
    deps: &MeetingsDeps,
    cx: &Ctx,
    slug: &str,
) -> Result<Option<bool>, MeetingsError> {
    let mut tx = begin(deps, cx).await?;
    let tag = sqlx::query_as::<_, (String, i64)>(
        "SELECT entity_key, version FROM meetings.demo_record WHERE slug = $1 FOR UPDATE",
    )
    .bind(slug)
    .fetch_optional(&mut *tx)
    .await
    .map_err(store)?;
    let Some((key, tagged)) = tag else {
        tx.rollback().await.map_err(store)?;
        return Ok(None);
    };
    let expected = Version::try_from(tagged).map_err(store)?;
    // The row is locked at the tagged version; a missing, deleted, edited or not-ours meeting is
    // kept.
    let locked = lock_in(deps, &mut tx, cx, &key, Some(expected), Need::Edit).await;
    let row = match locked {
        Ok(row) => Some(row),
        Err(
            MeetingsError::NotFound
            | MeetingsError::VersionConflict { .. }
            | MeetingsError::Forbidden,
        ) => None,
        Err(e) => return Err(e),
    };
    let mut removed = false;
    if let Some(row) = row {
        let p = cx.principal();
        let system = Ctx::system("meetings.demo", deps.clock.clone());
        let held = meetings_held(deps, &system, &[row.id])
            .await
            .map_err(public)?;
        if !held && (is_owner(p, &row) || p.role == Role::Admin) {
            let reason = if is_owner(p, &row) {
                BY_OWNER
            } else {
                BY_ADMIN
            };
            delete_in_tx(deps, &mut tx, cx, &row, reason)
                .await
                .map_err(public)?;
            removed = true;
        }
        if removed {
            sqlx::query("DELETE FROM meetings.demo_record WHERE slug = $1")
                .bind(slug)
                .execute(&mut *tx)
                .await
                .map_err(store)?;
            tx.commit().await.map_err(store)?;
            settle_after(deps, row.id).await;
            return Ok(Some(true));
        }
    }
    sqlx::query("DELETE FROM meetings.demo_record WHERE slug = $1")
        .bind(slug)
        .execute(&mut *tx)
        .await
        .map_err(store)?;
    tx.commit().await.map_err(store)?;
    Ok(Some(removed))
}

/// How many tags the module holds (every tagged meeting, whether or not it was later deleted or
/// edited).
///
/// # Errors
/// `Disabled` while the purge fence is set, or a store failure.
pub async fn demo_status(deps: &MeetingsDeps) -> Result<u64, MeetingsError> {
    let cx = Ctx::system("meetings.demo", deps.clock.clone());
    let mut tx = begin(deps, &cx).await?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM meetings.demo_record")
        .fetch_one(&mut *tx)
        .await
        .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    Ok(u64::try_from(n).unwrap_or(0))
}
