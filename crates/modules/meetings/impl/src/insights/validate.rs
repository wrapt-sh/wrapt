//! Server-side validation of Pass A's output (ADR-0043, plan D9). Pure: the caller resolves the
//! entity keys first and passes the ones that resolve and are visible to the meeting's ACL.

use std::collections::BTreeSet;

use jiff::ToSpan;
use jiff::civil::Date;

use super::output::InsightsOutput;
use super::prompt::parse_segment_id;

/// What validation knows about the meeting.
#[derive(Debug, Clone)]
pub struct Expect {
    /// How many segments the transcript has; ids `s0001` to this one exist.
    pub segments: i64,
    /// The participant ids of the table, `p1`.
    pub participants: BTreeSet<String>,
    /// The meeting's local date: due dates are not before it.
    pub meeting_date: Date,
    /// The keys (upper case) that resolve through the graph and are visible to the meeting.
    pub known_refs: BTreeSet<String>,
    /// The ids (lower case) of the previous occurrence's items Pass A was given.
    pub previous_items: BTreeSet<String>,
}

/// The output with unusable entity keys removed.
#[derive(Debug, Clone, PartialEq)]
pub struct Validated {
    /// The cleaned output.
    pub output: InsightsOutput,
    /// How many entity keys were dropped (unknown, or not visible to the meeting).
    pub dropped_refs: u32,
}

/// The most days a due date may lie after the meeting.
pub const MAX_DUE_DAYS: i32 = 180;

/// The normalised form of an entity key: trimmed and upper-cased.
#[must_use]
pub fn normalise_ref(r: &str) -> String {
    r.trim().to_ascii_uppercase()
}

/// Every entity key the output names, normalised and sorted.
#[must_use]
pub fn collect_refs(out: &InsightsOutput) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    for r in out
        .decisions
        .iter()
        .flat_map(|d| &d.refs)
        .chain(out.action_items.iter().flat_map(|a| &a.refs))
        .chain(out.mentions.iter().map(|m| &m.reference))
    {
        let r = normalise_ref(r);
        if !r.is_empty() {
            all.insert(r);
        }
    }
    all
}

fn check_evidence(path: &str, ids: &[String], expect: &Expect, errors: &mut Vec<String>) {
    if ids.is_empty() {
        errors.push(format!("{path}: evidence must name at least one segment"));
    }
    for id in ids {
        match parse_segment_id(id) {
            Some(seq) if seq < expect.segments => {}
            _ => errors.push(format!("{path}: unknown segment id {}", shown(id))),
        }
    }
}

/// A short, quote-free rendering of a model-supplied token for an error line.
fn shown(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(24)
        .collect()
}

fn keep_refs(refs: &[String], expect: &Expect, dropped: &mut u32) -> Vec<String> {
    let mut kept = Vec::new();
    for r in refs {
        let r = normalise_ref(r);
        if expect.known_refs.contains(&r) {
            if !kept.contains(&r) {
                kept.push(r);
            }
        } else {
            *dropped += 1;
        }
    }
    kept
}

/// Checks `out` against `expect`. Unknown or invisible entity keys are dropped and counted;
/// every other problem is returned as one line each.
///
/// # Errors
/// The list of problems: unknown segment ids, owners that are not participants, due dates
/// outside the meeting date and 180 days after it, chapter starts that do not increase from the
/// first segment, and empty texts.
pub fn validate(out: &InsightsOutput, expect: &Expect) -> Result<Validated, Vec<String>> {
    let mut errors = Vec::new();
    let mut dropped = 0_u32;
    let mut clean = out.clone();

    let mut previous: Option<i64> = None;
    for (i, c) in out.chapters.iter().enumerate() {
        let path = format!("chapters[{i}]");
        if c.title.trim().is_empty() {
            errors.push(format!("{path}: title is empty"));
        }
        match parse_segment_id(&c.start_segment) {
            Some(seq) if seq < expect.segments => {
                if i == 0 && seq != 0 {
                    errors.push(format!("{path}: the first chapter must start at s0001"));
                }
                if previous.is_some_and(|p| seq <= p) {
                    errors.push(format!("{path}: chapter starts must increase"));
                }
                previous = Some(seq);
            }
            _ => errors.push(format!(
                "{path}: unknown segment id {}",
                shown(&c.start_segment)
            )),
        }
    }

    for (i, d) in out.decisions.iter().enumerate() {
        let path = format!("decisions[{i}]");
        if d.text.trim().is_empty() {
            errors.push(format!("{path}: text is empty"));
        }
        check_evidence(&path, &d.evidence, expect, &mut errors);
        clean.decisions[i].refs = keep_refs(&d.refs, expect, &mut dropped);
    }

    let latest = expect.meeting_date.checked_add(MAX_DUE_DAYS.days()).ok();
    for (i, a) in out.action_items.iter().enumerate() {
        let path = format!("action_items[{i}]");
        if a.text.trim().is_empty() {
            errors.push(format!("{path}: text is empty"));
        }
        check_evidence(&path, &a.evidence, expect, &mut errors);
        if let Some(owner) = &a.owner {
            let id = owner.participant.trim().to_ascii_lowercase();
            if !expect.participants.contains(&id) {
                errors.push(format!(
                    "{path}.owner: {} is not a participant",
                    shown(&owner.participant)
                ));
            }
        }
        if let Some(raw) = a.due.as_ref().and_then(|d| d.date.as_deref()) {
            match raw.trim().parse::<Date>() {
                Ok(date) => {
                    if date < expect.meeting_date || latest.is_some_and(|l| date > l) {
                        errors.push(format!(
                            "{path}.due: {} must fall between the meeting date and {MAX_DUE_DAYS} days after it",
                            shown(raw)
                        ));
                    }
                }
                Err(_) => errors.push(format!("{path}.due: {} is not an ISO date", shown(raw))),
            }
        }
        if let Some(c) = a.owner.as_ref().and_then(|o| o.confidence)
            && !(0.0..=1.0).contains(&c)
        {
            errors.push(format!("{path}.owner: confidence must be between 0 and 1"));
        }
        clean.action_items[i].refs = keep_refs(&a.refs, expect, &mut dropped);
    }

    // Carried-over items: only the ids Pass A was given, each once.
    let mut carried: Vec<super::output::CarriedOut> = Vec::new();
    for (i, c) in out.carried_over.iter().enumerate() {
        let id = c.previous_action_item_id.trim().to_ascii_lowercase();
        if !expect.previous_items.contains(&id)
            || carried
                .iter()
                .any(|k| k.previous_action_item_id.eq_ignore_ascii_case(&id))
        {
            continue;
        }
        let path = format!("carried_over[{i}]");
        for e in &c.evidence {
            match parse_segment_id(e) {
                Some(seq) if seq < expect.segments => {}
                _ => errors.push(format!("{path}: unknown segment id {}", shown(e))),
            }
        }
        let mut kept = c.clone();
        kept.previous_action_item_id = id;
        carried.push(kept);
    }
    clean.carried_over = carried;

    let mut mentions = Vec::new();
    for (i, m) in out.mentions.iter().enumerate() {
        check_evidence(&format!("mentions[{i}]"), &m.evidence, expect, &mut errors);
        let r = normalise_ref(&m.reference);
        if expect.known_refs.contains(&r) {
            let mut kept = m.clone();
            kept.reference = r;
            mentions.push(kept);
        } else {
            dropped += 1;
        }
    }
    clean.mentions = mentions;

    if errors.is_empty() {
        Ok(Validated {
            output: clean,
            dropped_refs: dropped,
        })
    } else {
        errors.truncate(40);
        Err(errors)
    }
}
