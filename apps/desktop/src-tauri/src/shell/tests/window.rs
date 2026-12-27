//! One window (OS3h-2): launch, the Wrapt list as a screen, Back, and the rule that the latest
//! navigation wins.

use super::*;
use crate::screen::Front;

const OTHER: &str = "https://other.example";

/// A second Wrapt, used more recently than the rig's "Work".
fn add_other(r: &Rig, last_used: u64) -> String {
    lock(&r.shell.store)
        .add("Other", OTHER, last_used)
        .unwrap()
        .id
}

fn wrapt(id: &str) -> Option<Front> {
    Some(Front::Wrapt(id.to_owned()))
}

// --- launch ---

#[tokio::test]
async fn a_launch_with_wrapts_opens_the_one_used_last() {
    let r = rig();
    let other = add_other(&r, 5);
    let open = r.shell.launch(false);
    assert_eq!(open.as_deref(), Some(other.as_str()));
    // While it opens, the window shows the list, never Start.
    assert_eq!(r.host.pages(), vec![Page::Picker]);
    assert_eq!(
        r.shell.open_instance(&other, None).await.unwrap(),
        Opened::Shown
    );
    assert_eq!(r.host.front(), wrapt(&other));
}

#[tokio::test]
async fn a_launch_without_wrapts_shows_start_and_opens_nothing() {
    let r = rig();
    r.shell.remove_instance(&r.id).await.unwrap();
    let before = r.host.pages().len();
    assert_eq!(r.shell.launch(false), None);
    assert_eq!(r.host.pages()[before..], [Page::Start]);
}

#[tokio::test]
async fn a_launch_with_a_link_skips_the_default_open() {
    let r = rig();
    add_other(&r, 5);
    assert_eq!(r.shell.launch(true), None);
}

#[tokio::test]
async fn a_launch_whose_last_used_wrapt_is_offline_shows_that_page() {
    let r = rig();
    r.api.set_version_error(ApiError::Network);
    let open = r.shell.launch(false).unwrap();
    assert_eq!(
        r.shell.open_instance(&open, None).await.unwrap(),
        Opened::Blocked
    );
    assert_eq!(
        r.host.pages().last(),
        Some(&Page::Offline {
            name: "Work".into()
        })
    );
    assert_eq!(r.host.front(), Some(Front::Page));
    assert_eq!(r.shell.current_wrapt(), None, "nothing to go back to");
}

// --- the list as a screen ---

#[tokio::test]
async fn opening_a_wrapt_does_not_show_the_list_first() {
    let r = rig();
    r.shell.open_instance(&r.id, None).await.unwrap();
    assert!(r.host.pages().is_empty(), "{:?}", r.host.pages());
    assert_eq!(r.host.front(), wrapt(&r.id));
}

#[tokio::test]
async fn switch_shows_the_list_and_back_returns_without_a_reload() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat".into())).unwrap();
    r.shell.open_instance(&r.id, None).await.unwrap();
    let calls = r.api.version_calls();
    let shown = r.host.shown().len();

    r.shell.show_switcher();
    assert_eq!(r.host.pages().last(), Some(&Page::Picker));
    assert_eq!(r.host.front(), Some(Front::Page));
    let views = r.shell.list_instances();
    assert!(views.iter().find(|v| v.id == r.id).unwrap().current);

    assert!(r.shell.show_current());
    assert_eq!(r.host.front(), wrapt(&r.id));
    assert_eq!(r.host.currents(), vec![r.id.clone()]);
    assert_eq!(r.api.version_calls(), calls, "no version check");
    assert_eq!(r.host.shown().len(), shown, "no new load");
}

#[tokio::test]
async fn back_with_nothing_loaded_does_nothing() {
    let r = rig();
    r.shell.show_switcher();
    assert!(!r.shell.show_current());
    assert_eq!(r.host.front(), Some(Front::Page));
    assert!(
        r.shell.list_instances().iter().all(|v| !v.current),
        "no entry is marked current"
    );
}

