//! The import rules of plan D6 (MTG-FR-13, steps 1 to 8): a pure function, first
//! match wins. Inputs the calendar has not supplied are `None` and never fire their step.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_meetings_api::{DecisionReason, RecordDecision, SeriesImportMode};

/// A decision a person took for this occurrence (step 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManualDecision {
    /// "Don't import".
    ManualSkip,
    /// "Don't import" because a participant objected.
    Objection,
}

/// What an opt-out marker does (setting `meetings.rules.opt_out_action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptOutAction {
    /// Import the meeting as private.
    Private,
    /// Do not import it.
    Skip,
}

impl OptOutAction {
    /// Parses the setting's value; anything but `skip` is the safe default, `private`.
    #[must_use]
    pub fn from_setting(value: &str) -> Self {
        if value == "skip" {
            Self::Skip
        } else {
            Self::Private
        }
    }
}

/// What a keyword does to a meeting whose title or description holds it (step 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeywordAction {
    /// Import the meeting as private.
    Private,
    /// Do not import it.
    Skip,
}

/// One entry of `meetings.rules.keywords`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeywordRule {
    /// The word or phrase, matched whole-word and ignoring case.
    pub keyword: String,
    /// What a match does.
    pub action: KeywordAction,
}

/// What the meeting's series says (steps 1 and 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeriesRules {
    /// The series' import mode.
    pub import_mode: SeriesImportMode,
    /// A one-to-one in the series is a standard meeting.
    pub one_on_one_standard: bool,
}

impl Default for SeriesRules {
    fn default() -> Self {
        Self {
            import_mode: SeriesImportMode::Default,
            one_on_one_standard: false,
        }
    }
}

/// An invitee of the calendar event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invitee {
    /// Whether the invitee is a workspace person.
    pub internal: bool,
    /// Whether the invitee declined.
    pub declined: bool,
}

/// Facts only the synced calendar event can give (steps 2 and 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarFacts {
    /// The event's visibility is `private` or `confidential`.
    pub private: bool,
    /// Some copy of the event carries an opt-out marker in its title or description (checked
    /// when the event arrived, so the description itself is not kept).
    pub opt_out_marker: bool,
    /// The invitees with their responses (rooms excluded by the caller).
    pub invitees: Vec<Invitee>,
}

/// The settings the rules read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleSettings {
    /// Markers searched in the title and description, ignoring case.
    pub opt_out_markers: Vec<String>,
    /// What a marker does.
    pub opt_out_action: OptOutAction,
    /// Whether meetings hosted outside the company are imported.
    pub import_hosted_by_others: bool,
    /// The keyword rules of step 5, in order.
    pub keywords: Vec<KeywordRule>,
}

/// Everything `decide` looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleInputs {
    /// A manual decision on this occurrence.
    pub manual: Option<ManualDecision>,
    /// The meeting title.
    pub title: Option<String>,
    /// The calendar description.
    pub description: Option<String>,
    /// One entry per human participant (rooms excluded): whether they are internal.
    pub humans_internal: Vec<bool>,
    /// Whether a workspace person organised the meeting.
    pub hosted_by_us: bool,
    /// Calendar facts, when the calendar event is known.
    pub calendar: Option<CalendarFacts>,
    /// The meeting's series settings (the default when it has no series).
    pub series: SeriesRules,
    /// The rule settings.
    pub settings: RuleSettings,
}

/// The outcome: a decision and, unless it is a plain import, its reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// What to do with the note.
    pub decision: RecordDecision,
    /// Why, for every outcome other than a plain import.
    pub reason: Option<DecisionReason>,
}

const fn outcome(decision: RecordDecision, reason: DecisionReason) -> Decision {
    Decision {
        decision,
        reason: Some(reason),
    }
}

