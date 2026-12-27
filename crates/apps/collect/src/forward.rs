//! Forwarding context (plan DT3 D12, ADR-0064 step 1): the raw user agent of an event is kept
//! for 8 days only when the event matches a conversion goal of the snapshot **and** the visitor
//! granted `ad_user_data`.

use wrapt_analytics_api::{ForwardGoal, ForwardGoalKind};

/// `*` matches any run of characters; everything else matches itself.
#[must_use]
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !text.starts_with(first) || text.len() < first.len() + last.len() || !text.ends_with(last) {
        return false;
    }
    let mut at = first.len();
    let end = text.len() - last.len();
    for part in &parts[1..parts.len() - 1] {
        match text[at..end].find(part) {
            Some(i) => at += i + part.len(),
            None => return false,
        }
    }
    true
}

/// Does `event` (a `$pageview` on `path`, or a named event) match a goal of the property?
#[must_use]
pub fn matches_goal(goals: &[ForwardGoal], property_id: u16, event: &str, path: &str) -> bool {
    goals
        .iter()
        .filter(|g| g.property_id == property_id)
        .any(|g| match g.kind {
            ForwardGoalKind::Event => g.pattern == event,
            ForwardGoalKind::Path => event == "$pageview" && glob_matches(&g.pattern, path),
        })
}
