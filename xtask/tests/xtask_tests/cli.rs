//! Argument parsing and the `xtask check` plan.

use std::process::Command as Process;

use clap::{CommandFactory, Parser};
use std::path::Path;

use xtask::check::{Action, ToolEnv};
use xtask::{Cli, Command};

#[test]
fn parser_accepts_the_three_subcommands() {
    let c = Cli::try_parse_from(["xtask", "arch-check"]).expect("arch-check");
    assert!(matches!(
        c.command,
        Command::ArchCheck {
            manifest_path: None
        }
    ));

    let c = Cli::try_parse_from(["xtask", "arch-check", "--manifest-path", "x/Cargo.toml"])
        .expect("arch-check with path");
    assert!(
        matches!(c.command, Command::ArchCheck { manifest_path: Some(p) } if p.ends_with("Cargo.toml"))
    );

    let c = Cli::try_parse_from(["xtask", "module-conformance", "--manifest-path", "m.toml"])
        .expect("module-conformance");
    assert!(matches!(
        c.command,
        Command::ModuleConformance {
            manifest_path: Some(_)
        }
    ));

    let c = Cli::try_parse_from(["xtask", "check"]).expect("check");
    assert!(matches!(c.command, Command::Check));
}

#[test]
fn parser_rejects_unknown_commands_and_missing_command() {
    assert!(Cli::try_parse_from(["xtask", "nope"]).is_err());
    assert!(Cli::try_parse_from(["xtask"]).is_err());
}

#[test]
fn help_lists_all_subcommands() {
    let help = Cli::command().render_help().to_string();
    for name in [
        "arch-check",
        "module-conformance",
        "check",
        "new-migration",
        "new-prefix",
        "refs-grammar",
        "ws-schema",
        "squawk",
        "db",
        "sqlx-prepare",
    ] {
        assert!(help.contains(name), "{name} missing from:\n{help}");
    }
}

#[test]
fn binary_help_exits_0_and_lists_subcommands() {
    let out = Process::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("--help")
        .output()
        .expect("run xtask");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0));
    for name in [
        "arch-check",
        "module-conformance",
        "check",
        "new-migration",
        "new-prefix",
        "refs-grammar",
        "ws-schema",
        "squawk",
        "db",
        "sqlx-prepare",
    ] {
        assert!(stdout.contains(name), "{name} missing from:\n{stdout}");
    }
}

fn all_tools() -> ToolEnv {
    ToolEnv {
        nextest: true,
        deny: true,
        hakari: true,
        squawk: true,
        deny_toml: true,
        hakari_toml: true,
        squawk_toml: true,
    }
}

const ROOT: &str = "/some/workspace";

fn plan(env: &ToolEnv) -> Vec<xtask::check::Step> {
    xtask::check::plan(env, Path::new(ROOT))
}

fn names(env: &ToolEnv) -> Vec<String> {
    plan(env).into_iter().map(|s| s.name).collect()
}

fn cargo_args(env: &ToolEnv, name: &str) -> Option<String> {
    plan(env)
        .into_iter()
        .find(|s| s.name == name)
        .and_then(|s| match s.action {
            Action::Cargo(args) => Some(args.join(" ")),
            _ => None,
        })
}

#[test]
fn plan_runs_the_steps_in_order() {
    assert_eq!(
        names(&all_tools()),
        [
            "fmt",
            "clippy",
            "clippy (core build)",
            "tests",
            "doctests",
            "arch-check",
            "module-conformance",
            "refs-grammar",
            "openapi",
            "ws-schema",
            "squawk",
            "deny",
            "hakari generate",
            "hakari manage-deps",
            "hakari verify",
        ]
    );
}

#[test]
fn plan_checks_the_openapi_document_in_process() {
    let step = plan(&all_tools())
        .into_iter()
        .find(|s| s.name == "openapi")
        .expect("openapi step");
    assert_eq!(step.action, Action::Openapi);
}

