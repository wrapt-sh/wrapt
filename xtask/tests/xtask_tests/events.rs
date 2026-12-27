//! `xtask events` (KR10b D23): the file layout, the drift check and the breaking-change check.
//! The breaking check runs against a temporary git repository. No test needs a database or builds
//! the server.

#![allow(clippy::expect_used)]

use std::fs;
use std::path::Path;
use std::process::Command as Process;

use clap::Parser;
use serde_json::{Value, json};
use tempfile::TempDir;
use xtask::events::{self, DIR, Exported, Mode, RETIRED, RetiredEvent};
use xtask::{Cli, Command};

fn parse(args: &[&str]) -> Result<Command, clap::Error> {
    let mut full = vec!["xtask", "events"];
    full.extend_from_slice(args);
    Cli::try_parse_from(full).map(|c| c.command)
}

fn schema(extra: &Value) -> Value {
    let mut base = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Example",
        "type": "object",
        "properties": {
            "number": {"type": "integer", "format": "int64"},
            "title": {"type": "string", "description": "The title."}
        },
        "required": ["number", "title"]
    });
    for (k, v) in extra.as_object().expect("object") {
        base[k] = v.clone();
    }
    base
}

fn exported(event_type: &str, version: u16, schema: Value) -> Exported {
    Exported {
        event_type: event_type.to_owned(),
        version,
        schema,
    }
}

fn catalog_text(items: &[Exported]) -> String {
    let list: Vec<Value> = items
        .iter()
        .map(|e| json!({"event_type": e.event_type, "version": e.version, "schema": e.schema}))
        .collect();
    serde_json::to_string(&list).expect("json")
}

fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

fn run(root: &TempDir, mode: Mode, items: &[Exported]) -> i32 {
    let text = catalog_text(items);
    events::run_with_retired(root.path(), mode, &[], || Ok(text.clone())).expect("runs")
}

#[test]
fn arguments() {
    let Command::Events {
        check,
        breaking,
        manifest_path,
    } = parse(&[]).expect("parses")
    else {
        panic!("not events");
    };
    assert!(!check);
    assert_eq!(breaking, None);
    assert_eq!(manifest_path, None);
    let Command::Events { check, .. } = parse(&["--check"]).expect("parses") else {
        panic!("not events");
    };
    assert!(check);
    let Command::Events { breaking, .. } = parse(&["--breaking", "origin/main"]).expect("parses")
    else {
        panic!("not events");
    };
    assert_eq!(breaking.as_deref(), Some("origin/main"));
    assert!(parse(&["--check", "--breaking", "origin/main"]).is_err());
}

#[test]
fn files_are_named_by_type_and_version() {
    assert_eq!(
        events::file_name("tasks.task.created", 1),
        "tasks.task.created.v1.json"
    );
    assert_eq!(DIR, "docs/events");
}

#[test]
fn the_catalog_text_is_parsed() {
    let items = vec![exported("a.b.c", 2, schema(&json!({})))];
    assert_eq!(
        events::parse_catalog(&catalog_text(&items)).expect("parses"),
        items
    );
    assert!(events::parse_catalog("not json").is_err());
}

#[test]
fn writing_creates_one_pretty_file_per_version_and_deletes_stale_ones() {
    let root = TempDir::new().expect("tempdir");
    let dir = root.path().join(DIR);
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(dir.join("old.type.v1.json"), "{}\n").expect("write");
    fs::write(dir.join("README.md"), "kept\n").expect("write");
    let s = schema(&json!({}));
    let items = vec![
        exported("a.b.c", 1, s.clone()),
        exported("a.b.c", 2, s.clone()),
        exported("x.y.z", 1, s.clone()),
    ];
    assert_eq!(run(&root, Mode::Write, &items), 0);
    assert_eq!(
        names(&dir),
        [
            "README.md",
            "a.b.c.v1.json",
            "a.b.c.v2.json",
            "x.y.z.v1.json"
        ]
    );
    let text = fs::read_to_string(dir.join("a.b.c.v1.json")).expect("read");
    assert!(text.ends_with("}\n") && !text.ends_with("\n\n"));
    assert!(text.contains("\n  \"type\""), "pretty-printed: {text}");
    assert_eq!(serde_json::from_str::<Value>(&text).expect("json"), s);
}

