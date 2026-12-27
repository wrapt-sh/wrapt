//! The reconciliation decision (OS3i plan). No Tauri types, no I/O except
//! through the [`Inbox`] trait in [`list_new`].
//!
//! A notice carries no item id, so the watcher lists the Inbox and decides here. An item's
//! `created_at` is the source event's `occurred_at`, so a late or replayed delivery can create a
//! new unread item older than anything seen: the rule is therefore delivery-ordered, not
//! time-ordered. An item notifies when it is open, unread, not an overflow row and its id was
//! **never seen before**. Every pass records all currently listed open unread ids (notified or
//! not), so an older item exposed by completing a newer one, or a group representative change,
//! was already seen and stays quiet. The first pass of an instance records everything and
//! notifies nothing. The high-water mark only marks "initialised" (and is kept for the file
//! format); it never gates an item.

use crate::feed::{Inbox, InboxCounts, InboxError, InboxItem, InboxPage, ItemState};
use crate::notified::NotifiedState;

/// The page size asked of `GET /inbox/items`.
pub const PAGE_LIMIT: u16 = 200;
/// The most pages one pass walks.
pub const MAX_PAGES: usize = 10;
/// More new items than this collapse into one batch notification.
pub const MAX_SINGLE: usize = 3;

/// The item a notification is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRef {
    pub id: String,
    pub subject_ref: Option<String>,
}

/// One notification to raise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Alert {
    Item(ItemRef),
    /// More than [`MAX_SINGLE`] new items: one "N new items" notification.
    Batch {
        count: u32,
        last: ItemRef,
    },
}

/// The outcome of one pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Notifications to raise, oldest first.
    pub alerts: Vec<Alert>,
    /// The unread count for the badge (the server's `counts.unread`, never negative).
    pub badge: u32,
    /// The mark to persist after the pass succeeded (`None`: nothing to advance).
    pub new_high_water: Option<i64>,
    /// Ids to add to the seen set once the pass succeeded: every listed open unread id that was
    /// not in it yet, notified or not.
    pub record: Vec<String>,
}

fn created(item: &InboxItem) -> Option<i64> {
    crate::feed::parse_rfc3339_micros(&item.created_at)
}

/// Decides what to notify. `state.high_water() == None` is the first run of an instance: it
/// records the current items (the mark becomes the newest `created_at` seen, or `now_micros` when
/// there are none) and notifies nothing.
#[must_use]
pub fn reconcile(
    items: &[InboxItem],
    counts: InboxCounts,
    state: &NotifiedState,
    now_micros: i64,
) -> Decision {
    let badge = u32::try_from(counts.unread.max(0)).unwrap_or(u32::MAX);
    let newest = items.iter().filter_map(created).max();
    let first_run = state.high_water().is_none();

    // Listed, open, unread and not yet seen; the sort is oldest first, unparseable first of all.
    let mut unseen: Vec<(i64, &InboxItem)> = items
        .iter()
        .filter(|item| {
            item.state == ItemState::Open
                && item.seen_at.is_none()
                && !item.overflow
                && !state.contains(&item.id)
        })
        .map(|item| (created(item).unwrap_or(i64::MIN), item))
        .collect();
    unseen.sort_by_key(|(at, _)| *at);
    unseen.dedup_by(|a, b| a.1.id == b.1.id);
    let record: Vec<String> = unseen.iter().map(|(_, item)| item.id.clone()).collect();

    let new_high_water = Some(match state.high_water() {
        None => newest.unwrap_or(now_micros),
        Some(mark) => newest.map_or(mark, |n| n.max(mark)),
    });
    if first_run {
        return Decision {
            alerts: Vec::new(),
            badge,
            new_high_water,
            record,
        };
    }
    let refs: Vec<ItemRef> = unseen
        .iter()
        .map(|(_, item)| ItemRef {
            id: item.id.clone(),
            subject_ref: item.subject_ref.clone(),
        })
        .collect();
    let alerts = if refs.len() > MAX_SINGLE {
        let count = u32::try_from(refs.len()).unwrap_or(u32::MAX);
        refs.last()
            .cloned()
            .map(|last| vec![Alert::Batch { count, last }])
            .unwrap_or_default()
    } else {
        refs.into_iter().map(Alert::Item).collect()
    };
    Decision {
        alerts,
        badge,
        new_high_water,
        record,
    }
}

