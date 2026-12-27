//! `check::registrations`: what code registers must be in the manifest permissions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use wrapt_plugin_sdk::check::{Registered, ViolationKind, registrations};
use wrapt_plugin_sdk::manifest::{self, Manifest};

fn native() -> Manifest {
    manifest::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/good/native.json"),
    )
    .unwrap()
}

fn declared() -> Registered {
    Registered {
        tools: vec!["helpdesk_list_tickets".into()],
        toolsets: vec!["helpdesk.read".into()],
        scopes: vec!["notes:read".into(), "helpdesk:write".into()],
        settings: vec!["helpdesk.default_queue".into()],
        events_published: vec!["helpdesk.ticket.created".into()],
        events_consumed: vec!["notes.page.updated".into()],
        jobs: vec!["helpdesk.sweep".into()],
        data_classes: vec!["helpdesk:private".into()],
        search_providers: vec!["helpdesk".into()],
        review_handlers: vec!["helpdesk.ticket".into()],
    }
}

#[test]
fn registering_exactly_what_is_declared_is_clean() {
    assert_eq!(registrations(&native(), &declared()), vec![]);
}

#[test]
fn registering_nothing_is_clean() {
    assert_eq!(registrations(&native(), &Registered::default()), vec![]);
}

fn one(mutate: impl FnOnce(&mut Registered), kind: ViolationKind, name: &str) {
    let mut r = declared();
    mutate(&mut r);
    let v = registrations(&native(), &r);
    assert_eq!(v.len(), 1, "{v:?}");
    assert_eq!(v[0].kind, kind);
    assert_eq!(v[0].name, name);
    assert!(v[0].to_string().contains(name), "{}", v[0]);
}

#[test]
fn each_undeclared_registration_is_a_named_violation() {
    one(
        |r| r.tools.push("rogue_tool".into()),
        ViolationKind::ToolNotDeclared,
        "rogue_tool",
    );
    one(
        |r| r.toolsets.push("rogue.set".into()),
        ViolationKind::ToolsetNotDeclared,
        "rogue.set",
    );
    one(
        |r| r.scopes.push("crm:admin".into()),
        ViolationKind::ScopeNotDeclared,
        "crm:admin",
    );
    one(
        |r| r.settings.push("rogue.key".into()),
        ViolationKind::SettingNotDeclared,
        "rogue.key",
    );
    one(
        |r| r.events_published.push("rogue.event".into()),
        ViolationKind::EventPublishNotDeclared,
        "rogue.event",
    );
    one(
        |r| r.events_consumed.push("tasks.task.created".into()),
        ViolationKind::EventConsumeNotDeclared,
        "tasks.task.created",
    );
    one(
        |r| r.jobs.push("rogue.job".into()),
        ViolationKind::JobNotDeclared,
        "rogue.job",
    );
    one(
        |r| r.data_classes.push("crm.pii".into()),
        ViolationKind::DataClassNotDeclared,
        "crm.pii",
    );
    one(
        |r| r.search_providers.push("rogue".into()),
        ViolationKind::SearchProviderNotDeclared,
        "rogue",
    );
    one(
        |r| r.review_handlers.push("rogue.handler".into()),
        ViolationKind::ReviewHandlerNotDeclared,
        "rogue.handler",
    );
}

#[test]
fn publishing_is_not_consuming() {
    // `notes.page.updated` is consumed, not published, in the manifest.
    one(
        |r| r.events_published.push("notes.page.updated".into()),
        ViolationKind::EventPublishNotDeclared,
        "notes.page.updated",
    );
}

#[test]
fn violations_are_sorted_and_deduplicated() {
    let r = Registered {
        tools: vec!["b_tool".into(), "a_tool".into(), "b_tool".into()],
        ..Registered::default()
    };
    let v = registrations(&native(), &r);
    let names: Vec<&str> = v.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["a_tool", "b_tool"]);
}

#[test]
fn a_manifest_without_permissions_allows_nothing() {
    let m = manifest::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/good/native-minimal.json"),
    )
    .unwrap();
    let v = registrations(&m, &declared());
    assert_eq!(v.len(), 11);
}
