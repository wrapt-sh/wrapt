//! module-conformance against the fixture workspace, one mutation per test.

use crate::support;

use std::process::Command;

use rstest::rstest;
use support::Fixture;

const TASKS_API_LIB: &str = "crates/modules/tasks/api/src/lib.rs";
const TASKS_IMPL_LIB: &str = "crates/modules/tasks/impl/src/lib.rs";
const TASKS_ADAPTER: &str = "crates/apps/app/src/modules/tasks.rs";
const MODULES_MOD: &str = "crates/apps/app/src/modules/mod.rs";
const PLUGINS_GEN: &str = "crates/apps/app/src/plugins_gen.rs";
const TASKS_IMPL_TOML: &str = "crates/modules/tasks/impl/Cargo.toml";
const TASKS_API_TOML: &str = "crates/modules/tasks/api/Cargo.toml";

/// `(check id, module)` pairs of every finding, in report order.
fn found(f: &Fixture) -> Vec<(String, String)> {
    f.conformance()
        .findings
        .iter()
        .map(|x| (x.check.to_string(), x.module.clone()))
        .collect()
}

fn pair(id: &str, module: &str) -> (String, String) {
    (id.to_string(), module.to_string())
}

#[test]
fn fixture_passes_with_two_modules_checked() {
    let report = Fixture::new().conformance();
    assert_eq!(report.lines(), Vec::<String>::new());
    assert_eq!(
        report.summary(),
        "module-conformance: ok, 2 modules checked"
    );
}

#[test]
fn default_checks_are_the_seven_of_the_plan_in_order() {
    let ids: Vec<&str> = xtask::conformance::default_checks()
        .iter()
        .map(|c| c.id())
        .collect();
    assert_eq!(
        ids,
        [
            "pair",
            "name",
            "impl-uses-api",
            "workspace-lints",
            "api-docs",
            "adapter",
            "authz-matrix"
        ]
    );
    assert!(
        xtask::conformance::default_checks()
            .iter()
            .all(|c| !c.description().is_empty())
    );
}

#[test]
fn module_dir_holding_only_a_library_is_skipped() {
    let f = Fixture::new();
    f.add_crate("crates/modules/ab/stats", "wrapt-ab-stats", "");
    f.add_member("crates/modules/ab/stats");
    let report = f.conformance();
    assert_eq!(report.lines(), Vec::<String>::new());
    assert_eq!(
        report.summary(),
        "module-conformance: ok, 2 modules checked"
    );
}

#[test]
fn module_dir_with_api_and_a_library_still_fails_pair() {
    let f = Fixture::new();
    f.add_crate("crates/modules/ab/stats", "wrapt-ab-stats", "");
    f.add_member("crates/modules/ab/stats");
    f.add_crate("crates/modules/ab/api", "wrapt-ab-api", "");
    f.add_member("crates/modules/ab/api");
    assert!(found(&f).contains(&pair("pair", "ab")), "{:?}", found(&f));
}

#[test]
fn missing_impl_crate_fails_pair() {
    let f = Fixture::new();
    f.remove_dir("crates/modules/notes/impl");
    f.remove_member("crates/modules/notes/impl");
    assert_eq!(found(&f), vec![pair("pair", "notes")]);
    let line = &f.conformance().lines()[0];
    assert!(line.contains("impl/"), "{line}");
    assert!(line.contains("workspace member"), "{line}");
}

#[test]
fn impl_directory_that_is_not_a_member_fails_pair() {
    let f = Fixture::new();
    f.remove_member("crates/modules/notes/impl");
    assert_eq!(found(&f), vec![pair("pair", "notes")]);
}