#[test]
fn check_passes_when_current_and_writes_nothing() {
    let root = TempDir::new().expect("tempdir");
    let items = vec![exported("a.b.c", 1, schema(&json!({})))];
    assert_eq!(run(&root, Mode::Write, &items), 0);
    assert_eq!(run(&root, Mode::Check, &items), 0);
}

#[test]
fn check_fails_for_a_missing_a_changed_and_an_extra_file() {
    let root = TempDir::new().expect("tempdir");
    let dir = root.path().join(DIR);
    let s = schema(&json!({}));
    let items = vec![exported("a.b.c", 1, s.clone()), exported("x.y.z", 1, s)];
    assert_eq!(run(&root, Mode::Write, &items), 0);

    fs::remove_file(dir.join("x.y.z.v1.json")).expect("rm");
    assert_eq!(run(&root, Mode::Check, &items), 1, "missing");
    assert!(!dir.join("x.y.z.v1.json").exists(), "check writes nothing");
    let problems = events::check_files_with(root.path(), &items, &[]).expect("check");
    assert_eq!(problems.len(), 1);
    assert!(problems[0].contains("x.y.z.v1.json"), "{problems:?}");

    assert_eq!(run(&root, Mode::Write, &items), 0);
    fs::write(dir.join("a.b.c.v1.json"), "{\"type\": \"string\"}\n").expect("write");
    assert_eq!(run(&root, Mode::Check, &items), 1, "changed");
    let problems = events::check_files_with(root.path(), &items, &[]).expect("check");
    assert!(problems[0].contains("a.b.c.v1.json"), "{problems:?}");

    assert_eq!(run(&root, Mode::Write, &items), 0);
    fs::write(dir.join("stale.v1.json"), "{}\n").expect("write");
    assert_eq!(run(&root, Mode::Check, &items), 1, "extra");
    let problems = events::check_files_with(root.path(), &items, &[]).expect("check");
    assert!(problems[0].contains("stale.v1.json"), "{problems:?}");
}

#[test]
fn check_fails_when_the_directory_is_missing() {
    let root = TempDir::new().expect("tempdir");
    let items = vec![exported("a.b.c", 1, schema(&json!({})))];
    assert_eq!(run(&root, Mode::Check, &items), 1);
}

// ---------------------------------------------------------------- retired event types

const OLD: RetiredEvent = RetiredEvent {
    event_type: "old.thing.created",
    version: 1,
    reason: "the module was removed; stored events keep their schema",
    adr: "ADR-0006",
};

fn run_retired(root: &TempDir, mode: Mode, items: &[Exported]) -> i32 {
    let text = catalog_text(items);
    events::run_with_retired(root.path(), mode, &[OLD], || Ok(text.clone())).expect("runs")
}

fn retired_root() -> TempDir {
    let root = TempDir::new().expect("tempdir");
    let dir = root.path().join(DIR);
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join("old.thing.created.v1.json"),
        "{\"type\": \"object\"}\n",
    )
    .expect("write");
    root
}

#[test]
fn writing_keeps_a_retired_file_and_still_deletes_a_stale_one() {
    let root = retired_root();
    let dir = root.path().join(DIR);
    fs::write(dir.join("stale.v1.json"), "{}\n").expect("write");
    let items = vec![exported("a.b.c", 1, schema(&json!({})))];
    assert_eq!(run_retired(&root, Mode::Write, &items), 0);
    assert_eq!(names(&dir), ["a.b.c.v1.json", "old.thing.created.v1.json"]);
    let kept = fs::read_to_string(dir.join("old.thing.created.v1.json")).expect("read");
    assert_eq!(kept, "{\"type\": \"object\"}\n", "content untouched");
}

#[test]
fn check_passes_with_a_retired_file_that_is_not_in_the_catalog() {
    let root = retired_root();
    let items = vec![exported("a.b.c", 1, schema(&json!({})))];
    assert_eq!(run_retired(&root, Mode::Write, &items), 0);
    assert_eq!(run_retired(&root, Mode::Check, &items), 0);
}

#[test]
fn check_fails_when_a_retired_file_is_missing() {
    let root = retired_root();
    let items = vec![exported("a.b.c", 1, schema(&json!({})))];
    assert_eq!(run_retired(&root, Mode::Write, &items), 0);
    fs::remove_file(root.path().join(DIR).join("old.thing.created.v1.json")).expect("rm");
    assert_eq!(run_retired(&root, Mode::Check, &items), 1);
    let problems = events::check_files_with(root.path(), &items, &[OLD]).expect("check");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("old.thing.created.v1.json"),
        "{problems:?}"
    );
    assert!(problems[0].contains("git history"), "{problems:?}");
}

