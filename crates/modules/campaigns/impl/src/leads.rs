//! Lead rules (plan CM3a decisions 4, 5 and 17, ADR-0105 "How totals reconcile"): the answer
//! normalisation and routing, what a touch event writes, when a retraction or an erasure blocks
//! a write, and the totals shown to people computed from the lead list. All pure.

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;
use wrapt_campaigns_api::{Basis, LeadModel};
use wrapt_core::Timestamp;

/// The longest stored answer, in characters (`self_report_alias.answer`).
pub(crate) const MAX_ANSWER_CHARS: usize = 200;

fn email_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-' | '@')
}

/// Replaces every email address in `text` with `[email]`.
pub(crate) fn redact_emails(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.is_empty() {
            return;
        }
        let core = run.trim_end_matches('.');
        let tail = &run[core.len()..];
        let looks_like_email = core.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        });
        if looks_like_email {
            out.push_str("[email]");
            out.push_str(tail);
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in text.chars() {
        if email_char(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// The normal form of a self-reported answer or alias: emails become `[email]`, then trimmed,
/// lowercase, with runs of whitespace collapsed, and at most [`MAX_ANSWER_CHARS`] characters.
/// `None` when nothing is left.
pub(crate) fn normalize_answer(raw: &str) -> Option<String> {
    let redacted = redact_emails(raw);
    let collapsed = redacted
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let capped: String = collapsed.chars().take(MAX_ANSWER_CHARS).collect();
    let capped = capped.trim_end().to_owned();
    (!capped.is_empty()).then_some(capped)
}

/// Where an answer goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Route {
    /// An alias of these campaigns (`self_reported` basis).
    Alias(Vec<Uuid>),
    /// The code of a tracked link of this campaign (`code` basis).
    Code(Uuid),
    /// Nothing matches: the unmapped queue.
    Unmapped,
}

/// Routes a normalised answer: an alias wins over a tracked link code; a code matches the whole
/// answer.
pub(crate) fn route_answer(
    answer: &str,
    aliases: &[(String, Uuid)],
    codes: &[(String, Uuid)],
) -> Route {
    let by_alias: Vec<Uuid> = aliases
        .iter()
        .filter(|(a, _)| a == answer)
        .map(|(_, c)| *c)
        .collect();
    if !by_alias.is_empty() {
        return Route::Alias(by_alias);
    }
    codes
        .iter()
        .find(|(code, _)| code.eq_ignore_ascii_case(answer))
        .map_or(Route::Unmapped, |(_, c)| Route::Code(*c))
}

/// One touch of a `crm.person.touch_recorded` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TouchIn {
    /// The UTM campaign slug, when the touch had one.
    pub(crate) campaign: Option<String>,
    /// When it happened.
    pub(crate) at: Option<Timestamp>,
}

/// What a touch event writes for one campaign.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TouchEffect {
    /// The models the touch credits, in a stable order.
    pub(crate) models: Vec<LeadModel>,
    /// When the credited first touch happened.
    pub(crate) first_touch_at: Option<Timestamp>,
    /// When the credited last touch happened.
    pub(crate) last_touch_at: Option<Timestamp>,
}

fn same_slug(touch: Option<&TouchIn>, slug: &str) -> bool {
    touch
        .and_then(|t| t.campaign.as_deref())
        .is_some_and(|c| c.trim().eq_ignore_ascii_case(slug))
}

/// The effect of a touch event on a campaign with `slug` (case-insensitive): a first touch of the
/// campaign credits `sourced`, a last touch of the campaign (a touch with a campaign is never
/// direct) credits `last_non_direct`, both on the same row. `None` when neither touch is the
/// campaign's.
pub(crate) fn touch_effect(
    slug: &str,
    first: Option<&TouchIn>,
    last: Option<&TouchIn>,
) -> Option<TouchEffect> {
    let is_first = same_slug(first, slug);
    let is_last = same_slug(last, slug);
    if !is_first && !is_last {
        return None;
    }
    let mut models = Vec::new();
    if is_first {
        models.push(LeadModel::Sourced);
    }
    if is_last {
        models.push(LeadModel::LastNonDirect);
    }
    Some(TouchEffect {
        models,
        first_touch_at: first.filter(|_| is_first).and_then(|t| t.at),
        last_touch_at: last.filter(|_| is_last).and_then(|t| t.at),
    })
}