#[test]
fn unregistered_module_name_fails_name() {
    let f = Fixture::new();
    std::fs::rename(
        f.path("crates/modules/tasks"),
        f.path("crates/modules/sample"),
    )
    .expect("rename");
    f.replace(
        "Cargo.toml",
        "crates/modules/tasks/api",
        "crates/modules/sample/api",
    );
    f.replace(
        "Cargo.toml",
        "crates/modules/tasks/impl",
        "crates/modules/sample/impl",
    );
    f.replace(
        "crates/modules/notes/impl/Cargo.toml",
        "../../tasks/api",
        "../../sample/api",
    );
    let report = f.conformance();
    assert!(
        report.findings.iter().any(|x| x.check == "name"
            && x.module == "sample"
            && x.message.contains("not a registered module")),
        "{:?}",
        report.lines()
    );
    // name + the three adapter findings of the renamed module (no adapter, no `mod`, no call) +
    // the two earlier ones (the dependency path and the matrix name stay consistent).
    assert_eq!(report.summary(), "module-conformance: 6 violation(s)");
}

#[test]
fn misnamed_crate_fails_name() {
    let f = Fixture::new();
    f.replace(
        TASKS_IMPL_TOML,
        "name = \"wrapt-tasks\"",
        "name = \"wrapt-tasks-impl\"",
    );
    let findings = f.conformance().findings;
    assert!(findings.iter().all(|x| x.check == "name"), "{findings:?}");
    assert!(findings[0].message.contains("wrapt-tasks"));
}

#[test]
fn impl_without_dependency_on_its_api_fails() {
    let f = Fixture::new();
    f.replace(
        TASKS_IMPL_TOML,
        "wrapt-tasks-api = { path = \"../api\" }\n",
        "",
    );
    assert_eq!(found(&f), vec![pair("impl-uses-api", "tasks")]);
}

#[test]
fn impl_with_only_a_dev_dependency_on_its_api_fails() {
    let f = Fixture::new();
    f.replace(
        TASKS_IMPL_TOML,
        "[dependencies]\nwrapt-tasks-api = { path = \"../api\" }\n",
        "[dev-dependencies]\nwrapt-tasks-api = { path = \"../api\" }\n",
    );
    assert_eq!(found(&f), vec![pair("impl-uses-api", "tasks")]);
}

#[rstest]
#[case(TASKS_IMPL_TOML)]
#[case(TASKS_API_TOML)]
fn crate_without_workspace_lints_fails(#[case] manifest: &str) {
    let f = Fixture::new();
    f.replace(manifest, "[lints]\nworkspace = true\n", "");
    assert_eq!(found(&f), vec![pair("workspace-lints", "tasks")]);
}

#[test]
fn lints_table_without_workspace_true_fails() {
    let f = Fixture::new();
    f.replace(
        TASKS_IMPL_TOML,
        "[lints]\nworkspace = true\n",
        "[lints.rust]\nunused = \"warn\"\n",
    );
    assert_eq!(found(&f), vec![pair("workspace-lints", "tasks")]);
}

#[test]
fn api_crate_without_missing_docs_attribute_fails() {
    let f = Fixture::new();
    f.replace(TASKS_API_LIB, "#![warn(missing_docs)]\n", "");
    assert_eq!(found(&f), vec![pair("api-docs", "tasks")]);
}

#[rstest]
#[case("#![warn(missing_docs)]", true)]
#[case("#![deny(missing_docs)]", true)]
#[case("#![forbid(missing_docs)]", true)]
#[case("#![warn(unused_imports, missing_docs)]", true)]
#[case("#![allow(missing_docs)]", false)]
#[case("#![warn(unused_imports)]", false)]
#[case("#![cfg_attr(test, warn(missing_docs))]", false)]
fn missing_docs_spellings(#[case] attr: &str, #[case] passes: bool) {
    let f = Fixture::new();
    f.replace(TASKS_API_LIB, "#![warn(missing_docs)]", attr);
    let got = found(&f);
    if passes {
        assert_eq!(got, Vec::new(), "{attr}");
    } else {
        assert_eq!(got, vec![pair("api-docs", "tasks")], "{attr}");
    }
}

#[test]
fn missing_docs_in_a_comment_does_not_count() {
    let f = Fixture::new();
    f.replace(
        TASKS_API_LIB,
        "#![warn(missing_docs)]",
        "// #![warn(missing_docs)]",
    );
    assert_eq!(found(&f), vec![pair("api-docs", "tasks")]);
}

