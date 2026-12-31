//! arch-check against the fixture workspace, one mutation per test.

use crate::support;

use std::process::Command;

use support::Fixture;

const NOTES_IMPL: &str = "crates/modules/notes/impl/Cargo.toml";
const TASKS_API: &str = "crates/modules/tasks/api/Cargo.toml";
const NOTES_API: &str = "crates/modules/notes/api/Cargo.toml";
const CORE: &str = "crates/platform/core/Cargo.toml";

const ADR_MESSAGE: &str = "error: wrapt-notes depends on wrapt-tasks (impl). \
Depend on wrapt-tasks-api and call TasksService instead.";

fn mutation_a(f: &Fixture) {
    f.replace(
        NOTES_IMPL,
        "[lints]",
        "wrapt-tasks = { path = \"../../tasks/impl\" }\n\n[lints]",
    );
}

/// The message for a non-member path dependency, as `check` words it.
fn path_error(krate: &str, dep: &str, path: &str) -> String {
    format!(
        "error: {krate} depends on {dep} through a path that is not a workspace member \
         ({path}). Add the crate to [workspace] members so arch-check classifies it, or \
         depend on a published crate."
    )
}

#[test]
fn fixture_passes() {
    let report = Fixture::new().arch();
    assert_eq!(report.violations, Vec::<String>::new());
    assert_eq!(report.summary(), "arch-check: ok, 7 crates checked");
}

#[test]
fn a_module_impl_depending_on_another_impl_fails_with_the_adr_message() {
    let f = Fixture::new();
    mutation_a(&f);
    assert_eq!(f.arch().violations, vec![ADR_MESSAGE.to_string()]);
}

#[test]
fn b_api_crate_depending_on_sqlx_fails() {
    let f = Fixture::new();
    f.replace(TASKS_API, "[lints]", "sqlx = \"0\"\n\n[lints]");
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-tasks-api depends on sqlx."),
        "{}",
        v[0]
    );
    assert!(v[0].contains("keep that code in the impl crate"));
}

#[test]
fn c_api_crate_depending_on_a_platform_crate_other_than_core_fails() {
    let f = Fixture::new();
    f.add_crate("crates/platform/telemetry", "wrapt-telemetry", "");
    f.add_member("crates/platform/telemetry");
    f.replace(
        TASKS_API,
        "[lints]",
        "wrapt-telemetry = { path = \"../../../platform/telemetry\" }\n\n[lints]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-tasks-api depends on wrapt-telemetry (platform layer 1)."),
        "{}",
        v[0]
    );
}

#[test]
fn d_core_depending_on_a_higher_platform_layer_fails() {
    let f = Fixture::new();
    f.add_crate("crates/platform/db", "wrapt-db", "");
    f.add_member("crates/platform/db");
    f.replace(
        CORE,
        "[lints]",
        "[dependencies]\nwrapt-db = { path = \"../db\" }\n\n[lints]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-core depends on wrapt-db (platform layer 2)."),
        "{}",
        v[0]
    );
}

#[test]
fn e_api_dev_dependency_cycle_fails_and_names_the_cycle() {
    let f = Fixture::new();
    f.replace(
        NOTES_API,
        "[lints]",
        "wrapt-tasks-api = { path = \"../../tasks/api\" }\n\n[lints]",
    );
    f.replace(
        TASKS_API,
        "[lints]",
        "[dev-dependencies]\nwrapt-notes-api = { path = \"../../notes/api\" }\n\n[lints]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with(
            "error: dependency cycle among -api crates: \
             wrapt-notes-api -> wrapt-tasks-api -> wrapt-notes-api."
        ),
        "{}",
        v[0]
    );
}

#[test]
fn f_member_outside_the_adr_layout_fails_as_unclassified() {
    let f = Fixture::new();
    f.add_crate("crates/misc/foo", "wrapt-foo", "");
    f.add_member("crates/misc/foo");
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-foo (crates/misc/foo) is an unclassified crate"),
        "{}",
        v[0]
    );
    assert!(v[0].contains("place it per ADR-0002 or add a rule to xtask"));
}

#[test]
fn g_crate_under_crates_that_is_not_a_member_fails() {
    let f = Fixture::new();
    f.add_crate("crates/modules/orphan/api", "wrapt-orphan-api", "");
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: crates/modules/orphan/api/Cargo.toml is not a workspace member."),
        "{}",
        v[0]
    );
}

fn core_with_optional_sqlx_feature(f: &Fixture) {
    f.replace(
        CORE,
        "[lints]",
        "[dependencies]\nsqlx = { version = \"0\", optional = true }\n\n\
         [features]\nsqlx = [\"dep:sqlx\"]\n\n[lints]",
    );
}

