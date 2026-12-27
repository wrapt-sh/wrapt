//! Routing a clicked notification to its destination. No Tauri types.
//!
//! Driven only by a real notification action (never by focus or activation). Pure: the clock is
//! injected and the link goes through the strict `wrapt://` parser.

use std::collections::HashMap;

use crate::deeplink::{self, Resolution};
use crate::instances::Instance;

/// How long after it was raised a notification can still route.
pub const WINDOW_SECS: u64 = 60;

/// What a notification opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingClick {
    pub instance_id: String,
    /// The item's subject ref (`T-205`); `None` for a batch or an item without one.
    pub subject_ref: Option<String>,
    /// Unix seconds when the notification was raised.
    pub at_secs: u64,
}

/// `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`.
#[must_use]
pub fn valid_ref(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() <= 64
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

/// The path to open: `/r/<ref>` for a valid ref, else `/inbox`.
fn target_path(subject_ref: Option<&str>) -> String {
    match subject_ref {
        Some(r) if valid_ref(r) => format!("/r/{r}"),
        _ => "/inbox".to_owned(),
    }
}

/// Where a click goes: a navigation in the instance that raised the notification, or `None` when
/// that instance was removed, the window passed or the link does not resolve to it.
#[must_use]
pub fn route(instances: &[Instance], click: &PendingClick, now_secs: u64) -> Option<Resolution> {
    if now_secs.saturating_sub(click.at_secs) > WINDOW_SECS {
        return None;
    }
    let instance = instances.iter().find(|i| i.id == click.instance_id)?;
    let link = format!(
        "wrapt://{}{}",
        instance.origin.host_port(),
        target_path(click.subject_ref.as_deref())
    );
    let parsed = deeplink::parse(&link).ok()?;
    match deeplink::resolve(&parsed, instances)? {
        navigate @ Resolution::Navigate { .. } => match &navigate {
            Resolution::Navigate { instance_id, .. } if *instance_id == click.instance_id => {
                Some(navigate)
            }
            _ => None,
        },
        Resolution::AddInstance { .. } => None,
    }
}

/// The extra key every notification carries: the registry tag, unique per notification.
pub const TAG_KEY: &str = "tag";

/// The tag of a notification the person tapped. Only a real tap counts (`tap`); a button, a
/// dismissal or a notification without our tag is not a click to route.
#[must_use]
pub fn tapped_tag(action_id: &str, tag: Option<&serde_json::Value>) -> Option<String> {
    if action_id != "tap" {
        return None;
    }
    tag.and_then(serde_json::Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

/// The pending clicks, one per notification tag (`<instance id>#<n>`), so two notifications of one
/// instance open their own items and each is consumed once.
#[derive(Debug, Default)]
pub struct ClickRegistry {
    by_tag: HashMap<String, PendingClick>,
    next: u64,
}

impl ClickRegistry {
    pub fn register(&mut self, tag: &str, click: PendingClick) {
        self.by_tag.insert(tag.to_owned(), click);
    }

    /// Registers a click under a fresh tag unique to this notification and returns the tag (the
    /// instance id, `#`, a counter). Clicks that can no longer route (older than [`WINDOW_SECS`]
    /// before this one) are dropped, so the registry stays small.
    pub fn register_next(&mut self, click: PendingClick) -> String {
        self.next = self.next.wrapping_add(1);
        let tag = format!("{}#{}", click.instance_id, self.next);
        let now = click.at_secs;
        self.by_tag
            .retain(|_, c| now.saturating_sub(c.at_secs) <= WINDOW_SECS);
        self.by_tag.insert(tag.clone(), click);
        tag
    }

    pub fn take(&mut self, tag: &str) -> Option<PendingClick> {
        self.by_tag.remove(tag)
    }

    pub fn forget_instance(&mut self, instance_id: &str) {
        self.by_tag.retain(|_, c| c.instance_id != instance_id);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::deeplink::Resolution;
    use crate::instances::Instance;
    use crate::origin::Origin;

    fn inst(id: &str, origin: &str) -> Instance {
        Instance {
            id: id.to_owned(),
            name: id.to_owned(),
            origin: Origin::parse(origin).unwrap(),
            last_used: 0,
            local: false,
        }
    }

    fn pending(instance: &str, subject: Option<&str>, at: u64) -> PendingClick {
        PendingClick {
            instance_id: instance.to_owned(),
            subject_ref: subject.map(str::to_owned),
            at_secs: at,
        }
    }

    fn url_of(r: Resolution) -> (String, String) {
        match r {
            Resolution::Navigate { instance_id, url } => (instance_id, url.to_string()),
            Resolution::AddInstance { .. } => panic!("add"),
        }
    }

    #[test]
    fn a_subject_ref_routes_to_its_page_on_the_matching_instance() {
        let all = [
            inst("a", "https://a.example"),
            inst("b", "https://b.example"),
        ];
        let r = route(&all, &pending("b", Some("T-205"), 100), 110).unwrap();
        assert_eq!(
            url_of(r),
            ("b".to_owned(), "https://b.example/r/T-205".to_owned())
        );
    }

    #[test]
    fn no_subject_routes_to_the_inbox() {
        let all = [inst("a", "https://a.example")];
        let r = route(&all, &pending("a", None, 100), 100).unwrap();
        assert_eq!(url_of(r).1, "https://a.example/inbox");
    }

    #[test]
    fn a_removed_instance_gives_none() {
        let all = [inst("a", "https://a.example")];
        assert!(route(&all, &pending("gone", Some("T-1"), 100), 101).is_none());
    }

    #[test]
    fn a_click_after_the_window_gives_none() {
        let all = [inst("a", "https://a.example")];
        assert!(route(&all, &pending("a", None, 100), 100 + WINDOW_SECS).is_some());
        assert!(route(&all, &pending("a", None, 100), 100 + WINDOW_SECS + 1).is_none());
    }

    #[test]
    fn a_clock_that_went_backwards_does_not_panic() {
        let all = [inst("a", "https://a.example")];
        assert!(route(&all, &pending("a", None, 100), 50).is_some());
    }

    #[test]
    fn hostile_refs_fall_back_to_the_inbox() {
        let all = [inst("a", "https://a.example")];
        for bad in [
            "../x",
            "//evil.example",
            "a/b",
            "a b",
            "-x",
            "x?y=1",
            "x#f",
            "",
            "é",
            &"a".repeat(65),
        ] {
            let r = route(&all, &pending("a", Some(bad), 100), 100).unwrap();
            assert_eq!(url_of(r).1, "https://a.example/inbox", "ref {bad:?}");
        }
    }

    #[test]
    fn refs_the_pattern_accepts_are_used() {
        for ok in ["T-1", "N-12", "TH-3", "a", "A_b-9", &"a".repeat(64)] {
            assert!(valid_ref(ok), "{ok}");
        }
        assert!(!valid_ref(&"a".repeat(65)));
    }

    #[test]
    fn a_loopback_instance_with_a_port_routes() {
        let all = [inst("dev", "http://localhost:5173")];
        let r = route(&all, &pending("dev", Some("T-1"), 1), 1).unwrap();
        assert_eq!(url_of(r).1, "http://localhost:5173/r/T-1");
    }

    #[test]
    fn two_instances_keep_separate_destinations_in_the_registry() {
        let mut reg = ClickRegistry::default();
        reg.register("a", pending("a", Some("T-1"), 1));
        reg.register("b", pending("b", Some("T-2"), 1));
        assert_eq!(reg.take("a").unwrap().subject_ref.as_deref(), Some("T-1"));
        assert_eq!(reg.take("b").unwrap().subject_ref.as_deref(), Some("T-2"));
        assert!(reg.take("a").is_none());
    }

    #[test]
    fn a_second_notification_with_the_same_tag_replaces_the_first() {
        let mut reg = ClickRegistry::default();
        reg.register("a", pending("a", Some("T-1"), 1));
        reg.register("a", pending("a", Some("T-9"), 2));
        assert_eq!(reg.take("a").unwrap().subject_ref.as_deref(), Some("T-9"));
    }

    #[test]
    fn two_notifications_of_one_instance_route_to_their_own_items_each_once() {
        let mut reg = ClickRegistry::default();
        let first = reg.register_next(pending("a", Some("T-1"), 1));
        let second = reg.register_next(pending("a", Some("T-2"), 2));
        assert_ne!(first, second);
        assert_eq!(
            reg.take(&first).unwrap().subject_ref.as_deref(),
            Some("T-1")
        );
        assert!(reg.take(&first).is_none(), "consumed once");
        assert_eq!(
            reg.take(&second).unwrap().subject_ref.as_deref(),
            Some("T-2")
        );
        assert!(reg.take(&second).is_none());
    }

    #[test]
    fn forgetting_an_instance_clears_all_its_per_notification_clicks() {
        let mut reg = ClickRegistry::default();
        let a1 = reg.register_next(pending("a", None, 1));
        let a2 = reg.register_next(pending("a", Some("T-2"), 1));
        let b = reg.register_next(pending("b", None, 1));
        reg.forget_instance("a");
        assert!(reg.take(&a1).is_none() && reg.take(&a2).is_none());
        assert!(reg.take(&b).is_some());
    }

    #[test]
    fn clicks_that_can_no_longer_route_are_pruned_when_a_new_one_registers() {
        let mut reg = ClickRegistry::default();
        let stale = reg.register_next(pending("a", None, 1));
        let _fresh = reg.register_next(pending("a", None, 1 + WINDOW_SECS + 5));
        assert!(reg.take(&stale).is_none());
    }

    #[test]
    fn forgetting_an_instance_clears_its_pending_click() {
        let mut reg = ClickRegistry::default();
        reg.register("a", pending("a", None, 1));
        reg.forget_instance("a");
        assert!(reg.take("a").is_none());
    }

    #[test]
    fn only_a_tap_with_our_tag_is_a_click() {
        let tag = serde_json::json!("inst-a");
        assert_eq!(tapped_tag("tap", Some(&tag)).as_deref(), Some("inst-a"));
        assert_eq!(tapped_tag("dismiss", Some(&tag)), None);
        assert_eq!(tapped_tag("snooze", Some(&tag)), None);
        assert_eq!(tapped_tag("tap", None), None);
        assert_eq!(tapped_tag("tap", Some(&serde_json::json!(7))), None);
        assert_eq!(tapped_tag("tap", Some(&serde_json::json!(""))), None);
    }
}