#[rstest]
#[case("pub const SCHEMA: &str = \"tasks\";\npub fn migrator_spec() {}", true)]
#[case(
    "mod inner { pub const SCHEMA: &str = \"t\"; pub fn migrator_spec() {} }\npub use inner::{SCHEMA, migrator_spec};",
    true
)]
#[case("pub fn migrator_spec() {}", false)]
#[case("pub const SCHEMA: &str = \"tasks\";", false)]
#[case("const SCHEMA: &str = \"tasks\";\npub fn migrator_spec() {}", false)]
#[case("pub const SCHEMA: &str = \"tasks\";\nfn migrator_spec() {}", false)]
#[case("pub const SCHEMA: &str = \"tasks\";\npub fn register() {}", false)]
fn impl_root_registration_items(#[case] body: &str, #[case] passes: bool) {
    let f = Fixture::new();
    f.write(TASKS_IMPL_LIB, &format!("//! Impl.\n{body}\n"));
    let got = found(&f);
    if passes {
        assert_eq!(got, Vec::new(), "{body}");
    } else {
        assert_eq!(got, vec![pair("adapter", "tasks")], "{body}");
        let line = &f.conformance().lines()[0];
        assert!(line.contains(TASKS_IMPL_LIB), "{line}");
    }
}

#[test]
fn missing_adapter_file_fails_naming_it() {
    let f = Fixture::new();
    f.remove_file(TASKS_ADAPTER);
    assert_eq!(found(&f), vec![pair("adapter", "tasks")]);
    let line = &f.conformance().lines()[0];
    assert!(line.contains(TASKS_ADAPTER), "{line}");
    assert!(
        line.contains("pub(crate) fn register(app: &mut AppBuilder, late: &Lates)"),
        "{line}"
    );
}

#[rstest]
#[case("pub(crate) fn register(app: &mut AppBuilder) {}", true)]
#[case(
    "pub(crate) fn register(app: &mut AppBuilder) { app.module(\"tasks\", S); }",
    true
)]
#[case("pub fn register(app: &mut AppBuilder) {}", false)]
#[case("fn register(app: &mut AppBuilder) {}", false)]
#[case("pub(crate) fn setup(app: &mut AppBuilder) {}", false)]
#[case("mod inner { pub(crate) fn register() {} }", false)]
#[case("", false)]
fn adapter_register_shapes(#[case] body: &str, #[case] passes: bool) {
    let f = Fixture::new();
    f.write(TASKS_ADAPTER, &format!("//! Adapter.\n{body}\n"));
    let got = found(&f);
    if passes {
        assert_eq!(got, Vec::new(), "{body}");
    } else {
        assert_eq!(got, vec![pair("adapter", "tasks")], "{body}");
        let line = &f.conformance().lines()[0];
        assert!(line.contains(TASKS_ADAPTER), "{line}");
    }
}

#[test]
fn mod_rs_without_the_mod_declaration_fails() {
    let f = Fixture::new();
    f.replace(MODULES_MOD, "mod tasks;\n", "");
    assert_eq!(found(&f), vec![pair("adapter", "tasks")]);
    let line = &f.conformance().lines()[0];
    assert!(line.contains(MODULES_MOD), "{line}");
    assert!(line.contains("mod tasks;"), "{line}");
}

#[rstest]
#[case("    crate::modules::notes::register(app, &lates);\n", "notes")]
#[case("    crate::modules::tasks::register(app, &lates);\n", "tasks")]
fn the_generated_function_without_the_call_fails(#[case] line: &str, #[case] module: &str) {
    let f = Fixture::new();
    f.replace(PLUGINS_GEN, line, "");
    assert_eq!(found(&f), vec![pair("adapter", module)]);
    let out = &f.conformance().lines()[0];
    assert!(out.contains(PLUGINS_GEN), "{out}");
    assert!(out.contains(&format!("{module}::register")), "{out}");
}

#[test]
fn a_call_outside_the_generated_function_does_not_count() {
    let f = Fixture::new();
    f.replace(
        PLUGINS_GEN,
        "    crate::modules::tasks::register(app, &lates);\n",
        "",
    );
    f.append(
        PLUGINS_GEN,
        "\nfn other(app: &mut AppBuilder) { crate::modules::tasks::register(app, &Lates::new()); }\n",
    );
    assert_eq!(found(&f), vec![pair("adapter", "tasks")]);
}