/// Whether the cheap counts say the list must be read: nothing known yet, or `all` or `unread` rose.
#[must_use]
pub fn needs_list(previous: Option<InboxCounts>, now: InboxCounts) -> bool {
    previous.is_none_or(|p| now.all > p.all || now.unread > p.unread)
}

/// Collects the pages of one pass. A late delivery can sit anywhere in the list, so it walks to
/// the last page or [`MAX_PAGES`] (the first run included, so deeper unread items are recorded).
#[derive(Debug, Default)]
pub struct Walker {
    pages: usize,
    items: Vec<InboxItem>,
}

impl Walker {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pages: 0,
            items: Vec::new(),
        }
    }

    /// Takes a page; returns the cursor of the next page to fetch, or `None` when done.
    pub fn feed(&mut self, page: InboxPage) -> Option<String> {
        self.pages += 1;
        self.items.extend(page.items);
        if self.pages >= MAX_PAGES {
            return None;
        }
        page.next_cursor
    }

    #[must_use]
    pub fn finish(self) -> Vec<InboxItem> {
        self.items
    }
}

/// Lists the items a pass needs. Any failing page fails the pass (the caller changes nothing and
/// retries).
///
/// # Errors
/// The first [`InboxError`] of a page.
pub async fn list_new<I: Inbox>(inbox: &I) -> Result<Vec<InboxItem>, InboxError> {
    let mut walker = Walker::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = inbox.list(cursor.as_deref()).await?;
        match walker.feed(page) {
            Some(next) => cursor = Some(next),
            None => return Ok(walker.finish()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::feed::{Inbox, InboxCounts, InboxError, InboxItem, InboxPage, ItemState};
    use crate::notified::NotifiedState;
    use std::sync::Mutex;

    /// `minute` minutes after a fixed fictional epoch, as an RFC 3339 string.
    fn at(minute: u32) -> String {
        format!("2026-11-20T10:{:02}:00.000Z", minute % 60)
    }

    fn micros(minute: u32) -> i64 {
        crate::feed::parse_rfc3339_micros(&at(minute)).unwrap()
    }

    fn item(id: &str, minute: u32) -> InboxItem {
        InboxItem {
            id: id.to_owned(),
            state: ItemState::Open,
            seen_at: None,
            overflow: false,
            subject_ref: Some("T-1".to_owned()),
            created_at: at(minute),
            group_key: None,
        }
    }

    fn counts(unread: i64) -> InboxCounts {
        InboxCounts {
            all: unread,
            unread,
        }
    }

    fn state_at(minute: u32) -> NotifiedState {
        let mut s = NotifiedState::default();
        s.set_high_water(micros(minute));
        s
    }

    fn ids(decision: &Decision) -> Vec<String> {
        decision
            .alerts
            .iter()
            .flat_map(|a| match a {
                Alert::Item(r) => vec![r.id.clone()],
                Alert::Batch { count, .. } => vec![format!("batch:{count}")],
            })
            .collect()
    }

    #[test]
    fn new_unread_items_notify_oldest_first() {
        let items = vec![item("c", 5), item("b", 4), item("a", 3)];
        let d = reconcile(&items, counts(3), &state_at(2), 0);
        assert_eq!(ids(&d), vec!["a", "b", "c"]);
        assert_eq!(d.badge, 3);
        assert_eq!(d.new_high_water, Some(micros(5)));
        assert_eq!(d.record, vec!["a", "b", "c"]);
    }

    #[test]
    fn a_repeated_notice_with_the_same_items_notifies_nothing() {
        let items = vec![item("b", 4), item("a", 3)];
        let first = reconcile(&items, counts(2), &state_at(2), 0);
        let mut state = state_at(2);
        for id in &first.record {
            state.insert(id);
        }
        state.set_high_water(first.new_high_water.unwrap());
        let second = reconcile(&items, counts(2), &state, 0);
        assert!(second.alerts.is_empty());
        assert_eq!(second.badge, 2);
    }

    #[test]
    fn a_state_change_notifies_nothing_and_lowers_the_badge() {
        let mut done = item("a", 3);
        done.state = ItemState::Done;
        let mut seen = item("b", 4);
        seen.seen_at = Some(at(6));
        let d = reconcile(&[seen, done], counts(0), &state_at(1), 0);
        assert!(d.alerts.is_empty());
        assert_eq!(d.badge, 0);
    }

    #[test]
    fn a_reconnect_with_one_new_item_notifies_only_that_one() {
        let mut state = state_at(4);
        state.insert("old");
        let items = vec![item("new", 7), item("old", 4)];
        let d = reconcile(&items, counts(2), &state, 0);
        assert_eq!(ids(&d), vec!["new"]);
    }

    #[test]
    fn the_first_ever_reconcile_records_without_notifying() {
        let items = vec![item("b", 4), item("a", 3)];
        let d = reconcile(&items, counts(2), &NotifiedState::default(), micros(30));
        assert!(d.alerts.is_empty());
        assert_eq!(d.new_high_water, Some(micros(4)));
        assert_eq!(d.badge, 2);
    }

    #[test]
    fn the_first_reconcile_with_no_items_uses_now() {
        let d = reconcile(&[], counts(0), &NotifiedState::default(), micros(30));
        assert_eq!(d.new_high_water, Some(micros(30)));
    }

    #[test]
    fn more_than_three_new_items_collapse_into_one_batch() {
        let items: Vec<InboxItem> = (0..4).map(|n| item(&format!("n{n}"), 10 + n)).collect();
        let d = reconcile(&items, counts(4), &state_at(2), 0);
        assert_eq!(ids(&d), vec!["batch:4"]);
        assert_eq!(d.record.len(), 4);
        let three = reconcile(&items[..3], counts(3), &state_at(2), 0);
        assert_eq!(three.alerts.len(), 3);
    }

    #[test]
    fn an_overflow_row_never_notifies() {
        let mut more = item("more", 9);
        more.overflow = true;
        let d = reconcile(&[more], counts(1), &state_at(2), 0);
        assert!(d.alerts.is_empty());
        assert_eq!(d.new_high_water, Some(micros(9)));
    }

    #[test]
    fn snoozed_and_resolved_items_do_not_notify() {
        let mut a = item("a", 5);
        a.state = ItemState::Snoozed;
        let mut b = item("b", 6);
        b.state = ItemState::Resolved;
        let d = reconcile(&[b, a], counts(0), &state_at(2), 0);
        assert!(d.alerts.is_empty());
    }

    #[test]
    fn an_unparseable_created_at_still_notifies_first() {
        let mut bad = item("bad", 5);
        bad.created_at = "yesterday".to_owned();
        let d = reconcile(&[item("a", 6), bad], counts(2), &state_at(2), 0);
        assert_eq!(ids(&d), vec!["bad", "a"]);
    }

    #[test]
    fn the_badge_is_the_server_unread_count_never_negative() {
        assert_eq!(reconcile(&[], counts(7), &state_at(1), 0).badge, 7);
        assert_eq!(reconcile(&[], counts(-3), &state_at(1), 0).badge, 0);
        assert_eq!(
            reconcile(&[], counts(1_000_000), &state_at(1), 0).badge,
            1_000_000
        );
    }

    #[test]
    fn the_alert_carries_the_subject_ref() {
        let d = reconcile(&[item("a", 5)], counts(1), &state_at(1), 0);
        match &d.alerts[0] {
            Alert::Item(r) => assert_eq!(r.subject_ref.as_deref(), Some("T-1")),
            Alert::Batch { .. } => panic!("batch"),
        }
    }

    #[test]
    fn needs_list_only_when_a_count_rose_or_nothing_is_known() {
        assert!(needs_list(None, counts(0)));
        assert!(!needs_list(Some(counts(2)), counts(2)));
        assert!(!needs_list(Some(counts(2)), counts(1)));
        assert!(needs_list(Some(counts(2)), counts(3)));
        let rose_all = InboxCounts { all: 5, unread: 2 };
        assert!(needs_list(
            Some(InboxCounts { all: 4, unread: 2 }),
            rose_all
        ));
    }

    // --- the cursor walk ---

    fn page(items: Vec<InboxItem>, next: Option<&str>) -> InboxPage {
        InboxPage {
            items,
            next_cursor: next.map(str::to_owned),
        }
    }

    #[test]
    fn the_walk_follows_cursors_until_the_last_page() {
        let mut walk = Walker::new();
        assert_eq!(
            walk.feed(page(vec![item("a", 9)], Some("c2"))),
            Some("c2".to_owned())
        );
        assert_eq!(walk.feed(page(vec![item("b", 8)], None)), None);
        assert_eq!(walk.finish().len(), 2);
    }

    #[test]
    fn the_walk_is_capped_at_ten_pages() {
        let mut walk = Walker::new();
        let mut asked = 1;
        let mut next = walk.feed(page(vec![item("p0", 9)], Some("c")));
        while next.is_some() {
            asked += 1;
            next = walk.feed(page(vec![item(&format!("p{asked}"), 9)], Some("c")));
        }
        assert_eq!(asked, MAX_PAGES);
    }

    struct Pages {
        pages: Vec<InboxPage>,
        asked: Mutex<Vec<Option<String>>>,
        fail_after: Option<usize>,
    }

    impl Inbox for Pages {
        async fn list(&self, cursor: Option<&str>) -> Result<InboxPage, InboxError> {
            let mut asked = self.asked.lock().unwrap();
            let n = asked.len();
            asked.push(cursor.map(str::to_owned));
            if self.fail_after == Some(n) {
                return Err(InboxError::Unavailable);
            }
            Ok(self.pages[n].clone())
        }
        async fn counts(&self) -> Result<InboxCounts, InboxError> {
            Ok(counts(0))
        }
    }

    #[tokio::test]
    async fn fifty_one_new_groups_across_pages_are_all_seen() {
        let first: Vec<InboxItem> = (0..30)
            .map(|n| item(&format!("g{n}"), 20 + n % 30))
            .collect();
        let second: Vec<InboxItem> = (30..51)
            .map(|n| item(&format!("g{n}"), 20 + n % 30))
            .collect();
        let inbox = Pages {
            pages: vec![page(first, Some("c2")), page(second, None)],
            asked: Mutex::new(Vec::new()),
            fail_after: None,
        };
        let items = list_new(&inbox).await.unwrap();
        assert_eq!(items.len(), 51);
        let asked = inbox.asked.lock().unwrap().clone();
        assert_eq!(asked, vec![None, Some("c2".to_owned())]);
        let d = reconcile(&items, counts(51), &state_at(1), 0);
        assert_eq!(ids(&d), vec!["batch:51"]);
    }

    // --- OS3i review finding 1: late arrivals (created_at is the source event's occurred_at) ---

    #[test]
    fn a_late_item_older_than_the_newest_known_still_notifies() {
        let mut state = state_at(5);
        state.insert("known");
        let items = vec![item("late", 3), item("known", 5)];
        let d = reconcile(&items, counts(2), &state, 0);
        assert_eq!(ids(&d), vec!["late"]);
    }

    #[test]
    fn an_item_exposed_by_completing_a_newer_one_was_already_seen_and_stays_quiet() {
        // First pass: both are listed (a group's representative hides the older one only on the
        // server side of the picture; the client lists both) and both are recorded.
        let items = vec![item("newer", 5), item("older", 3)];
        let first = reconcile(&items, counts(2), &NotifiedState::default(), micros(30));
        assert!(first.alerts.is_empty());
        let mut state = NotifiedState::default();
        state.set_high_water(first.new_high_water.unwrap());
        for id in &first.record {
            state.insert(id);
        }
        assert!(state.contains("older") && state.contains("newer"));
        let second = reconcile(&[item("older", 3)], counts(1), &state, 0);
        assert!(second.alerts.is_empty());
    }

    #[test]
    fn every_listed_open_unread_id_is_recorded_not_only_the_notified_ones() {
        let mut done = item("done", 4);
        done.state = ItemState::Done;
        let d = reconcile(&[item("a", 3), done], counts(1), &state_at(5), 0);
        assert!(d.alerts.len() == 1);
        assert_eq!(d.record, vec!["a"]);
        let d = reconcile(&[item("a", 3)], counts(1), &state_at(5), 0);
        assert_eq!(d.record, vec!["a"]);
    }

    #[test]
    fn the_walk_does_not_stop_at_the_mark_because_a_late_item_can_sit_deeper() {
        let mut walk = Walker::new();
        let next = walk.feed(page(vec![item("a", 9), item("b", 4)], Some("c2")));
        assert_eq!(next, Some("c2".to_owned()));
    }

    #[test]
    fn the_first_run_walks_every_page_so_deeper_unread_items_are_recorded() {
        let mut walk = Walker::new();
        assert_eq!(
            walk.feed(page(vec![item("a", 9)], Some("c2"))),
            Some("c2".to_owned())
        );
    }

    #[tokio::test]
    async fn a_failing_page_fails_the_whole_pass() {
        let inbox = Pages {
            pages: vec![page(vec![item("a", 9)], Some("c2")), page(vec![], None)],
            asked: Mutex::new(Vec::new()),
            fail_after: Some(1),
        };
        assert!(list_new(&inbox).await.is_err());
    }
}