#[test]
fn h_api_crate_enabling_a_core_feature_that_pulls_sqlx_fails() {
    let f = Fixture::new();
    core_with_optional_sqlx_feature(&f);
    let v = f.arch().violations;
    assert_eq!(v, Vec::<String>::new());
    f.replace(
        TASKS_API,
        "wrapt-core = { path = \"../../../platform/core\" }",
        "wrapt-core = { path = \"../../../platform/core\", features = [\"sqlx\"] }",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
        "{}",
        v[0]
    );
}

const DEV_CORE_WITH_SQLX: &str = "[dev-dependencies]\n\
     wrapt-core = { path = \"../../../platform/core\", features = [\"sqlx\"] }\n\n[lints]";

fn assert_enables_core_sqlx(v: &[String]) {
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
        "{}",
        v[0]
    );
}

#[test]
fn m_api_dev_dependency_enabling_a_core_feature_next_to_a_plain_normal_one_fails() {
    let f = Fixture::new();
    core_with_optional_sqlx_feature(&f);
    f.replace(TASKS_API, "[lints]", DEV_CORE_WITH_SQLX);
    assert_enables_core_sqlx(&f.arch().violations);
}

#[test]
fn m_api_with_only_a_dev_dependency_enabling_a_core_feature_fails() {
    let f = Fixture::new();
    core_with_optional_sqlx_feature(&f);
    f.replace(
        TASKS_API,
        "[dependencies]\nwrapt-core = { path = \"../../../platform/core\" }\n\n[lints]",
        DEV_CORE_WITH_SQLX,
    );
    assert_enables_core_sqlx(&f.arch().violations);
}

