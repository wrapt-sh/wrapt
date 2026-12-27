//! D10: every refusal of the registry builder, valid sets, and the visibility function.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use schemars::json_schema;
use support::tools::*;
use support::*;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_mcp::{RegistryError, ToolRegistry, visible};
use wrapt_mcp_api::{Access, ToolSpec, Toolset};

fn build(tools: Vec<ToolSpec>) -> Result<ToolRegistry, RegistryError> {
    ToolRegistry::builder().tools(tools).build()
}

fn refused(tools: Vec<ToolSpec>) -> RegistryError {
    build(tools).expect_err("the registry must refuse this set")
}

fn bad_name(name: &'static str) -> ToolSpec {
    read(name, Toolset::Tasks, &["tasks:read"])
}

#[test]
fn a_valid_set_builds() {
    let r = build(vec![
        fixture_read(),
        fixture_write(),
        comments_list(),
        comments_create(),
        read("wrapt.whoami", Toolset::Core, &[]),
        read("links.list", Toolset::Core, &["links:read"]),
    ])
    .unwrap();
    assert_eq!(r.len(), 6);
    assert!(r.get("tasks_fixture_read").is_some());
    assert!(
        r.get("tasks.fixture_read").is_none(),
        "lookup is by wire name"
    );
}

#[test]
fn names_must_match_the_grammar() {
    for name in [
        "Tasks.search",
        "tasks",
        "tasks.",
        ".search",
        "tasks.sea.rch",
        "tasks.Search",
        "1tasks.search",
        "tasks.1search",
        "tasks.sea-rch",
        "tasks search",
    ] {
        assert!(
            matches!(refused(vec![bad_name(name)]), RegistryError::BadName { .. }),
            "{name}"
        );
    }
}

#[test]
fn a_wire_name_over_48_characters_is_refused() {
    let ok: &'static str = "tasks.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"; // 6 + 42 = 48
    assert_eq!(ok.len(), 48);
    build(vec![bad_name(ok)]).unwrap();
    let long: &'static str = "tasks.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"; // 49
    assert!(matches!(
        refused(vec![bad_name(long)]),
        RegistryError::NameTooLong { len: 49, .. }
    ));
}

#[test]
fn duplicates_are_refused() {
    assert!(matches!(
        refused(vec![fixture_read(), fixture_read()]),
        RegistryError::Duplicate { .. }
    ));
}

#[test]
fn the_prefix_must_be_the_toolsets_module() {
    assert!(matches!(
        refused(vec![read("notes.search", Toolset::Tasks, &["tasks:read"])]),
        RegistryError::WrongPrefix { .. }
    ));
    assert!(matches!(
        refused(vec![read("tasks.search", Toolset::Core, &[])]),
        RegistryError::WrongPrefix { .. }
    ));
    for name in ["wrapt.x", "search.x", "activity.x", "links.x"] {
        build(vec![read(name, Toolset::Core, &[])]).unwrap();
    }
    // product-sql tools carry the product prefix
    build(vec![read(
        "product.run_sql",
        Toolset::ProductSql,
        &["product:read"],
    )])
    .unwrap();
    // write toolsets use the module's prefix too
    assert!(matches!(
        refused(vec![write(
            "notes.create",
            Toolset::TasksWrite,
            &["tasks:write"]
        )]),
        RegistryError::WrongPrefix { .. }
    ));
}

#[test]
fn title_and_description_are_checked() {
    assert!(matches!(
        refused(vec![ToolSpec {
            title: "",
            ..fixture_read()
        }]),
        RegistryError::EmptyTitle { .. }
    ));
    assert!(matches!(
        refused(vec![ToolSpec {
            description: "",
            ..fixture_read()
        }]),
        RegistryError::EmptyDescription { .. }
    ));
    let long: &'static str = Box::leak("x".repeat(1001).into_boxed_str());
    assert!(matches!(
        refused(vec![ToolSpec {
            description: long,
            ..fixture_read()
        }]),
        RegistryError::DescriptionTooLong { chars: 1001, .. }
    ));
    let max: &'static str = Box::leak("é".repeat(1000).into_boxed_str());
    build(vec![ToolSpec {
        description: max,
        ..fixture_read()
    }])
    .unwrap();
}

