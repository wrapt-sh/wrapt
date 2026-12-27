//! `tool_admitted` for built-in and plugin toolsets.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_mcp_api::{Access, Toolset, tool_admitted};

const FROZEN: [&str; 33] = [
    "core",
    "tasks",
    "tasks-write",
    "notes",
    "notes-write",
    "meetings",
    "meetings-write",
    "threads",
    "threads-write",
    "loops",
    "loops-write",
    "web",
    "web-write",
    "product",
    "product-write",
    "product-sql",
    "ab",
    "ab-write",
    "revenue",
    "revenue-write",
    "crm",
    "crm-write",
    "boards",
    "boards-write",
    "campaigns",
    "campaigns-write",
    "campaigns-partners",
    "outreach",
    "outreach-write",
    "inbox",
    "review",
    "comments",
    "internet",
];

#[test]
fn each_legacy_toolset_entry_admits_only_its_read_tools() {
    for id in FROZEN {
        let allowed = vec![format!("toolset:{id}")];
        let ts = Toolset::parse(id).unwrap();
        assert!(tool_admitted(&allowed, "x.read", ts, Access::Read), "{id}");
        assert!(
            !tool_admitted(&allowed, "x.write", ts, Access::Write),
            "{id}"
        );
        for other in FROZEN.iter().filter(|o| **o != id) {
            let ots = Toolset::parse(other).unwrap();
            assert!(
                !tool_admitted(&allowed, "x.read", ots, Access::Read),
                "{id} vs {other}"
            );
        }
    }
    let one = vec!["tool:tasks.create".to_owned()];
    assert!(tool_admitted(
        &one,
        "tasks.create",
        Toolset::TasksWrite,
        Access::Write
    ));
    assert!(!tool_admitted(
        &one,
        "tasks.list",
        Toolset::Tasks,
        Access::Read
    ));
    assert!(!tool_admitted(
        &["tasks".to_owned()],
        "t.l",
        Toolset::Tasks,
        Access::Read
    ));
}

#[test]
fn a_registered_plugin_toolset_is_admitted_like_a_legacy_one() {
    wrapt_core::agent::register_plugin_toolset("allow-demo.read").unwrap();
    let ts = Toolset::parse("allow-demo.read").unwrap();
    let allowed = vec!["toolset:allow-demo.read".to_owned()];
    assert!(tool_admitted(&allowed, "allow-demo.list", ts, Access::Read));
    assert!(!tool_admitted(
        &allowed,
        "allow-demo.set",
        ts,
        Access::Write
    ));
    assert!(!tool_admitted(
        &allowed,
        "tasks.list",
        Toolset::Tasks,
        Access::Read
    ));
}
