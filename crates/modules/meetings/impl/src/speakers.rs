//! Speaker attribution of a transcript line (plan D7, ADR-0047 section 6): the first rule that
//! applies. A pure function; the caller maps the result to users and `transcript_speaker` rows.

use wrapt_integrations_api::granola::{GranolaSpeaker, SpeakerAttribution, SpeakerSource};
use wrapt_meetings_api::SpeakerRule;

use crate::people::normalise_name;

/// A participant a name can match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The display name.
    pub display_name: String,
    /// Whether the participant is a workspace user (matched before the others).
    pub is_user: bool,
}

/// Who a line is attributed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    /// The owner of the note.
    NoteOwner,
    /// The candidate at this index.
    Participant(usize),
    /// A name no participant matched, kept as text.
    Text(String),
    /// An anonymous diarization label the meeting owner can rename.
    Label(String),
    /// "Other participant".
    Other,
}

/// The attribution and the rule that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribution {
    /// Who spoke.
    pub who: Who,
    /// The rule used, stored per line.
    pub rule: SpeakerRule,
}

fn present(value: Option<&String>) -> Option<&str> {
    value.map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// The candidate a name denotes: users before other participants; within a tier a full-name
/// match, else a first-name match, each only when unique.
fn match_name(name: &str, candidates: &[Candidate]) -> Option<usize> {
    let wanted = normalise_name(name);
    if wanted.is_empty() {
        return None;
    }
    let names: Vec<String> = candidates
        .iter()
        .map(|c| normalise_name(&c.display_name))
        .collect();
    for users in [true, false] {
        let tier = |i: &usize| candidates[*i].is_user == users;
        let all: Vec<usize> = (0..candidates.len()).filter(tier).collect();
        let full: Vec<usize> = all
            .iter()
            .copied()
            .filter(|i| names[*i] == wanted)
            .collect();
        match full.as_slice() {
            [one] => return Some(*one),
            [] => {}
            _ => return None,
        }
        if !wanted.contains(' ') {
            let first: Vec<usize> = all
                .iter()
                .copied()
                .filter(|i| names[*i].split(' ').next() == Some(wanted.as_str()))
                .collect();
            match first.as_slice() {
                [one] => return Some(*one),
                [] => {}
                _ => return None,
            }
        }
    }
    None
}

/// Attributes one Granola line. `candidates` are the meeting's invitees and attendees.
#[must_use]
pub fn attribute(speaker: &GranolaSpeaker, candidates: &[Candidate]) -> Attribution {
    let make = |who, rule| Attribution { who, rule };
    // 1. Granola says it is the note-taker.
    if speaker.attribution == Some(SpeakerAttribution::Me) {
        return make(Who::NoteOwner, SpeakerRule::GranolaMe);
    }
    // 2. A name Granola identified.
    if let Some(name) = present(speaker.name.as_ref()) {
        let who = match_name(name, candidates)
            .map_or_else(|| Who::Text(name.to_owned()), Who::Participant);
        return make(who, SpeakerRule::GranolaName);
    }
    // 3. An anonymous label (iOS); it beats the source, which is `microphone` for everyone there.
    if let Some(label) = present(speaker.diarization_label.as_ref()) {
        return make(Who::Label(label.to_owned()), SpeakerRule::Label);
    }
    // 4. A bare microphone line (macOS before Granola v1.3.0): the note-taker.
    if speaker.source == SpeakerSource::Microphone && speaker.attribution.is_none() {
        return make(Who::NoteOwner, SpeakerRule::Microphone);
    }
    // 5. Anyone else.
    make(Who::Other, SpeakerRule::Other)
}