#[test]
fn plan_checks_the_ws_schema_in_process() {
    let step = plan(&all_tools())
        .into_iter()
        .find(|s| s.name == "ws-schema")
        .expect("ws-schema step");
    assert_eq!(step.action, Action::WsSchema);
}

#[test]
fn plan_commands_match_the_plan_document() {
    let env = all_tools();
    assert_eq!(
        cargo_args(&env, "fmt").as_deref(),
        Some("fmt --all --check")
    );
    assert_eq!(
        cargo_args(&env, "clippy").as_deref(),
        Some("clippy --workspace --all-targets --locked -- -D warnings")
    );
    assert_eq!(
        cargo_args(&env, "clippy (core build)").as_deref(),
        Some(
            "clippy -p wrapt-app -p wrapt-server -p wrapt-worker --no-default-features \
             --all-targets --locked -- -D warnings"
        )
    );
    assert_eq!(
        cargo_args(&env, "tests").as_deref(),
        Some("nextest run --workspace --locked")
    );
    assert_eq!(
        cargo_args(&env, "doctests").as_deref(),
        Some("test --doc --workspace --locked")
    );
    assert_eq!(cargo_args(&env, "deny").as_deref(), Some("deny check"));
    assert_eq!(
        cargo_args(&env, "hakari generate").as_deref(),
        Some("hakari generate --diff")
    );
    assert_eq!(
        cargo_args(&env, "hakari manage-deps").as_deref(),
        Some("hakari manage-deps --dry-run")
    );
    assert_eq!(
        cargo_args(&env, "hakari verify").as_deref(),
        Some("hakari verify")
    );
}

#[test]
fn plan_falls_back_to_cargo_test_when_nextest_is_missing() {
    let env = ToolEnv {
        nextest: false,
        ..all_tools()
    };
    assert_eq!(
        cargo_args(&env, "tests").as_deref(),
        Some("test --workspace --locked")
    );
    let step = plan(&env)
        .into_iter()
        .find(|s| s.name == "tests")
        .expect("tests step");
    assert!(
        step.note
            .as_deref()
            .is_some_and(|n| n.contains("cargo-nextest is not installed"))
    );
}

#[test]
fn plan_skips_deny_without_tool_or_config_with_a_clear_message() {
    for env in [
        ToolEnv {
            deny: false,
            ..all_tools()
        },
        ToolEnv {
            deny_toml: false,
            ..all_tools()
        },
    ] {
        let step = plan(&env)
            .into_iter()
            .find(|s| s.name == "deny")
            .expect("deny step");
        match step.action {
            Action::Skip(reason) => assert!(reason.contains("deny"), "{reason}"),
            other => panic!("expected skip, got {other:?}"),
        }
    }
}

#[test]
fn plan_skips_hakari_steps_without_tool_or_config() {
    for env in [
        ToolEnv {
            hakari: false,
            ..all_tools()
        },
        ToolEnv {
            hakari_toml: false,
            ..all_tools()
        },
    ] {
        for name in ["hakari generate", "hakari manage-deps", "hakari verify"] {
            let step = plan(&env)
                .into_iter()
                .find(|s| s.name == name)
                .expect("hakari step");
            assert!(
                matches!(step.action, Action::Skip(ref r) if r.contains("hakari")),
                "{name}"
            );
        }
    }
}

#[test]
fn fmt_clippy_and_tests_are_never_skipped() {
    let none = ToolEnv {
        nextest: false,
        deny: false,
        hakari: false,
        squawk: false,
        deny_toml: false,
        hakari_toml: false,
        squawk_toml: false,
    };
    for name in [
        "fmt",
        "clippy",
        "tests",
        "doctests",
        "arch-check",
        "module-conformance",
        "refs-grammar",
    ] {
        let step = plan(&none)
            .into_iter()
            .find(|s| s.name == name)
            .expect("step");
        assert!(
            !matches!(step.action, Action::Skip(_)),
            "{name} must always run"
        );
    }
}

