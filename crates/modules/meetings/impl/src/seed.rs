//! Fictional development meetings (plan D21): the mockup's Growth sync with chapters, decisions
//! and action items, a customer call with people at `northwind.example`, a 1:1 imported as
//! private and a meeting skipped by its owner. The notes go through the real import, the insights
//! are written as the workflow would store them, and the suggested tasks go through C1. Every
//! step is keyed by the note id, so a second run changes nothing.

use std::collections::HashMap;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_integrations_api::granola::{
    GranolaCalendarEvent, GranolaNote, GranolaNoteRead, GranolaPerson, GranolaSpeaker,
    GranolaTranscriptLine, SpeakerAttribution, SpeakerSource,
};
use wrapt_integrations_api::{GranolaNotes, IntegrationsError};
use wrapt_jobs::LateJobs;
use wrapt_meetings_api::dto::SkipRequest;
use wrapt_meetings_api::{MeetingsError, SkipReason};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::events::emit_updated;
use crate::import::import_note_now;

const MAYA: (&str, &str) = ("Maya Lind", "maya@wrapt.example");
const TOM: (&str, &str) = ("Tom Becker", "tom@wrapt.example");
const SOFIA: (&str, &str) = ("Sofia Reyes", "sofia@wrapt.example");
const PRIYA: (&str, &str) = ("Priya Nair", "priya@wrapt.example");
const ELENA: (&str, &str) = ("Elena Varga", "elena@northwind.example");
const MARCUS: (&str, &str) = ("Marcus Dale", "marcus@northwind.example");

/// Who says a line: the note-taker, or a named person.
#[derive(Clone, Copy)]
enum By {
    Me,
    Name(&'static str),
}

struct Said(i64, By, &'static str);

struct Item {
    text: &'static str,
    owner: Option<&'static str>,
    side: &'static str,
    due: Option<&'static str>,
    phrase: Option<&'static str>,
    at_secs: i64,
}

struct Story {
    id: &'static str,
    title: &'static str,
    start: &'static str,
    minutes: i64,
    event: &'static str,
    attendees: &'static [(&'static str, &'static str)],
    invitees: &'static [&'static str],
    summary: &'static str,
    lines: &'static [Said],
    chapters: &'static [(i64, &'static str)],
    decisions: &'static [(&'static str, i64)],
    items: &'static [Item],
    topics: &'static [&'static str],
    /// Skipped by its owner after the import.
    skipped: bool,
}