fn has_marker(inputs: &RuleInputs) -> bool {
    let haystack = [inputs.title.as_deref(), inputs.description.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    inputs.settings.opt_out_markers.iter().any(|marker| {
        let marker = marker.trim().to_lowercase();
        !marker.is_empty() && haystack.contains(&marker)
    })
}

/// Whether `needle` occurs in `haystack` as a whole word: the characters around the match are
/// not letters or digits, unless the needle itself begins or ends with a non-word character.
/// Both are lower case.
fn contains_word(haystack: &str, needle: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let (Some(first), Some(last)) = (needle.chars().next(), needle.chars().next_back()) else {
        return false;
    };
    haystack.match_indices(needle).any(|(at, found)| {
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + found.len()..].chars().next();
        !(word(first) && before.is_some_and(word)) && !(word(last) && after.is_some_and(word))
    })
}

/// The first keyword rule whose word is in the title or the description (step 5).
fn keyword_action(inputs: &RuleInputs) -> Option<KeywordAction> {
    let title = inputs.title.as_deref().unwrap_or_default().to_lowercase();
    let description = inputs
        .description
        .as_deref()
        .unwrap_or_default()
        .to_lowercase();
    inputs.settings.keywords.iter().find_map(|rule| {
        let word = rule.keyword.trim().to_lowercase();
        (contains_word(&title, &word) || contains_word(&description, &word)).then_some(rule.action)
    })
}

/// Applies the rules in order; the first that matches decides.
#[must_use]
pub fn decide(inputs: &RuleInputs) -> Decision {
    // 1. A manual decision on the occurrence.
    match inputs.manual {
        Some(ManualDecision::ManualSkip) => {
            return outcome(RecordDecision::Skip, DecisionReason::ManualSkip);
        }
        Some(ManualDecision::Objection) => {
            return outcome(RecordDecision::Skip, DecisionReason::Objection);
        }
        None => {}
    }
    // 1. The series of the occurrence (it can only make the meeting stricter).
    match inputs.series.import_mode {
        SeriesImportMode::Skip => {
            return outcome(RecordDecision::Skip, DecisionReason::SeriesRule);
        }
        SeriesImportMode::Private => {
            return outcome(RecordDecision::ImportPrivate, DecisionReason::SeriesRule);
        }
        SeriesImportMode::Default => {}
    }
    // 2. A private or confidential calendar event.
    if inputs.calendar.as_ref().is_some_and(|c| c.private) {
        return outcome(RecordDecision::ImportPrivate, DecisionReason::PrivateEvent);
    }
    // 3. An opt-out marker in the title or description.
    if has_marker(inputs) || inputs.calendar.as_ref().is_some_and(|c| c.opt_out_marker) {
        let decision = match inputs.settings.opt_out_action {
            OptOutAction::Private => RecordDecision::ImportPrivate,
            OptOutAction::Skip => RecordDecision::Skip,
        };
        return outcome(decision, DecisionReason::OptOutMarker);
    }
    // 4. An internal one-to-one: exactly two human participants, both internal, unless the
    // series says its one-to-ones are standard meetings.
    if !inputs.series.one_on_one_standard
        && inputs.humans_internal.len() == 2
        && inputs.humans_internal.iter().all(|i| *i)
    {
        return outcome(RecordDecision::ImportPrivate, DecisionReason::OneOnOne);
    }
    // 5. A keyword in the title or description.
    if let Some(action) = keyword_action(inputs) {
        let decision = match action {
            KeywordAction::Private => RecordDecision::ImportPrivate,
            KeywordAction::Skip => RecordDecision::Skip,
        };
        return outcome(decision, DecisionReason::KeywordRule);
    }
    // 6. Every internal invitee declined (needs at least one internal invitee).
    if let Some(calendar) = &inputs.calendar {
        let mut internal = calendar.invitees.iter().filter(|i| i.internal).peekable();
        if internal.peek().is_some() && internal.all(|i| i.declined) {
            return outcome(RecordDecision::Skip, DecisionReason::Declined);
        }
    }
    // 7. Hosted outside the company while importing those is off.
    if !inputs.hosted_by_us && !inputs.settings.import_hosted_by_others {
        return outcome(RecordDecision::Skip, DecisionReason::HostedByOthers);
    }
    // 8. The standard import.
    Decision {
        decision: RecordDecision::Import,
        reason: None,
    }
}