#[test]
fn check_fails_when_a_retired_type_is_registered_again() {
    let root = retired_root();
    let items = vec![exported("old.thing.created", 1, schema(&json!({})))];
    events::run_with_retired(root.path(), Mode::Write, &[], || Ok(catalog_text(&items)))
        .expect("runs");
    let problems = events::check_files_with(root.path(), &items, &[OLD]).expect("check");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("RETIRED"), "{problems:?}");
    // another version of the same type is not retired
    let v2 = vec![exported("old.thing.created", 2, schema(&json!({})))];
    events::run_with_retired(root.path(), Mode::Write, &[OLD], || Ok(catalog_text(&v2)))
        .expect("runs");
    assert!(
        events::check_files_with(root.path(), &v2, &[OLD])
            .expect("check")
            .is_empty()
    );
}

#[test]
fn the_retired_table_is_complete() {
    assert_eq!(RETIRED.len(), 6);
    for r in RETIRED {
        assert!(
            r.event_type.starts_with("samples.sample.")
                || r.event_type.starts_with("threads.project."),
            "{r:?}"
        );
        assert_eq!(r.version, 1);
        assert!(!r.reason.trim().is_empty());
        assert!(r.adr.starts_with("ADR-"));
    }
    for t in ["created", "updated", "archived"] {
        let name = format!("threads.project.{t}");
        assert!(RETIRED.iter().any(|r| r.event_type == name), "{name}");
    }
}

#[test]
fn registering_a_retired_threads_project_type_again_fails_the_check() {
    let root = TempDir::new().expect("tempdir");
    let dir = root.path().join(DIR);
    fs::create_dir_all(&dir).expect("mkdir");
    for r in RETIRED {
        fs::write(dir.join(r.file_name()), "{\"type\": \"object\"}\n").expect("write");
    }
    // Every retired file is present and nothing is registered: the check is clean.
    assert!(
        events::check_files_with(root.path(), &[], RETIRED)
            .expect("check")
            .is_empty()
    );
    let items = vec![exported("threads.project.created", 1, schema(&json!({})))];
    let problems = events::check_files_with(root.path(), &items, RETIRED).expect("check");
    assert!(
        problems
            .iter()
            .any(|p| p.contains("threads.project.created") && p.contains("RETIRED")),
        "{problems:?}"
    );
}

// ---------------------------------------------------------------- --breaking

fn git(dir: &Path, args: &[&str]) {
    let status = Process::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?}");
}

/// A repository whose first commit holds `base` as `docs/events/a.b.c.v1.json` (or no events
/// directory for `None`) and whose working tree then holds `head` there (`None` removes it).
fn repo(base: Option<&Value>, head: Option<&Value>) -> TempDir {
    let root = TempDir::new().expect("tempdir");
    git(root.path(), &["init", "-q", "-b", "main"]);
    fs::write(root.path().join("README"), "x\n").expect("write");
    if let Some(base) = base {
        let dir = root.path().join(DIR);
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("a.b.c.v1.json"), events::render(base)).expect("write");
    }
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-q", "-m", "base"]);
    let file = root.path().join(DIR).join("a.b.c.v1.json");
    match head {
        Some(head) => {
            fs::create_dir_all(root.path().join(DIR)).expect("mkdir");
            fs::write(file, events::render(head)).expect("write");
        }
        None => {
            let _ = fs::remove_file(file);
        }
    }
    root
}

fn breaking(base: &Value, head: &Value) -> Vec<String> {
    let root = repo(Some(base), Some(head));
    events::breaking_against(root.path(), "HEAD").expect("compares")
}

fn assert_breaking(base: &Value, head: &Value, needle: &str) {
    let problems = breaking(base, head);
    assert!(
        problems.iter().any(|p| p.contains(needle)),
        "expected a problem mentioning `{needle}`, got {problems:?}"
    );
    assert!(
        problems.iter().all(|p| p.contains("a.b.c.v1.json")),
        "{problems:?}"
    );
}

fn assert_allowed(base: &Value, head: &Value) {
    let problems = breaking(base, head);
    assert!(problems.is_empty(), "{problems:?}");
}

