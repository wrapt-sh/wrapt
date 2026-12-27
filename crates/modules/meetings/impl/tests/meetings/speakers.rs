//! Speaker attribution (plan D7, ADR-0047 section 6): the first rule that applies.

use wrapt_integrations_api::granola::{
    GranolaSpeaker, SpeakerAttribution as Attr, SpeakerSource as Src,
};
use wrapt_meetings::speakers::{Candidate, Who, attribute};
use wrapt_meetings_api::SpeakerRule as Rule;

fn speaker(
    source: Src,
    attribution: Option<Attr>,
    label: Option<&str>,
    name: Option<&str>,
) -> GranolaSpeaker {
    GranolaSpeaker {
        source,
        attribution,
        diarization_label: label.map(str::to_owned),
        name: name.map(str::to_owned),
    }
}

fn cand(name: &str, user: bool) -> Candidate {
    Candidate {
        display_name: name.to_owned(),
        is_user: user,
    }
}

fn people() -> Vec<Candidate> {
    vec![
        cand("Maya Lindqvist", true),
        cand("Tomas Berg", true),
        cand("Tom Hale", true),
        cand("Tom Jansen", true),
        cand("Jo Okafor", false),
        cand("Renée Dubois", false),
    ]
}

fn run(s: &GranolaSpeaker) -> (Who, Rule) {
    let a = attribute(s, &people());
    (a.who, a.rule)
}

#[test]
fn me_is_the_note_owner_even_with_a_name_or_a_label() {
    let s = speaker(
        Src::Microphone,
        Some(Attr::Me),
        Some("Speaker A"),
        Some("Jo Okafor"),
    );
    assert_eq!(run(&s), (Who::NoteOwner, Rule::GranolaMe));
}

#[test]
fn a_name_matches_a_participant_by_normalised_full_name() {
    let s = speaker(
        Src::Speaker,
        Some(Attr::Them),
        None,
        Some("  maya   LINDQVIST "),
    );
    assert_eq!(run(&s), (Who::Participant(0), Rule::GranolaName));
    let s = speaker(Src::Speaker, Some(Attr::Them), None, Some("Renee Dubois"));
    assert_eq!(
        run(&s),
        (Who::Participant(5), Rule::GranolaName),
        "diacritics fold"
    );
}

#[test]
fn a_first_name_matches_only_when_unique() {
    let s = speaker(Src::Speaker, None, None, Some("Maya"));
    assert_eq!(run(&s), (Who::Participant(0), Rule::GranolaName));
    let s = speaker(Src::Speaker, None, None, Some("Jo"));
    assert_eq!(
        run(&s),
        (Who::Participant(4), Rule::GranolaName),
        "a non-user when no user matches"
    );
    // Two users are called Tom: ambiguous, so the name stays as text.
    let s = speaker(Src::Speaker, None, None, Some("Tom"));
    assert_eq!(run(&s), (Who::Text("Tom".into()), Rule::GranolaName));
}

#[test]
fn users_are_preferred_over_other_participants() {
    let mut p = people();
    p.push(cand("Maya Lindqvist", false));
    let s = speaker(Src::Speaker, None, None, Some("Maya Lindqvist"));
    let a = attribute(&s, &p);
    assert_eq!((a.who, a.rule), (Who::Participant(0), Rule::GranolaName));
}

#[test]
fn an_unmatched_name_is_kept_as_text() {
    let s = speaker(Src::Speaker, Some(Attr::Them), None, Some("Priya Nair"));
    assert_eq!(run(&s), (Who::Text("Priya Nair".into()), Rule::GranolaName));
}

#[test]
fn a_diarization_label_is_an_anonymous_label_and_beats_the_microphone_source() {
    // iOS reports source = microphone for every speaker.
    let s = speaker(Src::Microphone, None, Some("Speaker A"), None);
    assert_eq!(run(&s), (Who::Label("Speaker A".into()), Rule::Label));
    let s = speaker(Src::Speaker, Some(Attr::Them), Some("Speaker B"), None);
    assert_eq!(run(&s), (Who::Label("Speaker B".into()), Rule::Label));
}

#[test]
fn a_name_beats_a_label() {
    let s = speaker(Src::Microphone, None, Some("Speaker A"), Some("Tomas Berg"));
    assert_eq!(run(&s), (Who::Participant(1), Rule::GranolaName));
}

#[test]
fn a_bare_microphone_line_is_the_note_owner() {
    // macOS lines from before Granola v1.3.0 carry only the source.
    let s = speaker(Src::Microphone, None, None, None);
    assert_eq!(run(&s), (Who::NoteOwner, Rule::Microphone));
}

#[test]
fn everything_else_is_another_participant() {
    for s in [
        speaker(Src::Speaker, Some(Attr::Them), None, None),
        speaker(Src::Speaker, None, None, None),
        speaker(Src::Other("system".into()), None, None, None),
        speaker(Src::Microphone, Some(Attr::Them), None, None),
    ] {
        assert_eq!(run(&s), (Who::Other, Rule::Other), "{s:?}");
    }
}

#[test]
fn blank_names_and_labels_count_as_absent() {
    let s = speaker(Src::Microphone, None, Some("  "), Some(""));
    assert_eq!(run(&s), (Who::NoteOwner, Rule::Microphone));
}
