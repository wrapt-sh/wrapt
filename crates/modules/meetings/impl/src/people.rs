//! Internal people, meeting kind and category, and the meeting owner (plan D8, ADR-0046).

use unicode_normalization::UnicodeNormalization;
use wrapt_core::id::UserId;
use wrapt_meetings_api::{MeetingCategory, MeetingKind};

/// How a person relates to the meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParticipantRole {
    /// The calendar organiser.
    Organiser,
    /// Invited by the calendar event.
    Invitee,
    /// Named by the note or the transcript only.
    Attendee,
}

/// A calendar response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    /// Accepted.
    Accepted,
    /// Declined.
    Declined,
    /// Tentative.
    Tentative,
    /// No answer yet.
    NeedsAction,
    /// Unknown (not from a calendar).
    Unknown,
}

/// A participant as the pure functions see one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    /// The lower-cased email, when known.
    pub email: Option<String>,
    /// The display name.
    pub display_name: String,
    /// The workspace user, when the email matched one.
    pub user_id: Option<UserId>,
    /// Whether the email is in a workspace domain.
    pub internal: bool,
    /// Whether this is a room or other resource.
    pub is_room: bool,
    /// The role in the meeting.
    pub role: ParticipantRole,
    /// The calendar response.
    pub response: Response,
    /// The position in the invitation list (0 is first).
    pub invite_order: usize,
}

/// Whether `email` is in one of the workspace `domains`: the domain matches exactly, ignoring
/// case; subdomains and look-alikes are external.
#[must_use]
pub fn is_internal_email(email: &str, domains: &[String]) -> bool {
    let email = email.trim().to_lowercase();
    email.rsplit_once('@').is_some_and(|(local, domain)| {
        !local.is_empty() && domains.iter().any(|d| d.trim().to_lowercase() == domain)
    })
}

/// Whether an address is a room: a Google resource address, or flagged `resource` by the
/// calendar.
#[must_use]
pub fn is_room_address(email: Option<&str>, resource_flag: bool) -> bool {
    resource_flag
        || email.is_some_and(|e| {
            e.trim()
                .to_lowercase()
                .ends_with("@resource.calendar.google.com")
        })
}

fn humans(people: &[Person]) -> impl Iterator<Item = &Person> {
    people.iter().filter(|p| !p.is_room)
}

/// External when any human participant (rooms excluded) is outside the workspace.
#[must_use]
pub fn meeting_kind(people: &[Person]) -> MeetingKind {
    if humans(people).any(|p| !p.internal) {
        MeetingKind::External
    } else {
        MeetingKind::Internal
    }
}

/// The category: a manual value is kept; external meetings are `unknown` until CRM matching;
/// internal ones are `company_wide` (every active staff user is a participant), `one_on_one`
/// (exactly two internal humans) or `team`.
#[must_use]
pub fn category(
    kind: MeetingKind,
    people: &[Person],
    staff: &[UserId],
    manual: Option<MeetingCategory>,
) -> MeetingCategory {
    if let Some(manual) = manual {
        return manual;
    }
    if kind == MeetingKind::External {
        return MeetingCategory::Unknown;
    }
    let present: Vec<UserId> = humans(people).filter_map(|p| p.user_id).collect();
    if !staff.is_empty() && staff.iter().all(|s| present.contains(s)) {
        return MeetingCategory::CompanyWide;
    }
    if humans(people).filter(|p| p.internal).count() == 2 {
        return MeetingCategory::OneOnOne;
    }
    MeetingCategory::Team
}

/// The category a re-sync keeps for an external meeting: what CRM matching gave it (a company
/// relationship, or `candidate`). Everything else is what [`category`] says.
#[must_use]
pub fn keep_crm_category(
    kind: MeetingKind,
    stored: &str,
    computed: MeetingCategory,
) -> MeetingCategory {
    match (kind, MeetingCategory::parse(stored)) {
        (
            MeetingKind::External,
            Some(
                kept @ (MeetingCategory::Candidate
                | MeetingCategory::Customer
                | MeetingCategory::Prospect
                | MeetingCategory::Partner
                | MeetingCategory::Vendor
                | MeetingCategory::Investor
                | MeetingCategory::Other),
            ),
        ) => kept,
        _ => computed,
    }
}

/// The internal person accountable for the meeting: the internal organiser, else the primary
/// note's owner, else the earliest-invited internal invitee who accepted.
#[must_use]
pub fn meeting_owner(people: &[Person], note_owner: Option<UserId>) -> Option<UserId> {
    humans(people)
        .find(|p| p.role == ParticipantRole::Organiser && p.internal && p.user_id.is_some())
        .and_then(|p| p.user_id)
        .or(note_owner)
        .or_else(|| {
            humans(people)
                .filter(|p| p.internal && p.response == Response::Accepted && p.user_id.is_some())
                .min_by_key(|p| p.invite_order)
                .and_then(|p| p.user_id)
        })
}

/// Normalises a display name for matching: Unicode decomposition without combining marks,
/// lower case, every run of non-alphanumerics as one space.
#[must_use]
pub fn normalise_name(name: &str) -> String {
    let folded: String = name
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}