#[tokio::test]
async fn back_returns_to_the_wrapt_most_recently_in_front() {
    let r = rig();
    let other = add_other(&r, 5);
    r.shell.open_instance(&r.id, None).await.unwrap();
    r.shell.open_instance(&other, None).await.unwrap();
    r.shell.open_instance(&r.id, None).await.unwrap();
    r.shell.show_switcher();
    assert_eq!(r.shell.current_wrapt().as_deref(), Some(r.id.as_str()));
    // Removing it while the list is up: Back now goes to the other one.
    r.shell.remove_instance(&r.id).await.unwrap();
    assert_eq!(r.shell.current_wrapt().as_deref(), Some(other.as_str()));
    assert!(r.shell.show_current());
    assert_eq!(r.host.front(), wrapt(&other));
}

#[tokio::test]
async fn a_link_to_another_wrapt_switches_the_window_to_it() {
    let r = rig();
    let other = add_other(&r, 5);
    r.shell.open_instance(&r.id, None).await.unwrap();
    r.shell
        .handle_deep_link("wrapt://other.example/r/T-1")
        .await;
    assert_eq!(r.host.front(), wrapt(&other));
    assert_eq!(r.host.shown().last().unwrap().1, format!("{OTHER}/r/T-1"));
}

// --- the latest navigation wins (review finding 1) ---

#[tokio::test]
async fn a_late_default_open_does_not_replace_a_link_that_came_after_it() {
    let r = rig();
    let other = add_other(&r, 0);
    let default = r.shell.launch(false).unwrap();
    assert_eq!(default, r.id);
    let gate = r.api.gate_origin("https://work.example");
    let (opened, ()) = tokio::join!(r.shell.open_instance(&default, None), async {
        until(|| r.api.version_calls() == 1).await;
        r.shell
            .handle_deep_link("wrapt://other.example/r/T-1")
            .await;
        gate.store(true, Ordering::SeqCst);
    });
    assert_eq!(opened.unwrap(), Opened::Blocked);
    assert_eq!(r.host.front(), wrapt(&other));
    assert!(
        r.host
            .shown()
            .iter()
            .all(|(label, _)| *label == window_label(&other)),
        "the stale open loaded nothing: {:?}",
        r.host.shown()
    );
    // The only sign-in is the linked Wrapt's own (it has no token yet).
    assert!(
        r.host.external().iter().all(|u| u.starts_with(OTHER)),
        "the stale open started no sign-in: {:?}",
        r.host.external()
    );
}

#[tokio::test]
async fn a_late_failure_of_the_default_open_shows_no_page_over_the_link() {
    let r = rig();
    let other = add_other(&r, 0);
    let default = r.shell.launch(false).unwrap();
    r.api
        .set_origin_version("https://work.example", Err(ApiError::Network));
    let gate = r.api.gate_origin("https://work.example");
    let pages_before = r.host.pages().len();
    let (opened, ()) = tokio::join!(r.shell.open_instance(&default, None), async {
        until(|| r.api.version_calls() == 1).await;
        r.shell.open_instance(&other, None).await.unwrap();
        gate.store(true, Ordering::SeqCst);
    });
    assert_eq!(opened.unwrap(), Opened::Blocked);
    assert_eq!(
        r.host.pages()[pages_before..],
        [],
        "no Offline page over the Wrapt that was asked for later"
    );
    assert_eq!(r.host.front(), wrapt(&other));
}

#[tokio::test]
async fn the_startup_update_page_does_not_replace_a_later_navigation() {
    let r = rig();
    let other = add_other(&r, 0);
    r.shell.launch(true);
    r.api
        .set_origin_version("https://work.example", Ok(("1.0.0", "9.0.0")));
    let gate = r.api.gate_origin("https://work.example");
    tokio::join!(r.shell.startup_check(), async {
        until(|| r.api.version_calls() == 1).await;
        r.shell.open_instance(&other, None).await.unwrap();
        gate.store(true, Ordering::SeqCst);
    });
    assert!(
        !r.host
            .pages()
            .iter()
            .any(|p| matches!(p, Page::UpdateRequired { .. })),
        "{:?}",
        r.host.pages()
    );
    assert_eq!(r.host.front(), wrapt(&other));
}

#[tokio::test]
async fn the_startup_update_page_shows_when_nothing_else_was_asked_for() {
    let r = rig();
    r.shell.launch(true);
    r.api
        .set_origin_version("https://work.example", Ok(("1.0.0", "9.0.0")));
    r.shell.startup_check().await;
    assert!(matches!(
        r.host.pages().last(),
        Some(Page::UpdateRequired { .. })
    ));
}

