//! The Meetings entry of the privacy registry and its C15 handler (contract C15, ADR-0019 "As
//! built (SV7)", ADR-0045 §5 and §6, CC3 plan D9, module author guide §8).
//!
//! * **Entry:** what the `meetings` schema holds, why, and how long. Every table is listed once.
//!   The six transcript and video rules are `Sweeper` rules served by [`MeetingsPrivacy::expire`];
//!   unmatched recordings stay a module job (no meeting, no hold subject).
//! * **Holds:** a meeting held by its own id or by one of its companies is `Retained` in both
//!   erase modes and skipped by `expire`.
//! * **Erase, `Pseudonymize`:** the subject's participant rows and speakers become "External
//!   participant #n"; the Redactor scrubs every Meetings text and JSON store; tasks citing the
//!   subject's speech lose their excerpt; the meeting's videos leave through Files; search is
//!   re-published and insights regenerated; captures and the calendar link are erasure-locked so
//!   a later version of the same note or event cannot bring the content back.
//! * **Erase, `Delete`:** the subject's meetings are deleted (D10) and the rest is scrubbed.
//! * **Consent rows** are proof and are `Retained`.

mod erase;
mod export;
mod find;
mod needles;
mod scrub;

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError,
    PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

pub(crate) use needles::external_label;

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::expire::{
    CALENDAR_EVENT, CANDIDATE_RECORDINGS, CANDIDATE_TRANSCRIPTS, MERGE_MOVE,
    PARTICIPANT_AFTER_PURGE, PRIVATE_RECORDINGS, PRIVATE_TRANSCRIPTS, RECORDINGS, TRANSCRIPTS,
    TRANSCRIPTS_KEPT,
};
use crate::recordings::RECORDINGS_SWEEP_KIND;

/// The registry entry of the `meetings` schema. `calendar_event_days` is the horizon of unlinked
/// cached calendar events (`[retention] meetings_calendar_event_days`, 0 keeps them).
#[must_use]
pub fn privacy_entry(handler: Arc<MeetingsPrivacy>, calendar_event_days: u32) -> PrivacyEntry {
    PrivacyEntry::new(wrapt_meetings_api::MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::MeetingText,
            "Keep what was said and decided in company meetings: the meeting with its title and Granola summary, the imported notes, transcripts with speaker labels, chapters, decisions, action items, mentions, topics, insight runs and people's feedback on them",
            LegalBasis::LegitimateInterest,
            &[
                "meetings.meeting",
                "meetings.capture",
                "meetings.transcript",
                "meetings.transcript_segment",
                "meetings.transcript_speaker",
                "meetings.chapter",
                "meetings.decision",
                "meetings.action_item",
                "meetings.mention",
                "meetings.topic",
                "meetings.insight_run",
                "meetings.feedback",
                // Follow-up drafts an agent proposed and the owner accepted: text about the meeting.
                "meetings.meeting_draft",
            ],
        ))
        .category(CategoryUse::new(
            Category::MeetingMedia,
            "Keep the original video of a company meeting from its Meet or Zoom cloud recording, with where it is stored and which connection can read it, so the meeting can show and play it until its retention window ends",
            LegalBasis::LegitimateInterest,
            &[
                "meetings.recording",
                "meetings.recording_source",
                // The originals: `meetings/meeting/<uuid>/raw/...` in the media bucket.
                "<prefix>-media:meetings/meeting/",
            ],
        ))
        .category(CategoryUse::new(
            Category::Contact,
            "Know who took part in a meeting: internal staff and external participants with their names, email addresses, roles and responses",
            LegalBasis::LegitimateInterest,
            &[
                "meetings.participant",
                // Which participant's person key a merge re-pointed (keys, ids, counts and
                // flags, no names), kept 90 days; the person's erasure deletes the rows.
                "meetings.merge_move",
            ],
        ))
        .category(CategoryUse::new(
            Category::MeetingText,
            "Know which meetings take place from the calendars people connected: per-person copies of events with titles, times, conference links and invitees, and recurring series",
            LegalBasis::LegitimateInterest,
            &["meetings.calendar_event", "meetings.series"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Ask each person once to connect their calendar",
            LegalBasis::LegitimateInterest,
            &["meetings.user_pref"],
        ))
        .not_personal(&[
            // Fixture names, meeting keys and versions of the demo dataset (OS6f): no personal data.
            "meetings.demo_record",
            "meetings.calendar_event_link",
            "meetings.capture_event",
            // Ids, a status and time spans only: what a meeting's insights say became of the
            // previous occurrence's open items (the purge deletes the rows with the content).
            "meetings.action_item_followup",
            // Proposal ids, an operation name and a result: the C8 handlers' fence.
            "meetings.apply_ledger",
            "meetings.meeting_topic",
            // Keys and names of the CRM companies a meeting is linked to (companies, not people;
            // the CRM's own entry covers the company data).
            "meetings.meeting_company",
            // Project ids and the id of the staff member who shared a meeting with a project
            // (PJ4S); a meeting delete removes its rows, and the audit log names the sharer.
            "meetings.meeting_project",
            "meetings.note_sync",
            "meetings.process_run",
            "meetings.processed_event",
            // The watermark of the directory merge reconciler: a cursor and a timestamp.
            "meetings.directory_merged_state",
            // One row and a timestamp: the plugin purge's quiesce fence (PL5).
            "meetings.purge_fence",
            // Ids only: where each recording fetch put its file in Files.
            "meetings.recording_ingest",
        ])
        .rule(RetentionRule::new(
            TRANSCRIPTS,
            Category::MeetingText,
            "transcripts, summaries, decisions, action items and insights of standard meetings, after the meeting ends",
            TRANSCRIPTS_KEPT,
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            PRIVATE_TRANSCRIPTS,
            Category::MeetingText,
            "the same content of private meetings (the same as standard until the owner and legal decide)",
            Retention::Months(36),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            CANDIDATE_TRANSCRIPTS,
            Category::MeetingText,
            "the same content of candidate interviews, with a shorter window",
            Retention::Months(6),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            RECORDINGS,
            Category::MeetingMedia,
            "the original video of a meeting, after the recording ends",
            Retention::Months(12),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            PRIVATE_RECORDINGS,
            Category::MeetingMedia,
            "the original video of private meetings",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            CANDIDATE_RECORDINGS,
            Category::MeetingMedia,
            "the original video of candidate interviews, with a shorter window",
            Retention::Months(6),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            "meetings.unmatched_recordings",
            Category::MeetingMedia,
            "the metadata of a recording that matches no meeting (setting meetings.recordings.unmatched_days)",
            Retention::Days(7),
            Enforcement::ModuleJob(RECORDINGS_SWEEP_KIND),
        ))
        .rule(RetentionRule::new(
            PARTICIPANT_AFTER_PURGE,
            Category::Contact,
            "participants' names, email addresses and CRM person links, blanked when the meeting's content is purged (the staff id and role stay)",
            Retention::Described("when the meeting content is purged"),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            CALENDAR_EVENT,
            Category::MeetingText,
            "cached calendar events no meeting uses, after the event ends (a linked event, an erasure-marked one and a live recurring series master stay; setting [retention] meetings_calendar_event_days)",
            Retention::days_or_keep(calendar_event_days),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            MERGE_MOVE,
            Category::Contact,
            "the rows a merge of two people or companies re-pointed, folded or deleted, with their before-images",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .handler(handler)
}

/// Meetings' side of the C15 operations.
#[derive(Clone)]
pub struct MeetingsPrivacy {
    deps: MeetingsDeps,
}

impl std::fmt::Debug for MeetingsPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeetingsPrivacy").finish_non_exhaustive()
    }
}