#[test]
fn m_core_dev_dependencies_are_not_followed() {
    let f = Fixture::new();
    f.replace(
        CORE,
        "[lints]",
        "[dev-dependencies]\ntokio = \"1\"\n\n[lints]",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn api_crate_with_explicit_default_features_passes_when_core_default_is_clean() {
    let f = Fixture::new();
    core_with_optional_sqlx_feature(&f);
    f.replace(
        TASKS_API,
        "wrapt-core = { path = \"../../../platform/core\" }",
        "wrapt-core = { path = \"../../../platform/core\", default-features = true }",
    );
    let v = f.arch().violations;
    assert_eq!(v, Vec::<String>::new());
}

#[test]
fn i_api_default_feature_forwarding_core_sqlx_fails() {
    let f = Fixture::new();
    core_with_optional_sqlx_feature(&f);
    f.replace(
        TASKS_API,
        "[lints]",
        "[features]\ndefault = [\"wrapt-core/sqlx\"]\n\n[lints]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
        "{}",
        v[0]
    );
}

fn authz_between_api_and_core(f: &Fixture, authz_extra: &str, core_edge: &str) {
    core_with_optional_sqlx_feature(f);
    f.add_crate(
        "crates/platform/authz",
        "wrapt-authz",
        &format!("\n[dependencies]\nwrapt-core = {core_edge}\n{authz_extra}"),
    );
    f.add_member("crates/platform/authz");
    f.replace(
        TASKS_API,
        "[lints]",
        "wrapt-authz = { path = \"../../../platform/authz\" }\n\n[lints]",
    );
}

#[test]
fn j_authz_default_feature_forwarding_core_sqlx_fails() {
    let f = Fixture::new();
    authz_between_api_and_core(
        &f,
        "\n[features]\ndefault = [\"wrapt-core/sqlx\"]\n",
        "{ path = \"../core\" }",
    );
    let v = f.arch().violations;
    assert!(
        v.iter().any(|l| l.starts_with(
            "error: wrapt-tasks-api depends on wrapt-authz, whose feature `default` \
             enables `wrapt-core/sqlx`, which pulls in sqlx."
        )),
        "{v:?}"
    );
    assert!(
        v.iter()
            .any(|l| l.starts_with("error: wrapt-authz has feature `default`")),
        "{v:?}"
    );
}

#[test]
fn j_authz_edge_enabling_core_sqlx_fails() {
    let f = Fixture::new();
    authz_between_api_and_core(&f, "", "{ path = \"../core\", features = [\"sqlx\"] }");
    let v = f.arch().violations;
    assert!(
        v.iter().any(|l| l.starts_with(
            "error: wrapt-tasks-api depends on wrapt-authz, whose dependency on \
             `wrapt-core` enables feature `sqlx`, which pulls in sqlx."
        )),
        "{v:?}"
    );
    assert!(
        v.iter()
            .any(|l| l.starts_with("error: wrapt-authz depends on wrapt-core with feature `sqlx`")),
        "{v:?}"
    );
}

#[test]
fn authz_without_forwarding_passes_in_the_fixture() {
    let f = Fixture::new();
    authz_between_api_and_core(&f, "", "{ path = \"../core\" }");
    let v = f.arch().violations;
    assert_eq!(v, Vec::<String>::new());
}

#[test]
fn k_target_specific_core_feature_fails() {
    let f = Fixture::new();
    core_with_optional_sqlx_feature(&f);
    f.replace(
        TASKS_API,
        "[lints]",
        "[target.'cfg(target_os = \"linux\")'.dependencies]\n\
         wrapt-core = { path = \"../../../platform/core\", features = [\"sqlx\"] }\n\n[lints]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
        "{}",
        v[0]
    );
}

#[test]
fn k_target_specific_direct_forbidden_external_fails() {
    let f = Fixture::new();
    f.replace(
        TASKS_API,
        "[lints]",
        "[target.'cfg(unix)'.dependencies]\ntokio = { version = \"0\", package = \"sqlx\" }\n\n[lints]",
    );
    let v = f.arch().violations;
    assert!(
        v.iter()
            .any(|l| l.starts_with("error: wrapt-tasks-api depends on sqlx.")),
        "{v:?}"
    );
}

#[test]
fn l_excluded_path_wrapper_crate_fails() {
    let f = Fixture::new();
    f.write(
        "tools/sqlxwrap/Cargo.toml",
        "[package]\nname = \"sqlxwrap\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
         publish = false\n\n[dependencies]\nsqlx = \"0\"\n",
    );
    f.write("tools/sqlxwrap/src/lib.rs", "//! Wraps sqlx.\n");
    f.replace(
        "Cargo.toml",
        "exclude = []",
        "exclude = [\"tools/sqlxwrap\"]",
    );
    f.replace(
        TASKS_API,
        "[lints]",
        "sqlxwrap = { path = \"../../../../tools/sqlxwrap\" }\n\n[lints]",
    );
    assert_eq!(
        f.arch().violations,
        vec![path_error("wrapt-tasks-api", "sqlxwrap", "tools/sqlxwrap")]
    );
}

// ---- patches, replacements and `paths` overrides (D8) ----

const OVERRIDE_HELP: &str = "Add the crate to [workspace] members so arch-check classifies it, or \
     patch with a published crate.";

/// An excluded local crate `wrappers/sqlxwrap` that wraps sqlx, and an -api crate that
/// depends on a registry `sqlxwrap = "0.1.0"` which an override then redirects to it.
fn sqlx_wrapper_behind_a_registry_dependency(f: &Fixture) {
    f.write(
        "wrappers/sqlxwrap/Cargo.toml",
        "[package]\nname = \"sqlxwrap\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
         publish = false\n\n[dependencies]\nsqlx = \"0\"\n",
    );
    f.write("wrappers/sqlxwrap/src/lib.rs", "//! Wraps sqlx.\n");
    f.replace(
        "Cargo.toml",
        "exclude = []",
        "exclude = [\"wrappers/sqlxwrap\"]",
    );
    f.replace(TASKS_API, "[lints]", "sqlxwrap = \"0.1.0\"\n\n[lints]");
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

fn override_error(origin: &str, name: &str, path: &str) -> String {
    format!(
        "error: {origin} points {name} at a path that is not a workspace member ({path}). \
         {OVERRIDE_HELP}"
    )
}

#[test]
fn n_patch_in_the_root_manifest_to_a_non_member_path_fails() {
    let f = Fixture::new();
    sqlx_wrapper_behind_a_registry_dependency(&f);
    f.append(
        "Cargo.toml",
        "\n[patch.crates-io]\nsqlxwrap = { path = \"wrappers/sqlxwrap\" }\n",
    );
    assert_eq!(
        f.arch().violations,
        vec![override_error(
            "[patch.crates-io] in Cargo.toml",
            "sqlxwrap",
            "wrappers/sqlxwrap"
        )]
    );
}

#[test]
fn n_replace_in_the_root_manifest_to_a_non_member_path_fails() {
    let f = Fixture::new();
    sqlx_wrapper_behind_a_registry_dependency(&f);
    f.append(
        "Cargo.toml",
        "\n[replace]\n\"sqlxwrap:0.1.0\" = { path = \"wrappers/sqlxwrap\" }\n",
    );
    assert_eq!(
        f.arch().violations,
        vec![override_error(
            "[replace] in Cargo.toml",
            "sqlxwrap:0.1.0",
            "wrappers/sqlxwrap"
        )]
    );
}

#[test]
fn n_patch_in_the_cargo_config_to_a_non_member_path_fails() {
    let f = Fixture::new();
    sqlx_wrapper_behind_a_registry_dependency(&f);
    f.write(
        ".cargo/config.toml",
        "[patch.crates-io]\nsqlxwrap = { path = \"wrappers/sqlxwrap\" }\n",
    );
    assert_eq!(
        f.arch().violations,
        vec![override_error(
            "[patch.crates-io] in .cargo/config.toml",
            "sqlxwrap",
            "wrappers/sqlxwrap"
        )]
    );
}

#[test]
fn n_paths_override_in_the_cargo_config_names_the_package_and_fails() {
    let f = Fixture::new();
    sqlx_wrapper_behind_a_registry_dependency(&f);
    f.write(".cargo/config.toml", "paths = [\"wrappers/sqlxwrap\"]\n");
    assert_eq!(
        f.arch().violations,
        vec![override_error(
            "`paths` in .cargo/config.toml",
            "sqlxwrap",
            "wrappers/sqlxwrap"
        )]
    );
}

#[test]
fn n_legacy_cargo_config_without_the_extension_is_read_too() {
    let f = Fixture::new();
    sqlx_wrapper_behind_a_registry_dependency(&f);
    f.write(
        ".cargo/config",
        "paths = [\"./wrappers/../wrappers/sqlxwrap\"]\n",
    );
    assert_eq!(
        f.arch().violations,
        vec![override_error(
            "`paths` in .cargo/config",
            "sqlxwrap",
            "wrappers/sqlxwrap"
        )]
    );
}

#[test]
fn n_patch_pointing_at_a_workspace_member_passes() {
    let f = Fixture::new();
    f.append(
        "Cargo.toml",
        "\n[patch.crates-io]\nwrapt-core = { path = \"crates/platform/core\" }\n",
    );
    f.write(
        ".cargo/config.toml",
        "paths = [\"crates/platform/core\"]\n\n[patch.crates-io]\n\
         wrapt-core = { path = \"crates/platform/core\" }\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn n_git_patches_and_nested_cargo_directories_are_not_local_code() {
    let f = Fixture::new();
    f.append(
        "Cargo.toml",
        "\n[patch.crates-io]\nfoo = { git = \"https://git.example/foo\" }\n",
    );
    f.write(
        "crates/modules/tasks/api/.cargo/config.toml",
        "paths = [\"../../../../wrappers/sqlxwrap\"]\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn target_directories_are_not_scanned_for_stray_manifests() {
    let f = Fixture::new();
    f.write(
        "crates/modules/tasks/api/target/debug/stale/Cargo.toml",
        "[package]\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

const STRAY: &str = "crates/modules/tasks/impl/tests/fixtures/ws/Cargo.toml";

#[test]
fn manifests_under_workspace_exclude_are_not_stray() {
    let f = Fixture::new();
    f.write(STRAY, "[package]\nname = \"nested\"\nversion = \"0.1.0\"\n");
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with(&format!("error: {STRAY} is not a workspace member.")),
        "{}",
        v[0]
    );
    f.replace(
        "Cargo.toml",
        "exclude = []",
        "exclude = [\"crates/modules/tasks/impl/tests/fixtures\"]",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn binary_exits_1_and_prints_the_message_on_stdout() {
    let f = Fixture::new();
    mutation_a(&f);
    let out = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("arch-check")
        .arg("--manifest-path")
        .arg(f.manifest())
        .output()
        .expect("run xtask");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "stdout: {stdout}");
    assert!(stdout.contains(ADR_MESSAGE), "stdout: {stdout}");
    assert!(
        stdout.contains("arch-check: 1 violation(s)"),
        "stdout: {stdout}"
    );
}

#[test]
fn binary_exits_0_on_the_clean_fixture() {
    let f = Fixture::new();
    let out = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(["arch-check", "--manifest-path"])
        .arg(f.manifest())
        .output()
        .expect("run xtask");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stdout: {stdout}");
    assert!(
        stdout.contains("arch-check: ok, 7 crates checked"),
        "stdout: {stdout}"
    );
}

// ---- fixture crates (KR2 D1) ----

const FIXTURE_DIR: &str = "crates/fixtures/foo";

fn add_fixture(f: &Fixture, name: &str, extra_toml: &str) {
    f.add_crate(FIXTURE_DIR, name, extra_toml);
    f.add_member(FIXTURE_DIR);
}

#[test]
fn fixture_crate_with_the_right_name_and_platform_dependency_passes() {
    let f = Fixture::new();
    add_fixture(
        &f,
        "wrapt-fixture-foo",
        "\n[dependencies]\nwrapt-core = { path = \"../../platform/core\" }\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn misnamed_fixture_crate_fails_and_says_the_name() {
    let f = Fixture::new();
    add_fixture(&f, "wrapt-foo", "");
    assert_eq!(
        f.arch().violations,
        vec![
            "error: wrapt-foo (crates/fixtures/foo) must be named wrapt-fixture-foo; \
             rename the package in its Cargo.toml"
                .to_string()
        ]
    );
}

#[test]
fn fixture_depending_on_a_module_api_fails() {
    let f = Fixture::new();
    add_fixture(
        &f,
        "wrapt-fixture-foo",
        "\n[dependencies]\nwrapt-tasks-api = { path = \"../../modules/tasks/api\" }\n",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-fixture-foo depends on wrapt-tasks-api (module api)."),
        "{}",
        v[0]
    );
}

#[test]
fn module_impl_with_a_normal_dependency_on_a_fixture_fails_and_a_dev_one_passes() {
    let f = Fixture::new();
    add_fixture(&f, "wrapt-fixture-foo", "");
    f.replace(
        "crates/modules/tasks/impl/Cargo.toml",
        "[lints]",
        "wrapt-fixture-foo = { path = \"../../../fixtures/foo\" }\n\n[lints]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with(
            "error: wrapt-tasks depends on wrapt-fixture-foo (fixture crate) as a normal \
             or build dependency."
        ),
        "{}",
        v[0]
    );
    assert!(v[0].contains("[dev-dependencies]"), "{}", v[0]);

    f.replace(
        "crates/modules/tasks/impl/Cargo.toml",
        "wrapt-tasks-api = { path = \"../api\" }\n\nwrapt-fixture-foo",
        "wrapt-tasks-api = { path = \"../api\" }\n\n[dev-dependencies]\nwrapt-fixture-foo",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn platform_crate_with_a_dev_dependency_on_a_fixture_passes_and_a_normal_one_fails() {
    let f = Fixture::new();
    add_fixture(&f, "wrapt-fixture-foo", "");
    f.add_crate(
        "crates/platform/db",
        "wrapt-db",
        "\n[dev-dependencies]\nwrapt-fixture-foo = { path = \"../../fixtures/foo\" }\n",
    );
    f.add_member("crates/platform/db");
    assert_eq!(f.arch().violations, Vec::<String>::new());

    f.replace(
        "crates/platform/db/Cargo.toml",
        "[dev-dependencies]",
        "[dependencies]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-db depends on wrapt-fixture-foo (fixture crate)"),
        "{}",
        v[0]
    );
}

const SELF_DEV: &str = "\n[features]\ntesting = []\n\n[dev-dependencies]\n\
                        wrapt-svc = { path = \".\", features = [\"testing\"] }\n";

#[test]
fn a_service_impl_enabling_its_own_test_features_as_a_dev_dependency_passes() {
    let f = Fixture::new();
    f.add_crate("crates/services/svc/impl", "wrapt-svc", SELF_DEV);
    f.add_member("crates/services/svc/impl");
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_service_impl_dev_depending_on_another_service_impl_still_fails() {
    let f = Fixture::new();
    f.add_crate("crates/services/other/impl", "wrapt-other", "");
    f.add_member("crates/services/other/impl");
    f.add_crate(
        "crates/services/svc/impl",
        "wrapt-svc",
        &format!("{SELF_DEV}wrapt-other = {{ path = \"../../other/impl\" }}\n"),
    );
    f.add_member("crates/services/svc/impl");
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-svc depends on wrapt-other (service impl)."),
        "{}",
        v[0]
    );
}

const INVENTORY: &str = "crates/services/projects/impl/project_tables.toml";
const GRAPH_MIGRATIONS: &str = "crates/platform/graph/migrations";

#[test]
fn a_listed_table_without_a_project_id_column_fails_with_a_clear_message() {
    let f = Fixture::new();
    f.write(INVENTORY, "[[table]]\nname = \"graph.entity\"\n");
    assert_eq!(
        f.arch().violations,
        vec![
            "error: graph.entity is listed in crates/services/projects/impl/project_tables.toml \
             but no migration gives it a `project_id` column. Add `ALTER TABLE graph.entity ADD \
             COLUMN project_id uuid` in the table's own migrations (ADR-0112), or remove the row \
             until the module adopts projects."
                .to_string()
        ]
    );
}

#[test]
fn a_listed_table_with_a_project_id_column_passes() {
    let f = Fixture::new();
    f.write(INVENTORY, "[[table]]\nname = \"graph.entity\"\n");
    f.write(
        &format!("{GRAPH_MIGRATIONS}/20261112100000_entity_project_id.sql"),
        "SET lock_timeout = '5s';\nALTER TABLE graph.entity ADD COLUMN project_id uuid NULL;\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_listed_table_with_its_own_column_key_needs_that_column() {
    let f = Fixture::new();
    f.write(
        INVENTORY,
        "[[table]]\nname = \"tasks.task\"\ncolumn = \"platform_project_id\"\n",
    );
    // A plain `project_id` does not satisfy a row that names another column.
    f.write(
        "crates/modules/tasks/impl/migrations/20261030125047_task_project.sql",
        "SET lock_timeout = '5s';\nALTER TABLE tasks.task ADD COLUMN project_id uuid;\n",
    );
    assert_eq!(
        f.arch().violations,
        vec![
            "error: tasks.task is listed in crates/services/projects/impl/project_tables.toml \
             but no migration gives it a `platform_project_id` column. Add `ALTER TABLE \
             tasks.task ADD COLUMN platform_project_id uuid` in the table's own migrations \
             (ADR-0112), or remove the row until the module adopts projects."
                .to_string()
        ]
    );
}

#[test]
fn the_column_key_is_satisfied_by_a_migration_adding_that_column() {
    let f = Fixture::new();
    f.write(
        INVENTORY,
        "[[table]]\nname = \"tasks.task\"\ncolumn = \"platform_project_id\"\n\n\
         [[table]]\nname = \"tasks.label\"\n",
    );
    f.write(
        "crates/modules/tasks/impl/migrations/20261113130000_task_platform_project.sql",
        "SET lock_timeout = '5s';\n\
         ALTER TABLE tasks.task ADD COLUMN platform_project_id uuid;\n\
         ALTER TABLE tasks.label ADD COLUMN project_id uuid;\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_non_string_column_key_is_reported() {
    let f = Fixture::new();
    f.write(INVENTORY, "[[table]]\nname = \"tasks.task\"\ncolumn = 3\n");
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(v[0].contains("`column`"), "{v:?}");
}

#[test]
fn a_malformed_inventory_is_reported() {
    let f = Fixture::new();
    f.write(INVENTORY, "[[table]]\nname = \"entity\"\n");
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(v[0].contains("not a `schema.table` name"), "{v:?}");
}

#[test]
fn a_listed_table_with_a_named_column_needs_that_column_not_project_id() {
    let f = Fixture::new();
    f.write(
        INVENTORY,
        "[[table]]\nname = \"graph.entity\"\ncolumn = \"platform_project_id\"\n",
    );
    // A plain `project_id` does not satisfy a row that names another column.
    f.write(
        &format!("{GRAPH_MIGRATIONS}/20261112100000_entity_project_id.sql"),
        "SET lock_timeout = '5s';\nALTER TABLE graph.entity ADD COLUMN project_id uuid NULL;\n",
    );
    assert_eq!(
        f.arch().violations,
        vec![
            "error: graph.entity is listed in crates/services/projects/impl/project_tables.toml \
             but no migration gives it a `platform_project_id` column. Add `ALTER TABLE \
             graph.entity ADD COLUMN platform_project_id uuid` in the table's own migrations \
             (ADR-0112), or remove the row until the module adopts projects."
                .to_string()
        ]
    );
    f.write(
        &format!("{GRAPH_MIGRATIONS}/20261113100000_entity_platform_project_id.sql"),
        "SET lock_timeout = '5s';\nALTER TABLE graph.entity ADD COLUMN platform_project_id uuid NULL;\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn an_inventory_column_must_be_a_plain_identifier() {
    let f = Fixture::new();
    f.write(
        INVENTORY,
        "[[table]]\nname = \"threads.thread\"\ncolumn = \"Platform Project\"\n",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].contains("must be a lowercase identifier string"),
        "{v:?}"
    );
}

const SDK_DIR: &str = "sdks/plugin-sdk";
const SDK_TOML: &str = "sdks/plugin-sdk/Cargo.toml";

fn with_sdk(f: &Fixture) {
    f.add_crate(SDK_DIR, "wrapt-plugin-sdk", "\n[dependencies]");
    f.add_member(SDK_DIR);
}

#[test]
fn an_sdk_crate_with_only_third_party_dependencies_passes() {
    let f = Fixture::new();
    with_sdk(&f);
    f.replace(SDK_TOML, "[lints]", "serde = \"1\"\n\n[lints]");
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn an_sdk_crate_depending_on_a_platform_crate_fails() {
    let f = Fixture::new();
    with_sdk(&f);
    f.replace(
        SDK_TOML,
        "[lints]",
        "wrapt-core = { path = \"../../crates/platform/core\" }\n\n[lints]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-plugin-sdk depends on wrapt-core (platform layer 0)."),
        "{}",
        v[0]
    );
    assert!(
        v[0].contains("SDK crates may depend only on third-party crates"),
        "{}",
        v[0]
    );
}

#[test]
fn an_sdk_crate_depending_on_a_module_api_crate_fails() {
    let f = Fixture::new();
    with_sdk(&f);
    f.replace(
        SDK_TOML,
        "[lints]",
        "wrapt-notes-api = { path = \"../../crates/modules/notes/api\" }\n\n[lints]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(v[0].contains("wrapt-notes-api (module api)"), "{}", v[0]);
}

#[test]
fn an_sdk_crate_may_depend_on_another_sdk_crate() {
    let f = Fixture::new();
    with_sdk(&f);
    f.add_crate("sdks/other-sdk", "wrapt-other-sdk", "");
    f.add_member("sdks/other-sdk");
    f.replace(
        SDK_TOML,
        "[lints]",
        "wrapt-other-sdk = { path = \"../other-sdk\" }\n\n[lints]",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn platform_and_module_crates_may_depend_on_an_sdk_crate() {
    let f = Fixture::new();
    with_sdk(&f);
    f.replace(
        NOTES_IMPL,
        "[lints]",
        "wrapt-plugin-sdk = { path = \"../../../../sdks/plugin-sdk\" }\n\n[lints]",
    );
    f.replace(
        TASKS_API,
        "[lints]",
        "wrapt-plugin-sdk = { path = \"../../../../sdks/plugin-sdk\" }\n\n[lints]",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn an_sdk_crate_must_be_named_after_its_directory() {
    let f = Fixture::new();
    f.add_crate(SDK_DIR, "plugin-sdk", "");
    f.add_member(SDK_DIR);
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(v[0].contains("must be named wrapt-plugin-sdk"), "{}", v[0]);
}

#[test]
fn an_sdk_crate_depending_on_workspace_hack_fails() {
    let f = Fixture::new();
    with_sdk(&f);
    f.add_crate("workspace-hack", "workspace-hack", "");
    f.add_member("workspace-hack");
    f.replace(
        SDK_TOML,
        "[lints]",
        "workspace-hack = { path = \"../../workspace-hack\" }\n\n[lints]",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: wrapt-plugin-sdk depends on workspace-hack"),
        "{}",
        v[0]
    );
    assert!(
        v[0].contains("SDK crates may depend only on third-party crates"),
        "{}",
        v[0]
    );
}

// ---- delegated scope (ADR-0126 section 2) -------------------------------------------------

const NOTES_MANIFEST: &str = "crates/modules/notes/wrapt-plugin.json";
const DELEGATED_CALL: &str = "pub fn run(tx: &mut Tx) { tx.delegated(&grant, |tx| work(tx)); }\n";
const ISSUE_CALL: &str = "pub fn build() { let d = Delegation::issue(a, b); }\n";

/// A manifest for the notes plugin, a foundation or not.
fn notes_manifest(f: &Fixture, foundation: bool) {
    let extra = if foundation {
        ", \"foundation\": true, \"removable\": true"
    } else {
        ""
    };
    f.write(
        NOTES_MANIFEST,
        &format!(
            r#"{{
  "plugin": {{"id": "notes", "name": "Notes", "version": "0.1.0", "kind": "module",
    "tier": "native", "license": "Apache-2.0", "core": false{extra}}},
  "compat": {{"wrapt": ">=0.1, <1", "plugin_api": "1"}},
  "native": {{"api_crate": "crates/modules/notes/api", "impl_crate": "crates/modules/notes/impl",
    "schema": "notes", "key_prefixes": ["N"]}}
}}
"#
        ),
    );
}

#[test]
fn delegated_scope_is_allowed_in_a_foundations_impl_crate() {
    let f = Fixture::new();
    notes_manifest(&f, true);
    f.write("crates/modules/notes/impl/src/scope.rs", DELEGATED_CALL);
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn delegated_scope_is_refused_in_a_crate_that_is_not_a_foundation() {
    let f = Fixture::new();
    notes_manifest(&f, false);
    f.write("crates/modules/notes/impl/src/scope.rs", DELEGATED_CALL);
    f.write("crates/modules/tasks/impl/src/scope.rs", DELEGATED_CALL);
    let v = f.arch().violations;
    assert_eq!(v.len(), 2, "{v:?}");
    assert!(
        v.iter().all(|l| l.starts_with("error: ")
            && l.contains("delegated-scope")
            && l.contains("Tx::delegated")),
        "{v:?}"
    );
    assert!(
        v[0].contains("crates/modules/notes/impl/src/scope.rs:1"),
        "{}",
        v[0]
    );
    assert!(
        v[1].contains("crates/modules/tasks/impl/src/scope.rs:1"),
        "{}",
        v[1]
    );
}

#[test]
fn delegated_scope_is_refused_in_another_crate_next_to_a_foundation() {
    let f = Fixture::new();
    notes_manifest(&f, true);
    f.write("crates/modules/tasks/impl/src/scope.rs", DELEGATED_CALL);
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].contains("crates/modules/tasks/impl/src/scope.rs:1"),
        "{}",
        v[0]
    );
}

#[test]
fn delegated_calls_in_comments_and_test_directories_are_exempt() {
    let f = Fixture::new();
    f.write(
        "crates/modules/tasks/impl/src/scope.rs",
        "// tx.delegated(&grant, f) is for foundations\n/// tx.delegated(&g, f)\nfn ok() {}\n",
    );
    f.write("crates/modules/tasks/impl/tests/scope.rs", DELEGATED_CALL);
    f.write("crates/platform/graph/tests/support/scope.rs", ISSUE_CALL);
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn delegation_issue_is_allowed_only_in_the_composition_root_and_wrapt_db() {
    let f = Fixture::new();
    f.write("crates/apps/app/src/catalog.rs", ISSUE_CALL);
    f.write("crates/platform/db/src/delegation.rs", ISSUE_CALL);
    f.write("crates/platform/db/tests/delegation/main.rs", ISSUE_CALL);
    assert_eq!(f.arch().violations, Vec::<String>::new());

    f.write("crates/modules/tasks/impl/src/forge.rs", ISSUE_CALL);
    f.write("crates/apps/app/tests/forge.rs", ISSUE_CALL);
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: ")
            && v[0].contains("delegation-issue")
            && v[0].contains("crates/modules/tasks/impl/src/forge.rs:1"),
        "{}",
        v[0]
    );
}

#[test]
fn a_module_that_opens_a_transaction_with_another_role_is_refused() {
    let f = Fixture::new();
    f.write(
        "crates/modules/tasks/impl/src/read.rs",
        "pub async fn read() { let tx = Tx::begin(db, SCHEMA, cx).await; }\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());

    let foreign =
        "pub async fn read() { let tx = Tx::begin(db, wrapt_graph::SCHEMA, cx).await; }\n";
    f.write("crates/modules/tasks/impl/src/read.rs", foreign);
    // Tests look into other schemas, and the platform opens its own.
    f.write("crates/modules/tasks/impl/tests/read.rs", foreign);
    f.write("crates/apps/app/src/read.rs", foreign);
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: crates/modules/tasks/impl/src/read.rs: wrapt_graph::SCHEMA")
            && v[0].contains("own-role"),
        "{}",
        v[0]
    );
}

#[test]
fn a_role_that_has_to_go_before_its_module_moves_is_a_note() {
    let f = Fixture::new();
    f.write(
        "crates/modules/threads/impl/src/sweeps.rs",
        "async fn drop_old() { let tx = begin_bounded(pool, timeout).await; }\n",
    );
    let report = f.arch();
    assert_eq!(report.violations, Vec::<String>::new());
    assert_eq!(report.notes, Vec::<String>::new(), "Threads stays");

    let borrowed = "async fn give() { let tx = Tx::begin(db, source.schema.clone(), cx).await; }\n";
    f.write("crates/modules/directory/impl/src/backfill.rs", borrowed);
    let report = f.arch();
    assert_eq!(report.violations, Vec::<String>::new());
    assert_eq!(report.notes.len(), 1, "{:?}", report.notes);
    assert!(
        report.notes[0].starts_with("note: crates/modules/directory/impl/src/backfill.rs: ")
            && report.notes[0].contains("before the module directory becomes a program of its own"),
        "{}",
        report.notes[0]
    );

    f.write("crates/modules/directory/impl/src/other.rs", borrowed);
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "the exception is for one file: {v:?}");
}

#[test]
fn a_public_trait_of_an_api_crate_without_the_contract_attribute_is_refused() {
    let f = Fixture::new();
    f.write(
        "crates/modules/tasks/api/src/marked.rs",
        "#[wrapt_core::contract]\n#[async_trait]\npub trait A {}\n\
         #[wrapt_core::contract(in_process = \"a function\")]\npub trait B {}\n\
         trait Private {}\n",
    );
    f.write("crates/modules/tasks/impl/src/inner.rs", "pub trait C {}\n");
    assert_eq!(f.arch().violations, Vec::<String>::new());

    f.write(
        "crates/modules/tasks/api/src/unmarked.rs",
        "pub mod inner { #[async_trait] pub trait D {} }\n",
    );
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].starts_with("error: crates/modules/tasks/api/src/unmarked.rs: trait D")
            && v[0].contains("arch rule contract"),
        "{}",
        v[0]
    );
}