#[test]
fn at_most_eight_tools_per_toolset() {
    const NAMES: [&str; 9] = [
        "tasks.a", "tasks.b", "tasks.c", "tasks.d", "tasks.e", "tasks.f", "tasks.g", "tasks.h",
        "tasks.i",
    ];
    let tools = |n: usize| -> Vec<ToolSpec> {
        NAMES[..n]
            .iter()
            .map(|name| read(name, Toolset::Tasks, &["tasks:read"]))
            .collect()
    };
    build(tools(8)).unwrap();
    assert!(matches!(
        refused(tools(9)),
        RegistryError::TooManyTools { count: 9, .. }
    ));
}

#[test]
fn paired_toolsets_split_reads_and_writes() {
    assert!(matches!(
        refused(vec![read("tasks.x", Toolset::TasksWrite, &["tasks:read"])]),
        RegistryError::ReadInWriteToolset { .. }
    ));
    assert!(matches!(
        refused(vec![write("tasks.x", Toolset::Tasks, &["tasks:write"])]),
        RegistryError::WriteInReadToolset { .. }
    ));
    let outbound = ToolSpec {
        external_channel: true,
        ..base("crm.send", Toolset::Crm, Access::Outbound, &["crm:write"])
    };
    assert!(matches!(
        refused(vec![outbound.clone()]),
        RegistryError::WriteInReadToolset { .. }
    ));
    build(vec![ToolSpec {
        toolset: Toolset::CrmWrite,
        ..outbound
    }])
    .unwrap();
}

#[test]
fn product_sql_is_read_only() {
    let sql = read("product.run_sql", Toolset::ProductSql, &["product:read"]);
    build(vec![sql]).unwrap();
    assert!(matches!(
        refused(vec![write(
            "product.run_sql",
            Toolset::ProductSql,
            &["product:write"]
        )]),
        RegistryError::WriteInReadToolset { .. }
    ));
}

#[test]
fn core_and_internet_hold_reads_only() {
    assert!(matches!(
        refused(vec![write("wrapt.poke", Toolset::Core, &["harness:write"])]),
        RegistryError::WriteInReadToolset { .. }
    ));
    assert!(matches!(
        refused(vec![write(
            "internet.post",
            Toolset::Internet,
            &["internet:write"]
        )]),
        RegistryError::WriteInReadToolset { .. }
    ));
    let outbound = ToolSpec {
        external_channel: true,
        ..base(
            "internet.send",
            Toolset::Internet,
            Access::Outbound,
            &["internet:write"],
        )
    };
    assert!(matches!(
        refused(vec![outbound]),
        RegistryError::WriteInReadToolset { .. }
    ));
    build(vec![ToolSpec {
        external_channel: true,
        untrusted_output: true,
        ..read("internet.search", Toolset::Internet, &["internet:read"])
    }])
    .unwrap();
}

#[test]
fn inbox_review_and_comments_may_mix_reads_and_writes() {
    build(vec![comments_list(), comments_create()]).unwrap();
    build(vec![
        read("inbox.list", Toolset::Inbox, &["inbox:read"]),
        write("inbox.resolve", Toolset::Inbox, &["inbox:write"]),
        read("review.get", Toolset::Review, &["review:read"]),
        write("review.propose", Toolset::Review, &["review:write"]),
    ])
    .unwrap();
}

#[test]
fn a_write_tool_needs_its_modules_write_scope() {
    assert!(matches!(
        refused(vec![write("tasks.x", Toolset::TasksWrite, &["tasks:read"])]),
        RegistryError::MissingWriteScope { .. }
    ));
    assert!(matches!(
        refused(vec![write("tasks.x", Toolset::TasksWrite, &[])]),
        RegistryError::MissingWriteScope { .. }
    ));
    assert!(matches!(
        refused(vec![write(
            "tasks.x",
            Toolset::TasksWrite,
            &["notes:write"]
        )]),
        RegistryError::MissingWriteScope { .. }
    ));
}

fn with_input(input: fn() -> schemars::Schema) -> ToolSpec {
    ToolSpec {
        input,
        ..fixture_write()
    }
}

