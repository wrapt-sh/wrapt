//! An address that answers "moved" (OV4g, D9): the picker is told where, the person's click
//! re-points, and nothing re-points without it.

use super::local::{URL, local_rig};
use super::*;
use crate::moved::{MovedFacts, from_problem};

const NEW: &str = "https://wrapt.northwind.example";

fn gone(extra: &str) -> Vec<u8> {
    format!(r#"{{"type":"about:blank","title":"Gone","status":410,"code":"moved"{extra}}}"#)
        .into_bytes()
}

fn facts(to: &str, at: Option<&str>) -> MovedFacts {
    MovedFacts {
        moved_to: Origin::parse(to).unwrap(),
        delete_at: at.map(str::to_owned),
    }
}

// --- reading the answer ---

#[test]
fn a_410_moved_with_an_https_address_and_a_date_is_read() {
    let body = gone(
        r#","moved_to":"https://wrapt.northwind.example","fallback_delete_at":"2027-01-01T00:00:00Z","commit_acked":true"#,
    );
    assert_eq!(
        from_problem(410, &body),
        Some(facts(NEW, Some("2027-01-01T00:00:00Z")))
    );
    let bare = gone(r#","moved_to":"https://wrapt.northwind.example""#);
    assert_eq!(from_problem(410, &bare), Some(facts(NEW, None)));
}

#[test]
fn an_address_that_is_not_https_or_loopback_is_ignored() {
    for to in [
        "http://wrapt.northwind.example",
        "ftp://wrapt.northwind.example",
        "javascript:alert(1)",
        "https://user:pw@wrapt.northwind.example",
        "https://wrapt.northwind.example/path",
        "not an address",
        "",
    ] {
        let body = gone(&format!(r#","moved_to":"{to}""#));
        assert_eq!(from_problem(410, &body), None, "{to:?}");
    }
    for body in [
        gone(r#","moved_to":7"#),
        gone(""),
        b"not json".to_vec(),
        gone(r#","moved_to":null"#),
    ] {
        assert_eq!(from_problem(410, &body), None);
    }
    // The local server's loopback is allowed.
    let loopback = gone(r#","moved_to":"http://127.0.0.1:7300""#);
    assert!(from_problem(410, &loopback).is_some());
}

#[test]
fn only_a_410_with_the_moved_code_counts() {
    let body = gone(r#","moved_to":"https://wrapt.northwind.example""#);
    assert_eq!(from_problem(200, &body), None);
    assert_eq!(from_problem(503, &body), None);
    let other = br#"{"code":"gone","moved_to":"https://wrapt.northwind.example"}"#;
    assert_eq!(from_problem(410, other), None);
}

// --- the entry ---

#[tokio::test]
async fn an_entry_that_answers_moved_is_marked_with_the_address_and_the_date() {
    let r = rig();
    r.api.set_moved(
        "https://work.example",
        facts(NEW, Some("2027-01-01T00:00:00Z")),
    );
    let moved = r.shell.moved_of(&r.id).await.unwrap().unwrap();
    assert_eq!(moved.moved_to, NEW);
    assert_eq!(moved.delete_at.as_deref(), Some("2027-01-01T00:00:00Z"));
    assert!(!moved.local);
    // Asking changes nothing: same address, no sign-out, no window closed.
    assert_eq!(
        r.shell.instances()[0].origin.as_str(),
        "https://work.example"
    );
    assert!(r.host.events().is_empty());
}

#[tokio::test]
async fn an_entry_that_answers_normally_is_unchanged() {
    let r = rig();
    assert_eq!(r.shell.moved_of(&r.id).await.unwrap(), None);
    assert_eq!(r.shell.moved_of("nope").await, Err(ShellError::NotFound));
}

#[tokio::test]
async fn use_the_new_address_repoints_the_entry_and_nothing_does_before() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    r.api.set_moved("https://work.example", facts(NEW, None));
    let moved = r.shell.moved_of(&r.id).await.unwrap().unwrap();
    assert_eq!(
        r.shell.instances()[0].origin.as_str(),
        "https://work.example"
    );
    assert!(r.tokens.get(&r.id).unwrap().is_some(), "still signed in");
    r.shell
        .repoint_instance(&r.id, &moved.moved_to)
        .await
        .unwrap();
    assert_eq!(r.shell.instances()[0].origin.as_str(), NEW);
    assert!(
        r.tokens.get(&r.id).unwrap().is_none(),
        "sign in again there"
    );
}

// --- This Mac ---

#[tokio::test]
async fn this_mac_in_the_moved_state_shows_its_deletion_date_and_opens_the_new_address() {
    let r = local_rig();
    let id = r.entry();
    r.api
        .set_moved(URL, facts(NEW, Some("2027-01-01T00:00:00Z")));
    let moved = r.shell.moved_of(&id).await.unwrap().unwrap();
    assert!(moved.local);
    assert_eq!(moved.moved_to, NEW);
    assert_eq!(moved.delete_at.as_deref(), Some("2027-01-01T00:00:00Z"));
    // "Open the new address" is a join: it adds the entry, or opens the one that exists.
    assert_eq!(r.shell.instances().len(), 1);
    r.shell.join_instance(&moved.moved_to).await.unwrap();
    assert_eq!(r.shell.instances().len(), 2);
    r.shell.join_instance(&moved.moved_to).await.unwrap();
    assert_eq!(r.shell.instances().len(), 2, "opened, not added twice");
    assert!(r.shell.instances().iter().any(|i| i.origin.as_str() == NEW));
}

#[tokio::test]
async fn the_local_entry_is_not_asked_while_its_server_is_not_ready() {
    let r = local_rig();
    let id = r.entry();
    r.api.set_moved(URL, facts(NEW, None));
    r.fake.set_state(crate::localserver::State::Stopped);
    assert_eq!(r.shell.moved_of(&id).await.unwrap(), None);
}
