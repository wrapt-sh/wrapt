//! Slug rules (CMP-FR-01): `[a-z0-9-]`, 3 to 40 characters, unique; derived from the name when
//! not sent; locked once a tracked link exists or the campaign has left draft and planned.

use wrapt_campaigns_api::CampaignStatus;

/// The shortest and longest slug.
pub(crate) const MIN: usize = 3;
pub(crate) const MAX: usize = 40;

/// Whether `s` is a valid slug.
pub(crate) fn valid(s: &str) -> bool {
    (MIN..=MAX).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A slug from a name: ASCII letters and digits, lowercased, other runs collapsed to one hyphen,
/// at most 40 characters and at least 3 (short names are padded with `-campaign`).
pub(crate) fn derive(name: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(ch.to_ascii_lowercase());
        } else {
            gap = true;
        }
    }
    out.truncate(MAX);
    let mut out = out.trim_end_matches('-').to_owned();
    if out.is_empty() {
        return "campaign".to_owned();
    }
    if out.len() < MIN {
        out.push_str("-campaign");
    }
    out
}

/// The `n`-th candidate for a derived slug: `base`, `base-2`, `base-3`, within the length limit.
pub(crate) fn candidate(base: &str, n: u32) -> String {
    if n <= 1 {
        return base.to_owned();
    }
    let suffix = format!("-{n}");
    let keep = MAX.saturating_sub(suffix.len());
    let mut head = base.to_owned();
    head.truncate(keep);
    format!("{}{suffix}", head.trim_end_matches('-'))
}

/// Whether the slug can no longer change.
pub(crate) fn locked(status: CampaignStatus, has_tracked_link: bool) -> bool {
    has_tracked_link || !matches!(status, CampaignStatus::Draft | CampaignStatus::Planned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validity_is_charset_and_length() {
        for ok in ["abc", "spring-webinar-2026", "a1-", &"a".repeat(40)] {
            assert!(valid(ok), "{ok}");
        }
        for bad in ["", "ab", "Abc", "a_b", "a b", "ünï", &"a".repeat(41)] {
            assert!(!valid(bad), "{bad}");
        }
    }

    #[test]
    fn derived_slugs_are_valid_for_awkward_names() {
        for (name, want) in [
            ("Spring Webinar 2026", "spring-webinar-2026"),
            ("  --Launch!!  Day--  ", "launch-day"),
            ("Ünïcode Café", "n-code-caf"),
            ("QA", "qa-campaign"),
            ("", "campaign"),
            ("!!!", "campaign"),
        ] {
            let s = derive(name);
            assert_eq!(s, want, "{name}");
            assert!(valid(&s), "{s}");
        }
        let long = derive(&"word ".repeat(30));
        assert!(valid(&long) && long.len() <= MAX, "{long}");
        assert!(!long.ends_with('-'));
    }

    #[test]
    fn candidates_count_up_within_the_limit() {
        assert_eq!(candidate("spring", 1), "spring");
        assert_eq!(candidate("spring", 2), "spring-2");
        assert_eq!(candidate("spring", 13), "spring-13");
        let long = "a".repeat(40);
        let c = candidate(&long, 12);
        assert_eq!(c.len(), 40);
        assert!(c.ends_with("-12") && valid(&c));
    }

    #[test]
    fn the_slug_locks_with_a_link_or_after_planning() {
        use CampaignStatus as S;
        for s in [S::Draft, S::Planned] {
            assert!(!locked(s, false));
            assert!(locked(s, true));
        }
        for s in [
            S::Live,
            S::Paused,
            S::Stopped,
            S::Completed,
            S::Measuring,
            S::Closed,
        ] {
            assert!(locked(s, false), "{s}");
        }
    }
}