fn with_defs(defs: &Value) -> Value {
    schema(&json!({"$defs": defs}))
}

#[test]
fn a_removed_file_is_breaking() {
    let root = repo(Some(&schema(&json!({}))), None);
    let problems = events::breaking_against(root.path(), "HEAD").expect("compares");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("a.b.c.v1.json"), "{problems:?}");
}

#[test]
fn a_removed_property_is_breaking() {
    let head = schema(&json!({
        "properties": {"number": {"type": "integer", "format": "int64"}},
        "required": ["number"]
    }));
    assert_breaking(&schema(&json!({})), &head, "title");
}

#[test]
fn a_changed_property_subschema_is_breaking() {
    let head = schema(&json!({
        "properties": {
            "number": {"type": "string"},
            "title": {"type": "string", "description": "The title."}
        }
    }));
    assert_breaking(&schema(&json!({})), &head, "number");
}

#[test]
fn a_required_entry_that_is_no_longer_required_is_breaking() {
    let head = schema(&json!({"required": ["number"]}));
    assert_breaking(&schema(&json!({})), &head, "title");
}

#[test]
fn a_property_newly_added_to_required_is_breaking() {
    let base = schema(&json!({"required": ["number"]}));
    let head = schema(&json!({}));
    assert_breaking(&base, &head, "title");
}

#[test]
fn a_new_required_property_is_breaking() {
    let head = schema(&json!({
        "properties": {
            "number": {"type": "integer", "format": "int64"},
            "title": {"type": "string", "description": "The title."},
            "extra": {"type": "string"}
        },
        "required": ["number", "title", "extra"]
    }));
    assert_breaking(&schema(&json!({})), &head, "extra");
}

#[test]
fn a_changed_root_type_is_breaking() {
    let head = schema(&json!({"type": "array"}));
    assert_breaking(&schema(&json!({})), &head, "type");
}

#[test]
fn a_removed_or_changed_defs_entry_is_breaking() {
    let base = with_defs(&json!({"Status": {"type": "string", "enum": ["open", "done"]}}));
    assert_breaking(&base, &schema(&json!({})), "Status");
    let changed = with_defs(&json!({"Status": {"type": "string", "enum": ["open"]}}));
    assert_breaking(&base, &changed, "Status");
}

#[test]
fn a_new_optional_property_is_allowed() {
    let head = schema(&json!({
        "properties": {
            "number": {"type": "integer", "format": "int64"},
            "title": {"type": "string", "description": "The title."},
            "note": {"type": ["string", "null"]}
        }
    }));
    assert_allowed(&schema(&json!({})), &head);
}

#[test]
fn a_new_defs_entry_is_allowed() {
    let base = with_defs(&json!({"A": {"type": "string"}}));
    let head = with_defs(&json!({"A": {"type": "string"}, "B": {"type": "integer"}}));
    assert_allowed(&base, &head);
}

#[test]
fn a_changed_description_or_title_only_is_allowed() {
    let head = schema(&json!({
        "title": "Renamed",
        "properties": {
            "number": {"type": "integer", "format": "int64", "description": "New words."},
            "title": {"type": "string", "description": "Other words."}
        }
    }));
    assert_allowed(&schema(&json!({})), &head);
    // a property that is named `title` is a property, not a keyword
    let without =
        schema(&json!({"properties": {"number": {"type": "integer", "format": "int64"}}}));
    assert_breaking(&schema(&json!({})), &without, "title");
}

#[test]
fn a_new_file_is_allowed() {
    let root = repo(Some(&schema(&json!({}))), Some(&schema(&json!({}))));
    fs::write(
        root.path().join(DIR).join("a.b.c.v2.json"),
        events::render(&schema(&json!({"required": []}))),
    )
    .expect("write");
    let problems = events::breaking_against(root.path(), "HEAD").expect("compares");
    assert!(problems.is_empty(), "{problems:?}");
}

#[test]
fn the_first_run_has_no_base_directory() {
    let root = repo(None, Some(&schema(&json!({}))));
    let problems = events::breaking_against(root.path(), "HEAD").expect("compares");
    assert!(problems.is_empty(), "{problems:?}");
}

#[test]
fn an_unknown_revision_is_an_error() {
    let root = repo(None, None);
    assert!(events::breaking_against(root.path(), "no-such-rev").is_err());
}

