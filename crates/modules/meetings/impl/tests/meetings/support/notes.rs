//! A fake `GranolaNotes` and fictional notes (people at `.example` domains, invented content).

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::GranolaNotes;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::granola::{
    GranolaCalendarEvent, GranolaNote, GranolaNoteRead, GranolaPerson, GranolaSpeaker,
    GranolaTranscriptLine, SpeakerAttribution, SpeakerSource,
};

pub fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// What a fetch answers.
#[derive(Clone)]
pub enum Answer {
    Note(Box<GranolaNote>),
    NotFound,
    NotConfigured,
    Error(IntegrationsError),
}

type Hook = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

#[derive(Default)]
pub struct FakeNotes {
    answers: Mutex<HashMap<String, Answer>>,
    calls: Mutex<Vec<String>>,
    after_fetch: Mutex<Option<Hook>>,
}

impl FakeNotes {
    pub fn put(&self, note: GranolaNote) {
        self.set(&note.id.clone(), Answer::Note(Box::new(note)));
    }
    pub fn set(&self, id: &str, answer: Answer) {
        self.answers.lock().unwrap().insert(id.to_owned(), answer);
    }
    pub fn get(&self, id: &str) -> Option<GranolaNote> {
        match self.answers.lock().unwrap().get(id) {
            Some(Answer::Note(n)) => Some((**n).clone()),
            _ => None,
        }
    }
    pub fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
    /// Runs `hook` once, after the next successful fetch has taken its snapshot and before the
    /// fetch returns (the importer is "running" while the hook works).
    pub fn after_next_fetch(&self, hook: impl FnOnce() -> BoxFuture<'static, ()> + Send + 'static) {
        *self.after_fetch.lock().unwrap() = Some(Box::new(hook));
    }
}

#[async_trait]
impl GranolaNotes for FakeNotes {
    async fn note(&self, _cx: &Ctx, note_id: &str) -> Result<GranolaNoteRead, IntegrationsError> {
        self.calls.lock().unwrap().push(note_id.to_owned());
        let answer = self.answers.lock().unwrap().get(note_id).cloned();
        let hook = if matches!(answer, Some(Answer::Note(_))) {
            self.after_fetch.lock().unwrap().take()
        } else {
            None
        };
        let out = match answer {
            Some(Answer::Note(n)) => Ok(GranolaNoteRead::Found(n)),
            Some(Answer::NotConfigured) => Ok(GranolaNoteRead::NotConfigured),
            Some(Answer::Error(e)) => Err(e),
            Some(Answer::NotFound) | None => Ok(GranolaNoteRead::NotFound),
        };
        if let Some(hook) = hook {
            hook().await;
        }
        out
    }
}