#[test]
fn a_write_tool_needs_the_write_arguments() {
    fn no_key() -> schemars::Schema {
        json_schema!({"type": "object", "properties": {
            "reason": {"type": "string"}, "confidence": {"type": "number"}}})
    }
    fn key_optional() -> schemars::Schema {
        json_schema!({"type": "object", "properties": {
            "idempotency_key": {"type": "string"}, "reason": {"type": "string"},
            "confidence": {"type": "number"}}})
    }
    fn key_not_a_string() -> schemars::Schema {
        json_schema!({"type": "object", "properties": {
            "idempotency_key": {"type": "integer"}, "reason": {"type": "string"},
            "confidence": {"type": "number"}}, "required": ["idempotency_key"]})
    }
    fn no_reason() -> schemars::Schema {
        json_schema!({"type": "object", "properties": {
            "idempotency_key": {"type": "string"}, "confidence": {"type": "number"}},
            "required": ["idempotency_key"]})
    }
    fn no_confidence() -> schemars::Schema {
        json_schema!({"type": "object", "properties": {
            "idempotency_key": {"type": "string"}, "reason": {"type": "string"}},
            "required": ["idempotency_key"]})
    }
    fn reason_required() -> schemars::Schema {
        json_schema!({"type": "object", "properties": {
            "idempotency_key": {"type": "string"}, "reason": {"type": "string"},
            "confidence": {"type": "number"}}, "required": ["idempotency_key", "reason"]})
    }
    for (label, input) in [
        ("no key", no_key as fn() -> schemars::Schema),
        ("key optional", key_optional),
        ("key not a string", key_not_a_string),
        ("no reason", no_reason),
        ("no confidence", no_confidence),
        ("reason required", reason_required),
    ] {
        assert!(
            matches!(
                refused(vec![with_input(input)]),
                RegistryError::BadWriteInput { .. }
            ),
            "{label}"
        );
    }
    build(vec![with_input(write_input)]).unwrap();
}

#[test]
fn an_outbound_tool_needs_the_external_channel_flag() {
    let outbound = base(
        "crm.send",
        Toolset::CrmWrite,
        Access::Outbound,
        &["crm:write"],
    );
    assert!(matches!(
        refused(vec![outbound.clone()]),
        RegistryError::OutboundNotExternal { .. }
    ));
    build(vec![ToolSpec {
        external_channel: true,
        ..outbound
    }])
    .unwrap();
}

#[test]
fn schemas_must_be_object_schemas_that_compile() {
    fn boolean() -> schemars::Schema {
        json_schema!(true)
    }
    fn string_type() -> schemars::Schema {
        json_schema!({"type": "string"})
    }
    fn no_type() -> schemars::Schema {
        json_schema!({"properties": {}})
    }
    fn bad_pattern() -> schemars::Schema {
        json_schema!({"type": "object", "properties": {"a": {"type": "string", "pattern": "("}}})
    }
    for (label, input) in [
        ("boolean", boolean as fn() -> schemars::Schema),
        ("string", string_type),
        ("untyped", no_type),
        ("pattern", bad_pattern),
    ] {
        let err = refused(vec![ToolSpec {
            input,
            ..fixture_read()
        }]);
        assert!(
            matches!(err, RegistryError::BadSchema { which: "input", .. }),
            "{label}: {err}"
        );
        let err = refused(vec![ToolSpec {
            output: input,
            ..fixture_read()
        }]);
        assert!(
            matches!(
                err,
                RegistryError::BadSchema {
                    which: "output",
                    ..
                }
            ),
            "{label}: {err}"
        );
    }
}

#[test]
fn scope_strings_must_parse() {
    for scope in [
        "tasks",
        "tasks:own",
        "nosuch:read",
        "dc:nosuch",
        "dc:",
        ":read",
    ] {
        let scopes: &'static [&'static str] =
            Box::leak(vec!["tasks:read", scope].into_boxed_slice());
        assert!(
            matches!(
                refused(vec![ToolSpec {
                    scopes,
                    ..fixture_read()
                }]),
                RegistryError::BadScope { .. }
            ),
            "{scope}"
        );
    }
    build(vec![ToolSpec {
        scopes: &["tasks:read", "dc:crm.pii", "links:read"],
        ..fixture_read()
    }])
    .unwrap();
}