// ---------------------------------------------------------------- PR review M3: every keyword

#[test]
fn a_changed_map_value_type_is_breaking() {
    let base = schema(&json!({"additionalProperties": {"type": "string"}}));
    let head = schema(&json!({"additionalProperties": {"type": "integer"}}));
    assert_breaking(&base, &head, "additionalProperties");
}

#[test]
fn a_changed_map_value_type_inside_a_property_is_breaking() {
    let with_map = |value: &str| {
        schema(&json!({"properties": {
            "number": {"type": "integer", "format": "int64"},
            "title": {"type": "string"},
            "labels": {"type": "object", "additionalProperties": {"type": value}}
        }}))
    };
    assert_breaking(&with_map("string"), &with_map("integer"), "labels");
}

#[test]
fn a_changed_or_removed_union_branch_is_breaking() {
    let branch = |name: &str| json!({"type": "object", "properties": {name: {"type": "string"}}});
    let base = schema(&json!({"oneOf": [branch("a"), branch("b")]}));
    assert_breaking(&base, &schema(&json!({"oneOf": [branch("a")]})), "oneOf");
    assert_breaking(
        &base,
        &schema(&json!({"oneOf": [branch("a"), branch("c")]})),
        "oneOf",
    );
    // a new keyword that narrows what decodes
    assert_breaking(
        &schema(&json!({})),
        &schema(&json!({"anyOf": [branch("a")]})),
        "anyOf",
    );
}

#[test]
fn a_changed_enum_const_ref_format_or_items_is_breaking() {
    let base = schema(&json!({"properties": {
        "number": {"type": "integer", "format": "int64"},
        "title": {"type": "string"},
        "kind": {"enum": ["a", "b"]},
        "tags": {"type": "array", "items": {"type": "string"}},
        "one": {"$ref": "#/$defs/A"}
    }}));
    let change = |property: &str, value: Value| {
        let mut head = base.clone();
        head["properties"][property] = value;
        head
    };
    assert_breaking(&base, &change("kind", json!({"enum": ["a"]})), "kind");
    assert_breaking(&base, &change("kind", json!({"const": "a"})), "kind");
    assert_breaking(
        &base,
        &change(
            "tags",
            json!({"type": "array", "items": {"type": "integer"}}),
        ),
        "tags",
    );
    assert_breaking(&base, &change("one", json!({"$ref": "#/$defs/B"})), "one");
    assert_breaking(
        &base,
        &change("number", json!({"type": "integer", "format": "int32"})),
        "number",
    );
    assert_breaking(
        &base,
        &change("title", json!({"type": "string", "maxLength": 5})),
        "title",
    );
}

#[test]
fn a_nested_property_type_change_inside_a_defs_entry_is_breaking() {
    let def = |kind: &str| {
        with_defs(&json!({"Inner": {"type": "object", "properties": {"n": {"type": kind}}}}))
    };
    assert_breaking(&def("integer"), &def("string"), "Inner");
}

#[test]
fn a_new_optional_property_inside_a_definition_is_allowed() {
    let base = with_defs(
        &json!({"Inner": {"type": "object", "properties": {"n": {"type": "integer"}}, "required": ["n"]}}),
    );
    let head = with_defs(&json!({"Inner": {"type": "object", "properties": {
        "n": {"type": "integer", "description": "words"},
        "m": {"type": "string"}
    }, "required": ["n"]}}));
    assert_allowed(&base, &head);
}

#[test]
fn a_new_required_property_inside_a_definition_is_breaking() {
    let base =
        with_defs(&json!({"Inner": {"type": "object", "properties": {"n": {"type": "integer"}}}}));
    let head = with_defs(&json!({"Inner": {"type": "object", "properties": {
        "n": {"type": "integer"}, "m": {"type": "string"}
    }, "required": ["m"]}}));
    assert_breaking(&base, &head, "Inner");
}

#[test]
fn documentation_annotations_anywhere_are_allowed_to_change() {
    let base = schema(&json!({
        "additionalProperties": {"type": "string", "description": "a"},
        "$comment": "x"
    }));
    let head = schema(&json!({
        "additionalProperties": {"type": "string", "description": "b", "examples": ["e"]},
        "$comment": "y",
        "description": "new"
    }));
    assert_allowed(&base, &head);
}