const STORIES: &[Story] = &[
    Story {
        id: "not_seed_growth_sync",
        title: "Growth sync",
        start: "2026-10-20T10:00:00Z",
        minutes: 42,
        event: "evt_seed_growth_sync",
        attendees: &[MAYA, SOFIA, PRIYA, TOM],
        invitees: &[MAYA.1, SOFIA.1, PRIYA.1, TOM.1],
        summary: "The annual-billing default leads on checkout starts but reached two thirds of its planned sample. The team agreed to extend the test to 21 days, to hold a webinar on Nov 5 and to start the trial-length test after the onboarding test concludes.",
        lines: &[
            Said(
                12,
                By::Me,
                "Morning. Three things today: the pricing test, the webinar, and what we test next. Sofia, start with the pricing test?",
            ),
            Said(
                31,
                By::Name("Sofia Reyes"),
                "Annual as the default is ahead. Checkout starts are 4.6% on B against 4.1% on control, so roughly plus thirteen percent. But we are only at two thirds of the planned sample.",
            ),
            Said(
                65,
                By::Name("Tom Becker"),
                "Is anyone unhappy about being pushed to annual? That is what I would worry about with pilot customers.",
            ),
            Said(
                100,
                By::Me,
                "Then we do not call it early. Let us extend it to twenty-one days.",
            ),
            Said(
                122,
                By::Name("Sofia Reyes"),
                "Fine by me. I will extend it and move the end date to the twenty-seventh.",
            ),
            Said(
                288,
                By::Name("Priya Nair"),
                "The webinar page draft is in staging. I kept the hero short, then the agenda and the speakers.",
            ),
            Said(
                362,
                By::Name("Tom Becker"),
                "Could we get Northwind on it? Their reviewers stopped re-explaining the billing rules once the notes were in place.",
            ),
            Said(
                390,
                By::Me,
                "Yes. Tom, ask them for a quote or a short case study.",
            ),
            Said(
                735,
                By::Name("Sofia Reyes"),
                "Next experiment. I think trial length matters more than the page now. Fourteen days is not enough to get through onboarding.",
            ),
            Said(
                821,
                By::Me,
                "Agreed. Write it up as a proposal with the hypothesis and guardrails. It starts after the onboarding test concludes.",
            ),
            Said(
                2285,
                By::Me,
                "Recap: extend the pricing test, webinar page and emails by Friday, Tom asks Northwind for a quote, Sofia writes the trial-length proposal.",
            ),
        ],
        chapters: &[
            (0, "Pricing test"),
            (288, "Webinar"),
            (735, "Next test: trial length"),
            (2285, "Recap"),
        ],
        decisions: &[
            ("Extend the pricing test to 21 days; no early call", 100),
            ("Webinar on Nov 5, 17:00 CET", 288),
            (
                "Trial-length test waits until the onboarding test concludes",
                821,
            ),
        ],
        items: &[
            Item {
                text: "Extend the pricing test to 21 days and update the end date",
                owner: None,
                side: "internal",
                due: None,
                phrase: None,
                at_secs: 122,
            },
            Item {
                text: "Write the trial-length test proposal with hypothesis and guardrails",
                owner: None,
                side: "internal",
                due: Some("2026-10-27"),
                phrase: Some("next week"),
                at_secs: 821,
            },
            Item {
                text: "Ask Northwind for a quote or short case study for the webinar",
                owner: Some("tom"),
                side: "internal",
                due: Some("2026-10-23"),
                phrase: Some("by Friday"),
                at_secs: 390,
            },
        ],
        topics: &["pricing"],
        skipped: false,
    },
    Story {
        id: "not_seed_northwind",
        title: "Northwind: pilot week 3 check-in",
        start: "2026-10-16T16:00:00Z",
        minutes: 38,
        event: "evt_seed_northwind",
        attendees: &[MAYA, TOM, ELENA, MARCUS],
        invitees: &[MAYA.1, TOM.1, ELENA.1, MARCUS.1],
        summary: "Week three of the pilot: reviewers at Northwind spend less time on billing rules. They asked for a shared dashboard and agreed to a short case study.",
        lines: &[
            Said(
                10,
                By::Me,
                "Thanks for joining. How is week three going on your side?",
            ),
            Said(
                25,
                By::Name("Elena Varga"),
                "Good. Our reviewers stopped re-explaining the billing rules once the notes were in place.",
            ),
            Said(
                95,
                By::Name("Marcus Dale"),
                "We would like a shared dashboard so the whole team sees the coverage numbers.",
            ),
            Said(
                140,
                By::Name("Tom Becker"),
                "We can set that up. I will send a draft by Tuesday.",
            ),
            Said(
                1300,
                By::Name("Elena Varga"),
                "A short case study is fine for us, if we can review the text first.",
            ),
            Said(1330, By::Me, "Of course. Tom will send you a draft."),
        ],
        chapters: &[
            (0, "Pilot status"),
            (95, "Shared dashboard"),
            (1300, "Case study"),
        ],
        decisions: &[(
            "Northwind reviews the case study text before it is published",
            1300,
        )],
        items: &[
            Item {
                text: "Send Northwind a draft of the shared dashboard",
                owner: Some("tom"),
                side: "internal",
                due: Some("2026-10-20"),
                phrase: Some("by Tuesday"),
                at_secs: 140,
            },
            Item {
                text: "Review the case study text with Northwind",
                owner: None,
                side: "external",
                due: None,
                phrase: None,
                at_secs: 1300,
            },
        ],
        topics: &[],
        skipped: false,
    },
    Story {
        id: "not_seed_one_on_one",
        title: "Maya and Tom: 1:1",
        start: "2026-10-19T14:00:00Z",
        minutes: 25,
        event: "evt_seed_one_on_one",
        attendees: &[MAYA, TOM],
        invitees: &[MAYA.1, TOM.1],
        summary: "A private 1:1 about workload and priorities for the next two weeks.",
        lines: &[
            Said(
                8,
                By::Me,
                "How is your workload looking for the next two weeks?",
            ),
            Said(
                20,
                By::Name("Tom Becker"),
                "Manageable. I would like to focus on the onboarding test first.",
            ),
            Said(
                300,
                By::Me,
                "Good. Let us keep the webinar as the second priority.",
            ),
        ],
        chapters: &[],
        decisions: &[],
        items: &[],
        topics: &[],
        skipped: false,
    },
    Story {
        id: "not_seed_skipped",
        title: "Vendor negotiation prep",
        start: "2026-10-21T09:00:00Z",
        minutes: 30,
        event: "evt_seed_skipped",
        attendees: &[MAYA, PRIYA],
        invitees: &[MAYA.1, PRIYA.1, "pat@vendor.example"],
        summary: "Preparation for a vendor call; not meant to be kept.",
        lines: &[
            Said(5, By::Me, "Let us agree on what we can offer."),
            Said(
                30,
                By::Name("Priya Nair"),
                "I would not go above the current budget.",
            ),
        ],
        chapters: &[],
        decisions: &[],
        items: &[],
        topics: &[],
        skipped: true,
    },
];