/// An existing `lead_link` row of the same campaign and person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RowState {
    pub(crate) basis: Basis,
    pub(crate) retracted: bool,
}

/// What an automatic write does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteDecision {
    /// Add a row.
    Insert,
    /// Merge into the active row.
    UpdateActive,
    /// A retraction blocks a new row; the suppression survives replay.
    Suppressed,
    /// The person is erased: write nothing.
    Erased,
}

/// Decides an automatic write (touch, code or self-reported) of `basis` given the rows that
/// exist for the campaign and person. An active row is updated; otherwise a retracted row of the
/// same basis suppresses; an erased person never gets a row.
pub(crate) fn write_decision(erased: bool, rows: &[RowState], basis: Basis) -> WriteDecision {
    if erased {
        return WriteDecision::Erased;
    }
    let same = || rows.iter().filter(|r| r.basis == basis);
    if same().any(|r| !r.retracted) {
        WriteDecision::UpdateActive
    } else if same().any(|r| r.retracted) {
        WriteDecision::Suppressed
    } else {
        WriteDecision::Insert
    }
}

/// One person the analytics membership read returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TouchedIn {
    /// The CRM person key; `None` when the CRM holds no person.
    pub(crate) person_key: Option<String>,
    pub(crate) sourced: bool,
    pub(crate) influenced: bool,
    pub(crate) last_non_direct: bool,
}

/// One `lead_link` row, as the totals need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkIn {
    pub(crate) person_key: String,
    pub(crate) basis: Basis,
    pub(crate) retracted: bool,
}

/// The totals shown beside the lead list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    pub(crate) sourced: i64,
    pub(crate) influenced: i64,
    pub(crate) last_non_direct: i64,
    /// People linked by evidence (manual, answer, code, import) who are not in the tracked set:
    /// shown beside the model counts, never merged into them.
    pub(crate) also_linked: i64,
    /// Tracked persons without a CRM person; counted in the model figures, never linkable.
    pub(crate) no_crm_person: i64,
    /// The lead-list size: tracked people with a CRM key plus the also-linked, each once.
    pub(crate) leads: i64,
}