#[test]
fn a_module_tool_needs_a_scope_of_its_own_module() {
    assert!(matches!(
        refused(vec![read("tasks.x", Toolset::Tasks, &[])]),
        RegistryError::MissingModuleScope { .. }
    ));
    assert!(matches!(
        refused(vec![read("tasks.x", Toolset::Tasks, &["notes:read"])]),
        RegistryError::MissingModuleScope { .. }
    ));
    assert!(matches!(
        refused(vec![read("tasks.x", Toolset::Tasks, &["dc:crm.pii"])]),
        RegistryError::MissingModuleScope { .. }
    ));
}

// ---- visibility ----

fn names(r: &ToolRegistry, who: &wrapt_core::auth::Authenticated) -> Vec<String> {
    r.tools()
        .iter()
        .filter(|t| visible(t, &who.principal))
        .map(|t| t.spec().name.to_owned())
        .collect()
}

fn full() -> ToolRegistry {
    build(vec![
        fixture_write(),
        fixture_read(),
        comments_create(),
        comments_list(),
        fixture_pii(),
        read("wrapt.whoami", Toolset::Core, &[]),
        read("links.list", Toolset::Core, &["links:read"]),
        read("tasks.aaa_first", Toolset::Tasks, &["tasks:read"]),
    ])
    .unwrap()
}

#[test]
fn order_is_toolset_order_then_name() {
    let r = full();
    let order: Vec<&str> = r.tools().iter().map(|t| t.spec().name).collect();
    assert_eq!(
        order,
        [
            "wrapt.whoami",
            "links.list",
            "tasks.aaa_first",
            "tasks.fixture_read",
            "tasks.fixture_write",
            "crm.fixture_pii",
            "comments.create",
            "comments.list",
        ]
    );
}

#[test]
fn a_session_sees_nothing() {
    assert!(names(&full(), &session_principal()).is_empty());
}

#[test]
fn a_pat_sees_the_tools_whose_module_scopes_it_holds() {
    let r = full();
    assert_eq!(
        names(&r, &pat(&["tasks:read"])),
        ["wrapt.whoami", "tasks.aaa_first", "tasks.fixture_read"]
    );
    // write scope implies read; write tools need it
    assert_eq!(
        names(&r, &pat(&["tasks:write"])),
        [
            "wrapt.whoami",
            "tasks.aaa_first",
            "tasks.fixture_read",
            "tasks.fixture_write"
        ]
    );
    assert_eq!(
        names(&r, &pat(&["links:read"])),
        ["wrapt.whoami", "links.list"]
    );
    assert_eq!(names(&r, &pat(&[])), ["wrapt.whoami"]);
    assert_eq!(names(&r, &cli_pat()).len(), 8);
}

#[test]
fn a_plugin_token_sees_the_tools_whose_module_scopes_it_holds_and_a_bare_service_account_sees_none()
{
    use wrapt_core::principal::{Principal, PrincipalKind, Role};
    let r = full();
    let plugin = |scopes: &[&str]| {
        Principal::new(
            wrapt_core::principal::SYSTEM_USER_ID,
            Role::Member,
            PrincipalKind::ServiceAccount,
        )
        .with_scopes(support::scope_set(scopes))
        .with_plugin("acme-scoring")
    };
    let seen = |p: &Principal| -> Vec<String> {
        r.tools()
            .iter()
            .filter(|t| visible(t, p))
            .map(|t| t.spec().name.to_owned())
            .collect()
    };
    assert_eq!(
        seen(&plugin(&["tasks:read"])),
        ["wrapt.whoami", "tasks.aaa_first", "tasks.fixture_read"]
    );
    assert_eq!(seen(&plugin(&[])), ["wrapt.whoami"]);
    // The same account without the plugin marker (the egress tier's) sees nothing.
    let bare = Principal::new(
        wrapt_core::principal::SYSTEM_USER_ID,
        Role::Member,
        PrincipalKind::ServiceAccount,
    )
    .with_scopes(support::scope_set(&["tasks:read"]));
    assert!(seen(&bare).is_empty());
}

