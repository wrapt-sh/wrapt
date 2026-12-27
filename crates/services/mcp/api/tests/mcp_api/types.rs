//! The tool types: toolset ids, wire names, error mapping.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt;

use wrapt_core::principal::TOOLSET_IDS;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_mcp_api::{Access, Outcome, ToolError, ToolOutput, Toolset, wire_name};

#[test]
fn toolset_ids_equal_core_in_order() {
    let ids: Vec<&str> = Toolset::ALL.iter().map(|t| t.id()).collect();
    assert_eq!(ids, TOOLSET_IDS);
}

/// The 33 built-in ids, frozen: wire strings never change.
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
fn legacy_ids_parse_to_consts_in_frozen_order() {
    assert_eq!(Toolset::ALL.len(), FROZEN.len());
    for (t, id) in Toolset::ALL.iter().zip(FROZEN) {
        assert_eq!(t.id(), id);
        assert_eq!(Toolset::parse(id), Some(*t));
    }
    assert_eq!(Toolset::parse("tasks-write"), Some(Toolset::TasksWrite));
    assert_eq!(FROZEN, TOOLSET_IDS);
    // Ordering is the registry order, as the enum's derived order was.
    let mut sorted = Toolset::ALL.to_vec();
    sorted.reverse();
    sorted.sort();
    assert_eq!(sorted, Toolset::ALL);
    // Consts work in patterns.
    assert!(matches!(Toolset::parse("crm"), Some(Toolset::Crm)));
}

#[test]
fn plugin_toolsets_parse_once_registered_and_sort_after_legacy() {
    assert_eq!(Toolset::parse("api-demo.read"), None);
    wrapt_core::agent::register_plugin_toolset("api-demo.read").unwrap();
    wrapt_core::agent::register_plugin_toolset("api-demo.write").unwrap();
    let read = Toolset::parse("api-demo.read").unwrap();
    let write = Toolset::parse("api-demo.write").unwrap();
    assert_eq!(read.id(), "api-demo.read");
    assert_eq!(read.module(), Some("api-demo"));
    assert!(!read.is_write() && write.is_write());
    assert!(read.is_paired());
    assert!(Toolset::Internet < read && read < write);
    for bad in [
        "nope",
        "Tasks",
        "demo.",
        ".x",
        "demo.read.extra",
        "api-demo.other",
        "tasks.x",
    ] {
        assert_eq!(Toolset::parse(bad), None, "{bad}");
    }
}

#[test]
fn toolset_parse_round_trips() {
    for t in Toolset::ALL {
        assert_eq!(Toolset::parse(t.id()), Some(*t));
    }
    assert_eq!(Toolset::parse("tasks_write"), None);
    assert_eq!(Toolset::parse(""), None);
}

#[test]
fn toolset_modules_and_write_flags() {
    assert_eq!(Toolset::Core.module(), None);
    assert_eq!(Toolset::Tasks.module(), Some("tasks"));
    assert_eq!(Toolset::TasksWrite.module(), Some("tasks"));
    assert_eq!(Toolset::ProductSql.module(), Some("product"));
    assert_eq!(Toolset::Inbox.module(), Some("inbox"));
    assert_eq!(Toolset::Review.module(), Some("review"));
    assert_eq!(Toolset::Comments.module(), Some("comments"));
    assert_eq!(Toolset::Internet.module(), Some("internet"));
    assert_eq!(Toolset::Ab.module(), Some("ab"));
    assert_eq!(Toolset::Boards.module(), Some("boards"));
    assert_eq!(Toolset::BoardsWrite.module(), Some("boards"));
    assert_eq!(Toolset::Campaigns.module(), Some("campaigns"));
    assert_eq!(Toolset::CampaignsWrite.module(), Some("campaigns"));
    assert_eq!(Toolset::CampaignsPartners.module(), Some("campaigns"));
    assert_eq!(Toolset::Outreach.module(), Some("outreach"));
    assert_eq!(Toolset::OutreachWrite.module(), Some("outreach"));
    let writes: Vec<&str> = Toolset::ALL
        .iter()
        .filter(|t| t.is_write())
        .map(|t| t.id())
        .collect();
    assert_eq!(
        writes,
        [
            "tasks-write",
            "notes-write",
            "meetings-write",
            "threads-write",
            "loops-write",
            "web-write",
            "product-write",
            "ab-write",
            "revenue-write",
            "crm-write",
            "boards-write",
            "campaigns-write",
            "campaigns-partners",
            "outreach-write"
        ]
    );
    assert!(!Toolset::ProductSql.is_write());
}

#[test]
fn wire_names_replace_the_dot() {
    assert_eq!(wire_name("tasks.search"), "tasks_search");
    assert_eq!(wire_name("wrapt.whoami"), "wrapt_whoami");
}

#[derive(Debug)]
struct Boom(ErrorCode);

impl fmt::Display for Boom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "secret detail for jo@wrapt.example")
    }
}

impl HasErrorCode for Boom {
    fn error_code(&self) -> ErrorCode {
        self.0
    }
}

#[test]
fn retryable_follows_the_code() {
    for code in ErrorCode::ALL {
        let e = ToolError::new(*code, "m");
        let expected = matches!(
            code,
            ErrorCode::RateLimited
                | ErrorCode::ServiceUnavailable
                | ErrorCode::IdempotencyInProgress
        );
        assert_eq!(e.retryable(), expected, "{code}");
    }
}

#[test]
fn module_errors_map_with_their_code() {
    let e = ToolError::from(Boom(ErrorCode::NotFound));
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(e.message.contains("secret detail"));
}

#[test]
fn server_errors_get_a_fixed_message() {
    for code in [ErrorCode::Internal, ErrorCode::ServiceUnavailable] {
        let e = ToolError::from(Boom(code));
        assert_eq!(e.code, code);
        assert!(!e.message.contains("secret"), "{}", e.message);
        assert!(!e.message.contains("wrapt.example"));
    }
}

#[test]
fn outputs_and_access() {
    let out = ToolOutput::ok(serde_json::json!({"a": 1}));
    assert_eq!(out.outcome, Outcome::Ok);
    assert_ne!(Access::Read, Access::Write);
    assert_eq!(Outcome::Proposed.as_str(), "proposed");
}