#[test]
fn every_step_runs_in_the_workspace_root() {
    for step in plan(&all_tools()) {
        assert_eq!(step.dir, Path::new(ROOT), "{}", step.name);
    }
}

#[test]
fn missing_config_skip_message_is_not_stale() {
    let env = ToolEnv {
        deny_toml: false,
        hakari_toml: false,
        squawk_toml: false,
        ..all_tools()
    };
    for step in plan(&env) {
        if let Action::Skip(reason) = step.action {
            assert!(!reason.contains("arrives with"), "{reason}");
            assert!(reason.contains(ROOT), "{reason}");
        }
    }
}

#[test]
fn plan_runs_squawk_in_the_root_after_the_arch_checks() {
    let step = plan(&all_tools())
        .into_iter()
        .find(|s| s.name == "squawk")
        .expect("squawk step");
    assert_eq!(step.action, Action::Squawk);
    assert_eq!(step.dir, Path::new(ROOT));
}

#[test]
fn plan_skips_squawk_without_the_tool_or_config_with_a_clear_message() {
    for (env, needle) in [
        (
            ToolEnv {
                squawk: false,
                ..all_tools()
            },
            "squawk is not installed",
        ),
        (
            ToolEnv {
                squawk_toml: false,
                ..all_tools()
            },
            ".squawk.toml not found",
        ),
    ] {
        let step = plan(&env)
            .into_iter()
            .find(|s| s.name == "squawk")
            .expect("squawk step");
        match step.action {
            Action::Skip(reason) => assert!(reason.contains(needle), "{reason}"),
            other => panic!("expected skip, got {other:?}"),
        }
    }
}

#[test]
fn parser_accepts_the_release_subcommands() {
    let c = Cli::try_parse_from([
        "xtask",
        "dist",
        "wrapt-server",
        "--bin-path",
        "target/release/wrapt-server",
        "--target",
        "x86_64-unknown-linux-gnu",
        "--version",
        "1.2.3",
        "--out",
        "out",
        "--web-dir",
        "apps/web/dist",
        "--root",
        ".",
    ])
    .expect("dist");
    assert!(matches!(
        c.command,
        Command::Dist { ref binary, web_dir: Some(_), root: Some(_), .. } if binary == "wrapt-server"
    ));
    let c = Cli::try_parse_from([
        "xtask",
        "dist",
        "wrapt",
        "--bin-path",
        "b",
        "--target",
        "t",
        "--version",
        "1.0.0",
        "--out",
        "o",
    ])
    .expect("dist minimal");
    assert!(matches!(
        c.command,
        Command::Dist {
            web_dir: None,
            root: None,
            ..
        }
    ));
    assert!(Cli::try_parse_from(["xtask", "dist", "wrapt"]).is_err());

    let c = Cli::try_parse_from([
        "xtask",
        "dist-check",
        "a.tar.gz",
        "--kind",
        "wrapt",
        "--root",
        ".",
    ])
    .expect("dist-check");
    assert!(matches!(
        c.command,
        Command::DistCheck {
            kind: Some(_),
            root: Some(_),
            ..
        }
    ));
    let c = Cli::try_parse_from(["xtask", "dist-check", "a.tar.gz"]).expect("dist-check bare");
    assert!(matches!(c.command, Command::DistCheck { kind: None, .. }));

    let c = Cli::try_parse_from([
        "xtask",
        "release-gate",
        "--event",
        "push",
        "--ref-type",
        "tag",
        "--ref-name",
        "v1.2.3",
        "--publish-var",
        "true",
        "--images-var",
        "",
        "--sha",
        "abc123",
    ])
    .expect("release-gate");
    assert!(matches!(
        c.command,
        Command::ReleaseGate {
            publish_var: Some(_),
            version_input: None,
            ..
        }
    ));
}