#[test]
fn data_class_scopes_never_hide_a_tool() {
    let r = full();
    let without = names(&r, &pat(&["crm:read"]));
    assert!(without.contains(&"crm.fixture_pii".to_owned()));
    let mut classes = DataClassSet::empty();
    classes.insert(DataClass::CrmPii);
    let with = names(&r, &pat_with_classes(&["crm:read"], classes));
    assert_eq!(with, without);
}

#[test]
fn an_agent_needs_the_toolset_and_the_scopes() {
    let r = full();
    // no toolsets: core only (and only the core tools whose scopes it holds)
    assert_eq!(
        names(
            &r,
            &agent(&[], &["tasks:read", "tasks:write", "links:read"])
        ),
        ["wrapt.whoami", "links.list"]
    );
    // toolset granted but scope missing: hidden
    assert_eq!(
        names(&r, &agent(&["tasks", "tasks-write"], &["tasks:read"])),
        ["wrapt.whoami", "tasks.aaa_first", "tasks.fixture_read"]
    );
    // a write tool needs <module>:write, the write toolset alone is not enough
    assert_eq!(
        names(&r, &agent(&["tasks-write"], &["tasks:read"])),
        ["wrapt.whoami"]
    );
    assert_eq!(
        names(&r, &agent(&["tasks", "tasks-write"], &["tasks:write"])),
        [
            "wrapt.whoami",
            "tasks.aaa_first",
            "tasks.fixture_read",
            "tasks.fixture_write"
        ]
    );
    // comments mixes reads and writes in one toolset
    assert_eq!(
        names(&r, &agent(&["comments"], &["comments:read"])),
        ["wrapt.whoami", "comments.list"]
    );
}

#[test]
fn the_old_core_tool_names_are_hidden_aliases() {
    let r = build(vec![
        read("wrapt.whoami", Toolset::Core, &[]),
        read("wrapt.get", Toolset::Core, &["links:read"]),
    ])
    .unwrap();
    // `tools/call` of the pre-rename names reaches the renamed tools (ADR-0113, removed in RN2).
    assert_eq!(r.get("harness_whoami").unwrap().spec().name, "wrapt.whoami");
    assert_eq!(r.get("harness_get").unwrap().spec().name, "wrapt.get");
    // The Workplace-generation names too (ADR-0124, removed in WR3).
    assert_eq!(
        r.get("workplace_whoami").unwrap().spec().name,
        "wrapt.whoami"
    );
    assert_eq!(r.get("workplace_get").unwrap().spec().name, "wrapt.get");
    // The alias is not a tool of its own: the listing shows each tool once.
    assert_eq!(r.len(), 2);
    assert!(
        r.tools()
            .iter()
            .all(|t| !t.spec().name.starts_with("harness")
                && !t.spec().name.starts_with("workplace"))
    );
    assert!(r.get("old_other").is_none());
}

#[test]
fn a_hyphenated_plugin_id_prefixes_its_tools() {
    wrapt_core::agent::register_plugin_toolset("acme-helpdesk.read").unwrap();
    wrapt_core::principal::register_plugin_module("acme-helpdesk").unwrap();
    let toolset = Toolset::parse("acme-helpdesk.read").unwrap();
    assert_eq!(toolset.module(), Some("acme-helpdesk"));
    let r = build(vec![read(
        "acme-helpdesk.list",
        toolset,
        &["acme-helpdesk:read"],
    )])
    .unwrap();
    assert!(r.get("acme-helpdesk_list").is_some());
    // The prefix must still be the toolset's plugin id.
    assert!(matches!(
        refused(vec![read("acme.list", toolset, &["acme-helpdesk:read"])]),
        RegistryError::WrongPrefix { .. }
    ));
    // Hyphens are for the plugin segment only, and it still starts with a letter.
    for name in ["acme-helpdesk.list-all", "-acme.list", "1acme-x.list"] {
        assert!(
            matches!(
                refused(vec![read(name, toolset, &["acme-helpdesk:read"])]),
                RegistryError::BadName { .. }
            ),
            "{name}"
        );
    }
}
