//! Start and Join (OV3, T9): the options of the Start page, and joining by an address or an
//! invite link.

use super::local::{LocalRig, URL, failed, local_rig};
use super::*;
use crate::localserver::State;
use crate::start::{LocalCard, Platform};

const INVITE: &str = "https://work.example/invite#hrn_inv_example";

// --- start_options ---

#[tokio::test]
async fn the_options_follow_the_local_wrapt() {
    let r = local_rig();
    let first = r.shell.start_options();
    assert_eq!(first.platform, Platform::current());
    assert_eq!(first.word, Platform::current().word());
    assert!(!first.runner_exists);
    if cfg!(windows) {
        assert_eq!(first.local_card, LocalCard::WindowsOff);
        assert!(!first.runner_shown);
        return;
    }
    assert!(first.runner_shown);
    assert_eq!(first.local_card, LocalCard::SetUp);
    assert_eq!(first.local_id, None);

    // Not available in this build.
    r.fake.set_available(false);
    assert_eq!(r.shell.start_options().local_card, LocalCard::Unavailable);
    r.fake.set_available(true);

    // A record whose first start never succeeded holds no Wrapt: the questions are asked again.
    r.record(false);
    assert_eq!(r.shell.start_options().local_card, LocalCard::SetUp);

    // One whose entry was removed: it opens (the Start choice brings the entry back).
    r.record(true);
    let o = r.shell.start_options();
    assert_eq!(o.local_card, LocalCard::Open);
    assert_eq!(o.local_id, None);
    assert_eq!(o.local_state, Some("stopped"));

    // The entry and a running server.
    let id = r.entry();
    let o = r.shell.start_options();
    assert_eq!(o.local_card, LocalCard::Open);
    assert_eq!(o.local_id.as_deref(), Some(id.as_str()));
    assert_eq!(o.local_state, Some("running"));

    r.fake.set_state(State::Starting { progress: vec![] });
    assert_eq!(r.shell.start_options().local_state, Some("starting"));
    r.fake.set_state(failed("server_failed"));
    assert_eq!(r.shell.start_options().local_state, Some("failed"));
}

#[tokio::test]
async fn the_list_is_empty_so_start_shows_at_launch() {
    let r = rig();
    assert_eq!(r.shell.launch_page(), Page::Picker);
    r.shell.remove_instance(&r.id).await.unwrap();
    assert_eq!(r.shell.launch_page(), Page::Start);
}

// --- join: an address ---

#[tokio::test]
async fn a_bare_address_is_checked_added_and_opened() {
    let r = rig();
    let joined = r.shell.join_instance("team.example").await.unwrap();
    assert_eq!(joined, Joined::Opened { shown: true });
    let added = r
        .shell
        .instances()
        .into_iter()
        .find(|i| i.origin.as_str() == "https://team.example")
        .expect("added");
    assert_eq!(added.name, "team.example");
    assert_eq!(
        r.host.shown(),
        vec![(window_label(&added.id), "https://team.example/".into())]
    );
    // OS3h's automatic sign-in at open.
    assert!(
        r.host
            .external()
            .last()
            .unwrap()
            .starts_with("https://team.example/auth/desktop/authorize?")
    );
    assert!(r.api.version_calls() >= 1);
}

#[tokio::test]
async fn a_full_address_with_a_scheme_works_the_same() {
    let r = rig();
    r.shell
        .join_instance("  https://team.example:8443/  ")
        .await
        .unwrap();
    assert!(
        r.shell
            .instances()
            .iter()
            .any(|i| i.origin.as_str() == "https://team.example:8443")
    );
}

#[tokio::test]
async fn joining_an_address_that_is_in_the_list_reuses_the_entry() {
    let r = rig();
    r.shell.join_instance("work.example").await.unwrap();
    r.shell
        .join_instance("https://work.example/")
        .await
        .unwrap();
    assert_eq!(r.shell.instances().len(), 1, "no duplicate");
    assert_eq!(r.shell.instances()[0].id, r.id);
    assert_eq!(r.host.shown().len(), 2);
    assert!(
        r.host
            .shown()
            .iter()
            .all(|(l, _)| *l == window_label(&r.id))
    );
}

#[tokio::test]
async fn an_unreachable_or_foreign_address_adds_nothing() {
    for (error, text) in [
        (ApiError::Network, "the instance could not be reached"),
        (
            ApiError::Malformed,
            "the instance's answer is not what Wrapt sends",
        ),
    ] {
        let r = rig();
        r.api.set_version_error(error);
        let err = r.shell.join_instance("team.example").await.unwrap_err();
        assert_eq!(err.to_string(), text);
        assert_eq!(r.shell.instances().len(), 1);
        assert!(r.host.shown().is_empty());
        assert!(r.host.external().is_empty());
    }
}