#[test]
fn missing_mod_rs_fails_every_module() {
    let f = Fixture::new();
    f.remove_file(MODULES_MOD);
    assert_eq!(
        found(&f),
        vec![pair("adapter", "notes"), pair("adapter", "tasks")]
    );
    assert!(f.conformance().lines()[0].contains(MODULES_MOD));
}

#[test]
fn missing_plugins_gen_fails_every_module() {
    let f = Fixture::new();
    f.remove_file(PLUGINS_GEN);
    assert_eq!(
        found(&f),
        vec![pair("adapter", "notes"), pair("adapter", "tasks")]
    );
    assert!(f.conformance().lines()[0].contains(PLUGINS_GEN));
}

#[test]
fn tasks_is_a_registered_module_name() {
    assert!(xtask::conformance::REGISTERED_MODULES.contains(&"tasks"));
}

#[test]
fn findings_are_sorted_and_summarised() {
    let f = Fixture::new();
    f.write(TASKS_IMPL_LIB, "//! Impl.\n");
    f.replace(TASKS_API_LIB, "#![warn(missing_docs)]\n", "");
    let report = f.conformance();
    let lines = report.lines();
    let mut sorted = lines.clone();
    sorted.sort();
    assert_eq!(lines, sorted);
    assert_eq!(report.summary(), "module-conformance: 2 violation(s)");
    assert!(lines.iter().all(|l| l.starts_with("error: [")), "{lines:?}");
}

#[test]
fn no_modules_directory_means_zero_modules_checked() {
    let f = Fixture::new();
    for m in ["tasks", "notes"] {
        f.remove_dir(&format!("crates/modules/{m}"));
        f.remove_member(&format!("crates/modules/{m}/api"));
        f.remove_member(&format!("crates/modules/{m}/impl"));
    }
    f.remove_dir("crates/modules");
    assert_eq!(
        f.conformance().summary(),
        "module-conformance: ok, 0 modules checked"
    );
}

#[test]
fn binary_exits_1_with_findings_and_0_when_clean() {
    let f = Fixture::new();
    let run = |f: &Fixture| {
        Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(["module-conformance", "--manifest-path"])
            .arg(f.manifest())
            .output()
            .expect("run xtask")
    };
    let ok = run(&f);
    assert_eq!(ok.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&ok.stdout).contains("module-conformance: ok, 2 modules checked")
    );

    f.write(TASKS_IMPL_LIB, "//! Impl.\n");
    let bad = run(&f);
    let stdout = String::from_utf8_lossy(&bad.stdout);
    assert_eq!(bad.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("error: [adapter] module tasks:"),
        "{stdout}"
    );
    assert!(
        stdout.contains("module-conformance: 1 violation(s)"),
        "{stdout}"
    );
}

#[test]
fn impl_without_authz_matrix_fails() {
    let f = Fixture::new();
    f.remove_file("crates/modules/notes/impl/authz_matrix.yaml");
    assert_eq!(found(&f), vec![pair("authz-matrix", "notes")]);
    let line = &f.conformance().lines()[0];
    assert!(
        line.contains("crates/modules/notes/impl/authz_matrix.yaml"),
        "{line}"
    );
    assert!(line.contains("authorization matrix"), "{line}");
    assert!(line.contains("ADR-0009"), "{line}");
    assert!(line.contains("module-author-guide.md"), "{line}");
}

#[rstest]
#[case("")]
#[case("\n\n  \n")]
#[case("# only a comment\n   # another\n\n")]
fn empty_or_comment_only_authz_matrix_fails(#[case] body: &str) {
    let f = Fixture::new();
    f.write("crates/modules/tasks/impl/authz_matrix.yaml", body);
    assert_eq!(found(&f), vec![pair("authz-matrix", "tasks")]);
}

#[test]
fn authz_matrix_with_one_content_line_passes() {
    let f = Fixture::new();
    f.write(
        "crates/modules/tasks/impl/authz_matrix.yaml",
        "# header\n\nactions: [read]\n",
    );
    assert_eq!(found(&f), Vec::<(String, String)>::new());
}
