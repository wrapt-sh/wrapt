//! The Pass A and Pass B inputs as text: pure renderers over plain facts (ADR-0043 "Input
//! layout"). The workflow loads the facts; nothing here touches the database.

use jiff::civil::Date;

/// What the header says of the meeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderFacts {
    /// `M-41`.
    pub key: String,
    /// The title.
    pub title: String,
    /// The local date and time with the zone name, for resolving "by Friday".
    pub local_when: String,
    /// `meet`, `zoom`, `other` or `unknown`.
    pub platform: String,
    /// `internal` or `external`.
    pub kind: String,
}

/// An open item of the previous occurrence as Pass A is told of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviousItemFacts {
    /// The action item id the model answers with.
    pub id: String,
    /// The text.
    pub text: String,
    /// The owner's name, when known.
    pub owner: Option<String>,
    /// The task and its state, `T-12 (open)`, when there is one.
    pub task: Option<String>,
}

/// One row of the participants table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParticipantFacts {
    /// `p1`.
    pub id: String,
    /// The display name.
    pub name: String,
    /// Whether a workspace person.
    pub internal: bool,
    /// `@handle` of a workspace person.
    pub handle: Option<String>,
    /// `organiser`, `invitee` or `attendee`.
    pub role: String,
}

/// Who spoke a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Speaker {
    /// A participant id, `p2`.
    Participant(String),
    /// A speaker that is not in the table, by name or label.
    Named(String),
}

/// One transcript line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineFacts {
    /// The segment number from 0.
    pub seq: i64,
    /// Offset from the transcript start.
    pub start_ms: i64,
    /// The speaker.
    pub speaker: Speaker,
    /// The text.
    pub text: String,
}

/// `s0012` for segment number 11: ids count from 1.
#[must_use]
pub fn segment_id(seq: i64) -> String {
    format!("s{:04}", seq + 1)
}

/// The segment number of `s0012` (11), `None` for anything else.
#[must_use]
pub fn parse_segment_id(id: &str) -> Option<i64> {
    let digits = id.trim().strip_prefix('s')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 1)
        .map(|n| n - 1)
}

/// `mm:ss`, or `h:mm:ss` from one hour on.
#[must_use]
pub fn clock(ms: i64) -> String {
    let total = ms.max(0) / 1000;
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Text that cannot break out of the data fences or fake a transcript line: tag-like openers of
/// our own fences are defused and line breaks become spaces.
#[must_use]
pub fn defuse(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::with_capacity(flat.len());
    let lower = flat.to_ascii_lowercase();
    let mut i = 0;
    while i < flat.len() {
        if lower[i..].starts_with("</transcript") || lower[i..].starts_with("<transcript") {
            out.push('\u{2039}');
            i += 1;
        } else {
            let Some(c) = flat[i..].chars().next() else {
                break;
            };
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// The meeting header lines.
#[must_use]
pub fn render_header(h: &HeaderFacts) -> String {
    format!(
        "Meeting: {} \"{}\"\nWhen (local): {}\nPlatform: {}\nKind: {}",
        h.key,
        defuse(&h.title),
        h.local_when,
        h.platform,
        h.kind
    )
}

/// The participants table rows, `p1 | Ada Example | internal | @ada | organiser`.
#[must_use]
pub fn render_participants(rows: &[ParticipantFacts]) -> String {
    if rows.is_empty() {
        return "(none known)".to_owned();
    }
    rows.iter()
        .map(|p| {
            format!(
                "{} | {} | {} | {} | {}",
                p.id,
                defuse(&p.name),
                if p.internal { "internal" } else { "external" },
                p.handle.as_deref().unwrap_or("\u{2013}"),
                p.role
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The linked-entities context lines, `AB-14 "Pricing test"`.
#[must_use]
pub fn render_context(linked: &[(String, String)]) -> String {
    if linked.is_empty() {
        return "(none)".to_owned();
    }
    linked
        .iter()
        .map(|(key, title)| format!("{key} \"{}\"", defuse(title)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The previous occurrence's open items, `id | text | owner | task`.
#[must_use]
pub fn render_previous_items(items: &[PreviousItemFacts]) -> String {
    if items.is_empty() {
        return "(none)".to_owned();
    }
    items
        .iter()
        .map(|i| {
            format!(
                "{} | {} | {} | {}",
                i.id,
                defuse(&i.text),
                i.owner
                    .as_deref()
                    .map_or_else(|| "\u{2013}".to_owned(), defuse),
                i.task.as_deref().unwrap_or("\u{2013}")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One line per segment, `[s0012 00:31 p2] text`.
#[must_use]
pub fn render_transcript(lines: &[LineFacts]) -> String {
    lines
        .iter()
        .map(|l| {
            let who = match &l.speaker {
                Speaker::Participant(id) => id.clone(),
                Speaker::Named(name) => format!("~{}", defuse(name).replace([']', '['], "")),
            };
            format!(
                "[{} {} {}] {}",
                segment_id(l.seq),
                clock(l.start_ms),
                who,
                defuse(&l.text)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text appended to a retry: the validator's errors, so the model corrects them.
#[must_use]
pub fn render_retry(errors: &[String]) -> String {
    if errors.is_empty() {
        return String::new();
    }
    let list = errors
        .iter()
        .map(|e| format!("- {e}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "\nYour previous answer was rejected for these reasons. Return a corrected answer:\n{list}\n"
    )
}

/// The local date of an instant in the zone named `zone`, UTC when the zone is unknown, as the
/// header's "when" line, and the civil date for validating due dates.
#[must_use]
pub fn local_when(at: jiff::Timestamp, zone: Option<&str>) -> (String, Date, String) {
    let tz = zone
        .and_then(|z| jiff::tz::TimeZone::get(z).ok())
        .unwrap_or(jiff::tz::TimeZone::UTC);
    let name = tz.iana_name().unwrap_or("UTC").to_owned();
    let zoned = at.to_zoned(tz);
    let date = zoned.date();
    let text = format!(
        "{} {} {:02}:{:02} {}",
        date,
        weekday(date),
        zoned.hour(),
        zoned.minute(),
        name
    );
    (text, date, name)
}

fn weekday(date: Date) -> &'static str {
    use jiff::civil::Weekday::{Friday, Monday, Saturday, Sunday, Thursday, Tuesday, Wednesday};
    match date.weekday() {
        Monday => "Monday",
        Tuesday => "Tuesday",
        Wednesday => "Wednesday",
        Thursday => "Thursday",
        Friday => "Friday",
        Saturday => "Saturday",
        Sunday => "Sunday",
    }
}

/// The slug of a free topic name: lower case ASCII letters and digits joined by single hyphens,
/// at most 60 characters. Names without a letter or digit have no slug.
#[must_use]
pub fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    slug.chars()
        .take(60)
        .collect::<String>()
        .trim_end_matches('-')
        .to_owned()
}