/// Who a transcript line is attributed to.
#[derive(Clone, Copy)]
pub enum Who {
    Me,
    Named(&'static str),
    Label(&'static str),
    Mic,
    Other,
}

#[derive(Clone)]
pub struct Line {
    pub who: Who,
    pub text: &'static str,
    pub at: &'static str,
    pub secs: i64,
}

#[derive(Clone)]
pub struct EventSpec {
    pub id: &'static str,
    pub title: &'static str,
    pub organiser: &'static str,
    pub invitees: Vec<&'static str>,
    pub start: &'static str,
    pub end: &'static str,
}

#[derive(Clone)]
pub struct NoteSpec {
    pub id: &'static str,
    pub title: Option<&'static str>,
    pub owner: (&'static str, &'static str),
    pub created: &'static str,
    pub updated: &'static str,
    pub event: Option<EventSpec>,
    pub attendees: Vec<(&'static str, &'static str)>,
    pub summary: &'static str,
    pub lines: Vec<Line>,
}

pub const ADA: (&str, &str) = ("Ada Example", "ada@wrapt.example");
pub const BEN: (&str, &str) = ("Ben Example", "ben@wrapt.example");
pub const CLEO: (&str, &str) = ("Cleo Example", "cleo@wrapt.example");
pub const PAT: (&str, &str) = ("Pat Example", "pat@northwind.example");

pub fn growth_lines() -> Vec<Line> {
    vec![
        Line {
            who: Who::Me,
            text: "Welcome everyone, let us start with the pricing page.",
            at: "2026-10-20T10:00:05Z",
            secs: 6,
        },
        Line {
            who: Who::Named("Ben Example"),
            text: "I can ship the pricing page by Friday.",
            at: "2026-10-20T10:00:20Z",
            secs: 5,
        },
        Line {
            who: Who::Named("Cleo Example"),
            text: "Then I will update the launch checklist.",
            at: "2026-10-20T10:00:40Z",
            secs: 5,
        },
        Line {
            who: Who::Other,
            text: "Sounds good to me.",
            at: "2026-10-20T10:01:10Z",
            secs: 2,
        },
    ]
}

impl NoteSpec {
    /// A weekly growth sync of three colleagues, tied to a calendar event.
    pub fn growth(id: &'static str, event_id: &'static str) -> Self {
        Self {
            id,
            title: Some("Fictional growth sync"),
            owner: ADA,
            created: "2026-10-20T10:00:00Z",
            updated: "2026-10-20T10:35:00Z",
            event: Some(EventSpec {
                id: event_id,
                title: "Fictional growth sync",
                organiser: ADA.1,
                invitees: vec![ADA.1, BEN.1, CLEO.1],
                start: "2026-10-20T10:00:00Z",
                end: "2026-10-20T10:30:00Z",
            }),
            attendees: vec![ADA, BEN, CLEO],
            summary: "The team agreed to ship the pricing page.",
            lines: growth_lines(),
        }
    }

    /// An impromptu call without a calendar event.
    pub fn adhoc(id: &'static str) -> Self {
        Self {
            id,
            title: Some("Fictional quick call"),
            owner: ADA,
            created: "2026-10-20T11:00:00Z",
            updated: "2026-10-20T11:20:00Z",
            event: None,
            attendees: vec![ADA, BEN],
            summary: "A quick call about the roadmap.",
            lines: vec![
                Line {
                    who: Who::Me,
                    text: "Can we talk about the roadmap?",
                    at: "2026-10-20T11:02:00Z",
                    secs: 3,
                },
                Line {
                    who: Who::Named("Ben Example"),
                    text: "Yes, I have a few minutes.",
                    at: "2026-10-20T11:12:30Z",
                    secs: 3,
                },
            ],
        }
    }

    /// The same call under another title (the calendar event follows).
    pub fn titled(mut self, title: &'static str) -> Self {
        self.title = Some(title);
        if let Some(event) = &mut self.event {
            event.title = title;
        }
        self
    }

    /// A weekly growth sync of the day before, for list order and window tests.
    pub fn earlier(id: &'static str, event_id: &'static str) -> Self {
        let mut spec = Self::growth(id, event_id);
        spec.title = Some("Fictional earlier sync");
        spec.created = "2026-10-19T10:00:00Z";
        spec.updated = "2026-10-19T10:35:00Z";
        spec.summary = "The team looked back at the week.";
        if let Some(event) = &mut spec.event {
            event.title = "Fictional earlier sync";
            event.start = "2026-10-19T10:00:00Z";
            event.end = "2026-10-19T10:30:00Z";
        }
        let line = |who, text, at, secs| Line {
            who,
            text,
            at,
            secs,
        };
        spec.lines = vec![
            line(
                Who::Me,
                "Let us look back at last week.",
                "2026-10-19T10:00:05Z",
                4,
            ),
            line(
                Who::Named("Ben Example"),
                "The pricing page draft is ready.",
                "2026-10-19T10:00:20Z",
                4,
            ),
        ];
        spec
    }

    pub fn build(&self) -> GranolaNote {
        let person = |(name, email): (&str, &str)| GranolaPerson {
            name: Some(name.to_owned()),
            email: email.to_owned(),
        };
        GranolaNote {
            id: self.id.to_owned(),
            title: self.title.map(str::to_owned),
            owner: person(self.owner),
            created_at: ts(self.created),
            updated_at: ts(self.updated),
            web_url: format!("https://notes.example/{}", self.id),
            calendar_event: self.event.as_ref().map(|e| GranolaCalendarEvent {
                event_title: Some(e.title.to_owned()),
                invitees: e.invitees.iter().map(|s| (*s).to_owned()).collect(),
                organiser: Some(e.organiser.to_owned()),
                calendar_event_id: Some(e.id.to_owned()),
                scheduled_start: Some(ts(e.start)),
                scheduled_end: Some(ts(e.end)),
            }),
            attendees: self.attendees.iter().copied().map(person).collect(),
            folders: Vec::new(),
            summary_text: self.summary.to_owned(),
            summary_markdown: Some(format!("## Summary\n\n{}", self.summary)),
            transcript: self.lines.iter().map(line).collect(),
        }
    }
}

fn line(l: &Line) -> GranolaTranscriptLine {
    let start = ts(l.at);
    let end = Timestamp::from_jiff(start.as_jiff() + jiff::SignedDuration::from_secs(l.secs));
    let speaker = match l.who {
        Who::Me => GranolaSpeaker {
            source: SpeakerSource::Microphone,
            attribution: Some(SpeakerAttribution::Me),
            diarization_label: None,
            name: None,
        },
        Who::Named(n) => GranolaSpeaker {
            source: SpeakerSource::Speaker,
            attribution: Some(SpeakerAttribution::Them),
            diarization_label: None,
            name: Some(n.to_owned()),
        },
        Who::Label(l) => GranolaSpeaker {
            source: SpeakerSource::Microphone,
            attribution: None,
            diarization_label: Some(l.to_owned()),
            name: None,
        },
        Who::Mic => GranolaSpeaker {
            source: SpeakerSource::Microphone,
            attribution: None,
            diarization_label: None,
            name: None,
        },
        Who::Other => GranolaSpeaker {
            source: SpeakerSource::Speaker,
            attribution: Some(SpeakerAttribution::Them),
            diarization_label: None,
            name: None,
        },
    };
    GranolaTranscriptLine {
        speaker,
        text: l.text.to_owned(),
        start_time: start,
        end_time: end,
    }
}
