//! The notification text (ADR-0116 D9). No Tauri types.
//!
//! The body is always generic: an item's body is never shown. The title follows the person's
//! `push_title` setting (OS3i-2): the server applies the setting and the data-class redaction and
//! answers with the finished title (`GET /inbox/items/{id}/notification`), so the desktop only
//! displays a string. When the title cannot be had (any failure, a timeout, a batch, the
//! [`TitlePolicy::Generic`] policy) the title is the generic "Wrapt".

use crate::reconcile::Alert;

/// The longest title the desktop shows, in characters.
pub const MAX_TITLE_CHARS: usize = 120;

const GENERIC_TITLE: &str = "Wrapt";

/// Where a notification's title comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TitlePolicy {
    /// Always "Wrapt". The default and the fallback.
    #[default]
    Generic,
    /// The title the server gave for a single item; "Wrapt" when there is none.
    FromServer,
}

/// What the OS shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub title: String,
    pub body: String,
    /// The instance id: a second notification of the same instance replaces the first.
    pub tag: String,
}

/// A server title made safe to show: control characters removed, trimmed, cut to
/// [`MAX_TITLE_CHARS`]. `None` when nothing is left.
#[must_use]
pub fn clean_title(raw: &str) -> Option<String> {
    let kept: String = raw.chars().filter(|c| !c.is_control()).collect();
    let cut: String = kept.trim().chars().take(MAX_TITLE_CHARS).collect();
    let cut = cut.trim_end();
    (!cut.is_empty()).then(|| cut.to_owned())
}

/// Builds the text. `server_title` is the server's answer for a single alert; it is used only by
/// [`TitlePolicy::FromServer`], and never for a batch (which stands for many items).
#[must_use]
pub fn compose(
    policy: TitlePolicy,
    instance_id: &str,
    alert: &Alert,
    server_title: Option<&str>,
) -> Text {
    let body = match alert {
        Alert::Item(_) => "New activity in Wrapt".to_owned(),
        Alert::Batch { count, .. } => format!("{count} new items in Wrapt"),
    };
    let title = match (policy, alert) {
        (TitlePolicy::FromServer, Alert::Item(_)) => server_title.and_then(clean_title),
        _ => None,
    };
    Text {
        title: title.unwrap_or_else(|| GENERIC_TITLE.to_owned()),
        body,
        tag: instance_id.to_owned(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::reconcile::{Alert, ItemRef};

    fn single(subject: Option<&str>) -> Alert {
        Alert::Item(ItemRef {
            id: "id-1".to_owned(),
            subject_ref: subject.map(str::to_owned),
        })
    }

    #[test]
    fn a_single_item_is_generic() {
        let t = compose(TitlePolicy::Generic, "inst-a", &single(Some("T-1")), None);
        assert_eq!(t.title, "Wrapt");
        assert_eq!(t.body, "New activity in Wrapt");
    }

    #[test]
    fn a_missing_subject_ref_is_the_same_text() {
        let a = compose(TitlePolicy::Generic, "inst-a", &single(None), None);
        let b = compose(TitlePolicy::Generic, "inst-a", &single(Some("D-9")), None);
        assert_eq!(a, b);
    }

    #[test]
    fn a_batch_counts_the_items() {
        let alert = Alert::Batch {
            count: 7,
            last: ItemRef {
                id: "x".to_owned(),
                subject_ref: None,
            },
        };
        let t = compose(TitlePolicy::Generic, "inst-a", &alert, None);
        assert_eq!(t.title, "Wrapt");
        assert_eq!(t.body, "7 new items in Wrapt");
    }

    #[test]
    fn the_tag_is_the_instance_id() {
        let t = compose(TitlePolicy::Generic, "inst-a", &single(None), None);
        assert_eq!(t.tag, "inst-a");
    }

    #[test]
    fn restricted_item_values_never_reach_the_text() {
        // The item title is not even an input; a restricted-class value in the ref or id must
        // not leak either.
        let alert = Alert::Item(ItemRef {
            id: "Salary review for Jane Doe".to_owned(),
            subject_ref: Some("Salary review for Jane Doe".to_owned()),
        });
        let t = compose(TitlePolicy::Generic, "inst-a", &alert, None);
        for text in [&t.title, &t.body] {
            assert!(!text.contains("Salary"));
            assert!(!text.contains("Jane"));
        }
    }

    // ---- OS3i-2: the title follows the person's setting, as the server resolved it

    #[test]
    fn from_server_shows_the_title_the_server_gave_for_a_single_item() {
        let t = compose(
            TitlePolicy::FromServer,
            "inst-a",
            &single(Some("T-1")),
            Some("Fix the login page"),
        );
        assert_eq!(t.title, "Fix the login page");
        assert_eq!(t.body, "New activity in Wrapt", "the body stays generic");
    }

    #[test]
    fn from_server_without_a_title_falls_back_to_wrapt() {
        let t = compose(TitlePolicy::FromServer, "inst-a", &single(None), None);
        assert_eq!(
            t,
            compose(TitlePolicy::Generic, "inst-a", &single(None), None)
        );
        assert_eq!(t.title, "Wrapt");
    }

    #[test]
    fn the_generic_policy_ignores_a_title() {
        let t = compose(
            TitlePolicy::Generic,
            "inst-a",
            &single(None),
            Some("Salary review"),
        );
        assert_eq!(t.title, "Wrapt");
    }

    #[test]
    fn a_batch_stays_generic_even_with_a_title() {
        let alert = Alert::Batch {
            count: 4,
            last: ItemRef {
                id: "x".to_owned(),
                subject_ref: None,
            },
        };
        let t = compose(
            TitlePolicy::FromServer,
            "inst-a",
            &alert,
            Some("One of them"),
        );
        assert_eq!(t.title, "Wrapt");
        assert_eq!(t.body, "4 new items in Wrapt");
    }

    #[test]
    fn a_long_title_is_cut_to_120_characters() {
        let long = "é".repeat(300);
        let t = compose(
            TitlePolicy::FromServer,
            "inst-a",
            &single(None),
            Some(&long),
        );
        assert_eq!(t.title.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(MAX_TITLE_CHARS, 120);
        assert!(t.title.chars().all(|c| c == 'é'));
    }

    #[test]
    fn control_characters_are_stripped_from_the_title() {
        let t = compose(
            TitlePolicy::FromServer,
            "inst-a",
            &single(None),
            Some("Line\none\u{0}\u{7}\ttwo\u{202e}"),
        );
        assert!(!t.title.chars().any(char::is_control));
        assert!(t.title.starts_with("Line"));
        assert!(t.title.contains("one"));
    }

    #[test]
    fn a_title_that_is_empty_after_cleaning_falls_back() {
        for raw in ["", "   ", "\n\t\u{0}"] {
            let t = compose(TitlePolicy::FromServer, "inst-a", &single(None), Some(raw));
            assert_eq!(t.title, "Wrapt", "{raw:?}");
        }
    }

    #[test]
    fn the_default_policy_is_generic() {
        assert_eq!(TitlePolicy::default(), TitlePolicy::Generic);
    }
}