#[tokio::test]
async fn input_that_is_not_an_address_is_refused_before_any_request() {
    let r = rig();
    for input in [
        "",
        "not a url",
        "http://team.example",
        "https://user@team.example",
        "https://team.example/t/T-1",
        "ftp://team.example",
    ] {
        let err = r.shell.join_instance(input).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "This is not a Wrapt address or invite link.",
            "{input:?}"
        );
    }
    assert_eq!(r.api.version_calls(), 0);
    assert_eq!(r.shell.instances().len(), 1);
    assert!(r.host.external().is_empty());
}

// --- join: an invite link ---

#[tokio::test]
async fn an_invite_link_opens_in_the_system_browser_exactly_as_given() {
    let r = rig();
    let joined = r.shell.join_instance(INVITE).await.unwrap();
    // Added (the work.example entry of the rig is reused: it is the same origin).
    assert_eq!(joined, Joined::Invite { id: r.id.clone() });
    assert_eq!(r.host.external(), vec![INVITE.to_owned()]);
    // No window loads the invite and no sign-in has begun.
    assert!(r.host.shown().is_empty());
    assert!(r.host.evals().is_empty());
    assert!(r.host.pages().is_empty());
    assert!(!lock(&r.shell.active).contains_key(&r.id));
}

#[tokio::test]
async fn an_invite_link_of_a_new_instance_adds_the_entry_after_the_version_check() {
    let r = rig();
    let link = "https://team.example:8443/invite#hrn_inv_example";
    let Joined::Invite { id } = r.shell.join_instance(link).await.unwrap() else {
        panic!("invite")
    };
    let entry = r
        .shell
        .instances()
        .into_iter()
        .find(|i| i.id == id)
        .unwrap();
    assert_eq!(entry.origin.as_str(), "https://team.example:8443");
    assert_eq!(r.shell.instances().len(), 2);
    assert_eq!(r.host.external(), vec![link.to_owned()]);
    assert!(r.host.shown().is_empty());
    assert!(!lock(&r.shell.active).contains_key(&id));
    assert!(r.api.version_calls() >= 1);
}

#[tokio::test]
async fn sign_in_after_an_invite_starts_the_desktop_sign_in_for_that_entry() {
    let r = rig();
    let Joined::Invite { id } = r.shell.join_instance(INVITE).await.unwrap() else {
        panic!("invite")
    };
    r.shell.start_sign_in(&id).await.unwrap();
    let opened = r.host.external();
    assert_eq!(opened.len(), 2);
    assert_eq!(opened[0], INVITE);
    assert!(opened[1].starts_with("https://work.example/auth/desktop/authorize?"));
}

#[tokio::test]
async fn an_invite_link_for_an_unreachable_instance_opens_nothing_and_adds_nothing() {
    let r = rig();
    r.api.set_version_error(ApiError::Network);
    assert!(
        r.shell
            .join_instance("https://team.example/invite#hrn_inv_example")
            .await
            .is_err()
    );
    assert_eq!(r.shell.instances().len(), 1);
    assert!(r.host.external().is_empty());
}

// --- join: the local Wrapt ---

#[tokio::test]
async fn the_local_origin_is_refused_with_its_own_message_and_nothing_is_added() {
    let r = local_rig();
    let id = r.entry();
    let before = r.shell.instances();
    for input in [
        URL,
        "http://127.0.0.1:7300/",
        "http://127.0.0.1:7300/invite#hrn_inv_example",
        "http://localhost:7300",
    ] {
        let err = r.shell.join_instance(input).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "This is the Wrapt on {}. Open it from Start instead.",
                Platform::current().word()
            ),
            "{input}"
        );
    }
    assert_eq!(r.shell.instances(), before);
    assert_eq!(r.api.version_calls(), 0);
    assert!(r.host.external().is_empty());
    assert!(r.host.shown().is_empty());
    let _ = id;
}

#[tokio::test]
async fn the_persisted_local_address_is_refused_even_without_an_entry() {
    let r: LocalRig = local_rig();
    r.record(false);
    std::fs::write(r.home().join("ports.json"), r#"{"app": 7300}"#).unwrap();
    let err = r.shell.join_instance(URL).await.unwrap_err();
    assert!(err.to_string().starts_with("This is the Wrapt on "));
    assert!(r.shell.instances().is_empty());
}

#[tokio::test]
async fn another_loopback_port_is_an_ordinary_instance() {
    let r = local_rig();
    r.entry();
    r.shell
        .join_instance("http://127.0.0.1:7301")
        .await
        .unwrap();
    assert_eq!(r.shell.instances().len(), 2);
}