/// Computes the totals from the tracked persons and the lead rows. A tracked person whose
/// `touch` row is retracted (and has no active one) is removed from the model figures; a person
/// who is tracked is never also counted as also-linked.
pub(crate) fn totals(touched: &[TouchedIn], links: &[LinkIn]) -> Totals {
    let touch_retracted: BTreeSet<&str> = links
        .iter()
        .filter(|l| l.basis == Basis::Touch && l.retracted)
        .map(|l| l.person_key.as_str())
        .collect();
    let touch_active: BTreeSet<&str> = links
        .iter()
        .filter(|l| l.basis == Basis::Touch && !l.retracted)
        .map(|l| l.person_key.as_str())
        .collect();
    let mut t = Totals::default();
    // Two analytics persons may share a CRM key: one person, flags united.
    let mut keyed: BTreeMap<&str, (bool, bool, bool)> = BTreeMap::new();
    for p in touched {
        match p.person_key.as_deref() {
            None => {
                t.no_crm_person += 1;
                t.sourced += i64::from(p.sourced);
                t.influenced += i64::from(p.influenced);
                t.last_non_direct += i64::from(p.last_non_direct);
            }
            Some(key) => {
                if touch_retracted.contains(key) && !touch_active.contains(key) {
                    continue;
                }
                let e = keyed.entry(key).or_default();
                e.0 |= p.sourced;
                e.1 |= p.influenced;
                e.2 |= p.last_non_direct;
            }
        }
    }
    for (s, i, l) in keyed.values() {
        t.sourced += i64::from(*s);
        t.influenced += i64::from(*i);
        t.last_non_direct += i64::from(*l);
    }
    let linked: BTreeSet<&str> = links
        .iter()
        .filter(|l| !l.retracted)
        .map(|l| l.person_key.as_str())
        .filter(|k| !keyed.contains_key(k))
        .collect();
    t.also_linked = i64::try_from(linked.len()).unwrap_or(i64::MAX);
    t.leads = i64::try_from(keyed.len()).unwrap_or(i64::MAX) + t.also_linked;
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("  Podcast   Episode 12 ", Some("podcast episode 12"))]
    #[case(
        "From a friend: Ana@Example.COM, said so",
        Some("from a friend: [email], said so")
    )]
    #[case("mail me.x@mail.example.", Some("mail [email]."))]
    #[case("a@b", Some("a@b"))]
    #[case("@handle", Some("@handle"))]
    #[case("   \n\t ", None)]
    #[case("", None)]
    fn answers_are_normalised(#[case] raw: &str, #[case] expected: Option<&str>) {
        assert_eq!(normalize_answer(raw).as_deref(), expected);
    }

    #[test]
    fn an_answer_is_capped_and_redaction_precedes_lowercasing() {
        let long = "x".repeat(500);
        assert_eq!(
            normalize_answer(&long).unwrap().chars().count(),
            MAX_ANSWER_CHARS
        );
        assert!(
            !normalize_answer("Q.R@Corp.Example")
                .unwrap()
                .contains("corp")
        );
    }

    #[test]
    fn answers_route_to_alias_then_code_then_queue() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let aliases = vec![("podcast".to_owned(), a)];
        let codes = vec![("spring24".to_owned(), b), ("podcast".to_owned(), b)];
        assert_eq!(
            route_answer("podcast", &aliases, &codes),
            Route::Alias(vec![a])
        );
        assert_eq!(route_answer("spring24", &aliases, &codes), Route::Code(b));
        assert_eq!(route_answer("SPRING24", &aliases, &codes), Route::Code(b));
        assert_eq!(route_answer("a friend", &aliases, &codes), Route::Unmapped);
    }

    fn touch(campaign: Option<&str>, at: i64) -> TouchIn {
        TouchIn {
            campaign: campaign.map(str::to_owned),
            at: Timestamp::from_microsecond(at * 1_000_000).ok(),
        }
    }

    #[test]
    fn first_and_last_touch_map_to_models_on_one_effect() {
        let f = touch(Some("Spring-Launch"), 100);
        let l = touch(Some("spring-launch"), 200);
        let e = touch_effect("spring-launch", Some(&f), Some(&l)).unwrap();
        assert_eq!(e.models, [LeadModel::Sourced, LeadModel::LastNonDirect]);
        assert_eq!(e.first_touch_at, f.at);
        assert_eq!(e.last_touch_at, l.at);
    }

    #[test]
    fn only_the_touch_that_is_the_campaigns_counts() {
        let f = touch(Some("other"), 100);
        let l = touch(Some("spring-launch"), 200);
        let e = touch_effect("spring-launch", Some(&f), Some(&l)).unwrap();
        assert_eq!(e.models, [LeadModel::LastNonDirect]);
        assert_eq!(e.first_touch_at, None);
        let e = touch_effect("other", Some(&f), Some(&l)).unwrap();
        assert_eq!(e.models, [LeadModel::Sourced]);
        assert!(touch_effect("none-such", Some(&f), Some(&l)).is_none());
        assert!(touch_effect("x", None, None).is_none());
        assert!(touch_effect("x", Some(&touch(None, 1)), None).is_none());
    }

    #[test]
    fn same_slug_twice_in_one_event_is_one_effect() {
        let t = touch(Some("a-b-c"), 5);
        let e = touch_effect("a-b-c", Some(&t), Some(&t)).unwrap();
        assert_eq!(e.models.len(), 2);
    }

    #[test]
    fn retraction_blocks_a_new_row_erasure_blocks_everything() {
        let active = RowState {
            basis: Basis::Touch,
            retracted: false,
        };
        let gone = RowState {
            basis: Basis::Touch,
            retracted: true,
        };
        let other = RowState {
            basis: Basis::Manual,
            retracted: true,
        };
        assert_eq!(
            write_decision(false, &[], Basis::Touch),
            WriteDecision::Insert
        );
        assert_eq!(
            write_decision(false, &[active], Basis::Touch),
            WriteDecision::UpdateActive
        );
        assert_eq!(
            write_decision(false, &[gone], Basis::Touch),
            WriteDecision::Suppressed
        );
        assert_eq!(
            write_decision(false, &[other], Basis::Touch),
            WriteDecision::Insert
        );
        assert_eq!(
            write_decision(false, &[gone, active], Basis::Touch),
            WriteDecision::UpdateActive
        );
        assert_eq!(
            write_decision(true, &[], Basis::Touch),
            WriteDecision::Erased
        );
    }

    fn touched(key: Option<&str>, s: bool, i: bool, l: bool) -> TouchedIn {
        TouchedIn {
            person_key: key.map(str::to_owned),
            sourced: s,
            influenced: i,
            last_non_direct: l,
        }
    }

    fn link(key: &str, basis: Basis, retracted: bool) -> LinkIn {
        LinkIn {
            person_key: key.to_owned(),
            basis,
            retracted,
        }
    }

    #[test]
    fn totals_reconcile_with_the_middle_touch_case() {
        // P-1 sourced and last; P-2 only a middle touch (influenced, not sourced); P-3 last only.
        let t = totals(
            &[
                touched(Some("P-1"), true, true, true),
                touched(Some("P-2"), false, true, false),
                touched(Some("P-3"), false, true, true),
            ],
            &[],
        );
        assert_eq!((t.sourced, t.influenced, t.last_non_direct), (1, 3, 2));
        assert_eq!((t.also_linked, t.no_crm_person, t.leads), (0, 0, 3));
    }

    #[test]
    fn persons_without_a_crm_key_count_in_models_but_are_flagged() {
        let t = totals(
            &[
                touched(None, true, true, true),
                touched(Some("P-1"), true, true, false),
            ],
            &[],
        );
        assert_eq!((t.sourced, t.influenced, t.last_non_direct), (2, 2, 1));
        assert_eq!(t.no_crm_person, 1);
        // Only the keyed person is in the lead list.
        assert_eq!(t.leads, 1);
    }

    #[test]
    fn also_linked_are_never_merged_into_the_model_counts() {
        let t = totals(
            &[touched(Some("P-1"), true, true, true)],
            &[
                link("P-1", Basis::Manual, false),
                link("P-9", Basis::Manual, false),
                link("P-9", Basis::SelfReported, false),
                link("P-8", Basis::Code, true),
            ],
        );
        assert_eq!((t.sourced, t.influenced), (1, 1));
        // P-1 is tracked, so only P-9 is "also linked"; the retracted P-8 is nobody.
        assert_eq!(t.also_linked, 1);
        assert_eq!(t.leads, 2);
    }

    #[test]
    fn a_retracted_touch_removes_the_person_from_the_models() {
        let t = totals(
            &[
                touched(Some("P-1"), true, true, true),
                touched(Some("P-2"), true, true, false),
            ],
            &[
                link("P-1", Basis::Touch, true),
                link("P-2", Basis::Touch, false),
            ],
        );
        assert_eq!((t.sourced, t.influenced, t.last_non_direct), (1, 1, 0));
        assert_eq!(t.leads, 1);
        // A manual link keeps the retracted-touch person on the list as also linked.
        let t = totals(
            &[touched(Some("P-1"), true, true, true)],
            &[
                link("P-1", Basis::Touch, true),
                link("P-1", Basis::Manual, false),
            ],
        );
        assert_eq!((t.sourced, t.also_linked, t.leads), (0, 1, 1));
    }

    #[test]
    fn two_analytics_persons_with_one_key_are_one_lead() {
        let t = totals(
            &[
                touched(Some("P-1"), true, true, false),
                touched(Some("P-1"), false, true, true),
            ],
            &[],
        );
        assert_eq!(
            (t.sourced, t.influenced, t.last_non_direct, t.leads),
            (1, 1, 1, 1)
        );
    }
}