impl MeetingsPrivacy {
    /// A handler over Meetings' platform handles.
    #[must_use]
    pub fn new(deps: MeetingsDeps) -> Self {
        Self { deps }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        Tx::begin(&self.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)
    }
}

/// The cause is logged where it happened; it can name row content, so it is not repeated in the
/// error that reaches the task ledger.
fn unavailable(e: impl std::fmt::Display) -> PrivacyError {
    tracing::warn!(error = %e, "the meetings privacy handler could not finish");
    PrivacyError::Unavailable("the meetings store is unavailable".to_owned())
}

fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

#[async_trait]
impl PrivacyHandler for MeetingsPrivacy {
    fn module(&self) -> &'static str {
        wrapt_meetings_api::MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        find::find(self, cx, s).await
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        export::export(self, cx, s).await
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        erase::erase(self, cx, s, mode).await
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        let expired =
            crate::expire::expire_with(&self.deps, &cx.ctx, cutoffs, crate::expire::BATCH)
                .await
                .map_err(|_| {
                    PrivacyError::Unavailable("the meetings store is unavailable".to_owned())
                })?;
        let mut report = ExpireReport::new();
        for rule in [TRANSCRIPTS, PRIVATE_TRANSCRIPTS, CANDIDATE_TRANSCRIPTS] {
            if cutoffs.cutoff(rule).is_some() {
                let n = expired
                    .meetings
                    .iter()
                    .find(|(r, _)| *r == rule)
                    .map_or(0, |(_, n)| *n);
                report.add(rule, "meetings.capture", n);
            }
        }
        for rule in [RECORDINGS, PRIVATE_RECORDINGS, CANDIDATE_RECORDINGS] {
            if cutoffs.cutoff(rule).is_some() {
                let n = expired
                    .recordings
                    .iter()
                    .find(|(r, _)| *r == rule)
                    .map_or(0, |(_, n)| *n);
                report.add(rule, "meetings.recording", n);
            }
        }
        // Participants of meetings purged before blanking came with the purge. Always runs: the
        // rule has no window, it follows the purge.
        let holds: Vec<Uuid> = cutoffs.holds.iter().collect();
        let blanked = crate::expire::blank_purged_participants(&self.deps, &cx.ctx, &holds)
            .await
            .map_err(|_| unavailable_store())?;
        report.add(PARTICIPANT_AFTER_PURGE, "meetings.participant", blanked);
        if let Some(cutoff) = cutoffs.cutoff(CALENDAR_EVENT) {
            let gone = crate::expire::expire_calendar_events(&self.deps, &cx.ctx, cutoff)
                .await
                .map_err(|_| unavailable_store())?;
            report.add(CALENDAR_EVENT, "meetings.calendar_event", gone);
        }
        if let Some(cutoff) = cutoffs.cutoff(MERGE_MOVE) {
            let gone = crate::expire::expire_merge_moves(&self.deps, &cx.ctx, cutoff, &holds)
                .await
                .map_err(|_| unavailable_store())?;
            report.add(MERGE_MOVE, "meetings.merge_move", gone);
        }
        // What the creation source told the Directory follows the guests: it has no window.
        let ended = self
            .deps
            .directory
            .end_unkept_guests(&cx.ctx)
            .await
            .map_err(|_| PrivacyError::Unavailable("the Directory is unavailable".to_owned()))?;
        if ended > 0 {
            tracing::info!(ended, "ended statements about guests no meeting keeps");
        }
        Ok(report)
    }
}

fn unavailable_store() -> PrivacyError {
    PrivacyError::Unavailable("the meetings store is unavailable".to_owned())
}