#[tokio::test]
async fn switch_after_an_open_started_wins_over_it() {
    let r = rig();
    let gate = r.api.gate_origin("https://work.example");
    let (opened, ()) = tokio::join!(r.shell.open_instance(&r.id, None), async {
        until(|| r.api.version_calls() == 1).await;
        r.shell.show_switcher();
        gate.store(true, Ordering::SeqCst);
    });
    assert_eq!(opened.unwrap(), Opened::Blocked);
    assert_eq!(r.host.front(), Some(Front::Page));
    assert!(r.host.shown().is_empty());
}

// --- the window ---

/// An open that passed the shell's check is still inside the host when a later Switch
/// completes; at the moment of the change it must see that and leave the list in front.
#[tokio::test]
async fn a_switch_that_completes_inside_an_earlier_open_keeps_the_list_in_front() {
    let r = rig();
    let navigation = Arc::clone(&r.shell.navigation);
    let host = r.host.clone();
    r.host.before_commit(move || {
        // What `show_switcher` does: a new number, then the list in front.
        navigation.fetch_add(1, Ordering::SeqCst);
        host.switch_now();
    });
    assert_eq!(
        r.shell.open_instance(&r.id, None).await.unwrap(),
        Opened::Blocked
    );
    assert_eq!(r.host.front(), Some(Front::Page));
    assert!(
        r.host.shown().is_empty(),
        "the earlier open took nothing over"
    );
    assert!(r.host.external().is_empty(), "and started no sign-in");
}

/// An earlier open's Offline page loses to a later Switch.
#[tokio::test]
async fn a_switch_inside_an_earlier_failure_page_wins_over_it() {
    let r = rig();
    r.api.set_version_error(ApiError::Network);
    let navigation = Arc::clone(&r.shell.navigation);
    let host = r.host.clone();
    r.host.before_commit(move || {
        navigation.fetch_add(1, Ordering::SeqCst);
        host.switch_now();
    });
    r.shell.open_instance(&r.id, None).await.unwrap();
    assert_eq!(
        r.host.pages(),
        vec![Page::Picker],
        "no Offline page after the list"
    );
}

/// Closing the window while an open waits leaves the window closed.
#[tokio::test]
async fn closing_the_window_while_an_open_waits_keeps_it_closed() {
    let r = rig();
    let gate = r.api.gate_origin("https://work.example");
    let (opened, ()) = tokio::join!(r.shell.open_instance(&r.id, None), async {
        until(|| r.api.version_calls() == 1).await;
        r.shell.window_closed();
        gate.store(true, Ordering::SeqCst);
    });
    assert_eq!(opened.unwrap(), Opened::Blocked);
    assert!(r.host.shown().is_empty(), "no webview, so no window");
    assert!(r.host.pages().is_empty(), "no page either");
}

/// Closing the window while an open that will fail waits shows no failure page.
#[tokio::test]
async fn closing_the_window_while_an_open_fails_shows_no_failure_page() {
    let r = rig();
    r.api.set_version_error(ApiError::Network);
    let gate = r.api.gate_origin("https://work.example");
    let (_, ()) = tokio::join!(r.shell.open_instance(&r.id, None), async {
        until(|| r.api.version_calls() == 1).await;
        r.shell.window_closed();
        gate.store(true, Ordering::SeqCst);
    });
    assert!(r.host.pages().is_empty(), "{:?}", r.host.pages());
}

/// A link to `/` navigates even an existing webview; a plain open does not.
#[tokio::test]
async fn a_link_to_the_root_navigates_and_a_plain_open_keeps_the_page() {
    let r = rig();
    let label = window_label(&r.id);
    r.shell.open_instance(&r.id, None).await.unwrap();
    r.shell
        .handle_deep_link("wrapt://work.example/settings")
        .await;
    r.shell.handle_deep_link("wrapt://work.example/").await;
    r.shell.open_instance(&r.id, None).await.unwrap();
    let navigations: Vec<(String, bool)> = r
        .host
        .navigations()
        .into_iter()
        .map(|(l, url, navigate)| {
            assert_eq!(l, label);
            (url, navigate)
        })
        .collect();
    assert_eq!(
        navigations,
        vec![
            ("https://work.example/".to_owned(), false),
            ("https://work.example/settings".to_owned(), true),
            ("https://work.example/".to_owned(), true),
            ("https://work.example/".to_owned(), false),
        ]
    );
}