#[allow(clippy::expect_used)] // fixed fictional constants
fn ts(s: &str) -> Timestamp {
    s.parse().expect("a fixed fictional timestamp")
}

fn at(start: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(start.as_jiff() + jiff::SignedDuration::from_secs(secs))
}

fn note_of(story: &Story) -> GranolaNote {
    let start = ts(story.start);
    let person = |(name, email): (&str, &str)| GranolaPerson {
        name: Some(name.to_owned()),
        email: email.to_owned(),
    };
    let lines = story
        .lines
        .iter()
        .enumerate()
        .map(|(i, Said(secs, by, text))| {
            let next = story.lines.get(i + 1).map_or(secs + 20, |n| n.0);
            let speaker = match by {
                By::Me => GranolaSpeaker {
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
        id: story.id.to_owned(),
        title: Some(story.title.to_owned()),
        owner: person(MAYA),
        created_at: start,
        updated_at: at(start, story.minutes * 60),
        web_url: format!("https://notes.granola.example/d/{}", story.id),
        calendar_event: Some(GranolaCalendarEvent {
            event_title: Some(story.title.to_owned()),
            invitees: story.invitees.iter().map(|e| (*e).to_owned()).collect(),
            organiser: Some(MAYA.1.to_owned()),
            calendar_event_id: Some(story.event.to_owned()),
            scheduled_start: Some(start),
            scheduled_end: Some(at(start, story.minutes * 60)),
        }),
        attendees: story.attendees.iter().copied().map(person).collect(),
        folders: Vec::new(),
        summary_text: story.summary.to_owned(),
        summary_markdown: Some(format!("## {}\n\n{}", story.title, story.summary)),
        transcript: lines,
    }
}

/// Serves the fixture notes in place of Granola.
struct SeedNotes(HashMap<String, GranolaNote>);

#[async_trait]
impl GranolaNotes for SeedNotes {
    async fn note(&self, _cx: &Ctx, note_id: &str) -> Result<GranolaNoteRead, IntegrationsError> {
        Ok(self.0.get(note_id).map_or(GranolaNoteRead::NotFound, |n| {
            GranolaNoteRead::Found(Box::new(n.clone()))
        }))
    }
}

fn unavailable<E: std::fmt::Display>(e: E) -> MeetingsError {
    tracing::warn!(error = %e, "the meetings seed failed");
    MeetingsError::Unavailable
}

/// Seeds the fictional meetings as the seeded administrator (the owner of every one). Safe to run
/// again.
///
/// # Errors
/// [`MeetingsError::Unavailable`] when the store, Tasks or the graph does not answer.
pub async fn seed(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), MeetingsError> {
    // Private recordings need the data class to be read; the dev users hold it.
    grant_private(deps, cx).await;

    let notes = SeedNotes(
        STORIES
            .iter()
            .map(|s| (s.id.to_owned(), note_of(s)))
            .collect(),
    );
    // No workflow runs from the seed (no model is called): an unbound jobs handle keeps the
    // import from starting one, and the insights are stored below.
    let local = MeetingsDeps {
        granola: std::sync::Arc::new(notes),
        jobs: LateJobs::new(),
        ..deps.clone()
    };
    let users = deps
        .identity
        .users_by_handle(&["tom", "maya"])
        .await
        .map_err(unavailable)?;
    for story in STORIES {
        import_note_now(&local, cx, story.id, 1)
            .await
            .map_err(|e| unavailable(format!("{e:?}")))?;
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
        let meeting: Option<(Uuid, bool, String, String)> = sqlx::query_as(
            "SELECT m.id, m.privacy = 'private' OR m.record_decision = 'import_private', \
                    m.record_decision, 'M-' || m.number \
             FROM meetings.meeting m JOIN meetings.capture c ON c.meeting_id = m.id \
             WHERE c.provider = 'granola' AND c.provider_ref = $1",
        )
        .bind(story.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let Some((id, private, decision, key)) = meeting else {
            return Err(unavailable("the seeded note was not imported"));
        };
        if story.skipped {
            if decision != "skip" {
                crate::purge::skip(
                    &local,
                    cx,
                    &key,
                    SkipRequest {
                        reason: SkipReason::ManualSkip,
                        objector_participant_id: None,
                    },
                    None,
                )
                .await?;
            }
            continue;
        }
        if private || decision == "skip" {
            continue;
        }
        store_insights(deps, cx, story, id, &users).await?;
        crate::process::suggest::suggest_tasks(deps, id).await?;
    }
    Ok(())
}

async fn grant_private(deps: &MeetingsDeps, cx: &Ctx) {
    use wrapt_core::principal::DataClass;
    use wrapt_identity::GrantTarget;
    let Ok(users) = deps.identity.users_by_handle(&["tom", "maya"]).await else {
        return;
    };
    // Granting is an administrator's act that needs a fresh sign-in; the seed runs as the seeded
    // administrator in development, so it stands for one.
    let principal = cx.principal().clone().with_auth_time(cx.now());
    let Ok(fresh) = Ctx::builder(cx.actor().clone(), principal, deps.clock.clone()).build() else {
        return;
    };
    for id in users.values() {
        // An active grant of the class is a conflict: the seed has run before.
        let _ = deps
            .identity
            .grant_data_class(
                &fresh,
                GrantTarget::User(*id),
                DataClass::RecordingsPrivate,
                "development seed",
                None,
            )
            .await;
    }
}

async fn store_insights(
    deps: &MeetingsDeps,
    cx: &Ctx,
    story: &Story,
    id: Uuid,
    users: &HashMap<String, wrapt_core::id::UserId>,
) -> Result<(), MeetingsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let stored: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM meetings.chapter WHERE meeting_id = $1) \
              + (SELECT count(*) FROM meetings.decision WHERE meeting_id = $1) \
              + (SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    if stored > 0 {
        tx.rollback().await.map_err(unavailable)?;
        return Ok(());
    }
    let transcript: Uuid = sqlx::query_scalar(
        "SELECT t.id FROM meetings.transcript t JOIN meetings.meeting m ON m.primary_capture_id = t.capture_id \
         WHERE m.id = $1 AND t.is_current",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    let now = cx.now();
    // Offsets are relative to the first line, as stored.
    let first = story.lines.first().map_or(0, |l| l.0);
    let rel = |secs: i64| (secs - first).max(0) * 1000;
    for (seq, (secs, title)) in (0_i64..).zip(story.chapters) {
        sqlx::query(
            "INSERT INTO meetings.chapter (id, meeting_id, transcript_id, seq, title, start_ms) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(transcript)
        .bind(seq)
        .bind(title)
        .bind(if seq == 0 { 0 } else { rel(*secs) })
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    }
    for (text, secs) in story.decisions {
        sqlx::query(
            "INSERT INTO meetings.decision (id, meeting_id, text, evidence_spans, state, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, 'active', $5, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(text)
        .bind(serde_json::json!([{"start_ms": rel(*secs), "end_ms": rel(*secs) + 15_000}]))
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    }
    for item in story.items {
        let owner = item
            .owner
            .and_then(|h| users.get(h))
            .map(wrapt_core::id::UserId::as_uuid);
        sqlx::query(
            "INSERT INTO meetings.action_item (id, meeting_id, text, suggested_owner_user_id, \
             owner_basis, owner_side, due_date, due_phrase, evidence_spans, state, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7::date, $8, $9, 'suggested', $10, $10)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(item.text)
        .bind(owner)
        .bind(owner.map(|_| "self_commitment"))
        .bind(item.side)
        .bind(item.due)
        .bind(item.phrase)
        .bind(serde_json::json!([{"start_ms": rel(item.at_secs), "end_ms": rel(item.at_secs) + 15_000}]))
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    }
    for slug in story.topics {
        sqlx::query(
            "INSERT INTO meetings.meeting_topic (meeting_id, topic_id) \
             SELECT $1, id FROM meetings.topic WHERE slug = $2 ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(slug)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    }
    sqlx::query(
        "UPDATE meetings.meeting SET insights_state = 'done', version = version + 1 WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    emit_updated(deps, &mut tx, id, &["seed"])
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixture_is_fictional_and_consistent() {
        for s in STORIES {
            for (_, e) in s.attendees {
                assert!(
                    e.ends_with("@wrapt.example") || e.ends_with(".example"),
                    "{e}"
                );
            }
            let note = note_of(s);
            assert_eq!(note.transcript.len(), s.lines.len());
            assert!(note.transcript.iter().all(|l| l.end_time >= l.start_time));
        }
        let ids: std::collections::HashSet<_> = STORIES.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), STORIES.len());
    }
}
