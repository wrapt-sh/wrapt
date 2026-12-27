//! The host toolchain bundle and the tool lookup (OS4d, ADR-0117 section 4), moved out of
//! `wrapt-sandbox` unchanged: the tests of `host::toolchain` and its `as-user` seam.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use wrapt_host_toolchain::asuser::{DirectUser, Invocation, Output, RecordingUser};
use wrapt_host_toolchain::toolchain::{self, ToolchainProblem};

fn make_bundle(root: &Path, version: &str) {
    for d in [
        "hooks",
        "skills/claude",
        "skills/codex",
        "plugins",
        "bin",
        "agent-driver/src",
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("VERSION"), format!("{version}\n")).unwrap();
    std::fs::write(root.join("bin/wrapt"), "#!/bin/sh\n").unwrap();
    std::fs::write(root.join("agent-driver/src/main.ts"), "").unwrap();
}

#[test]
fn a_complete_bundle_verifies_and_names_its_paths() {
    let tmp = tempfile::tempdir().unwrap();
    make_bundle(tmp.path(), "2026.11.1");
    let tc = toolchain::verify(tmp.path()).unwrap();
    assert_eq!(tc.version, "2026.11.1");
    assert_eq!(tc.wp(), tmp.path().join("bin/wrapt"));
    assert!(
        tc.driver_command()
            .starts_with("node --disable-warning=ExperimentalWarning ")
    );
    assert!(tc.driver_command().ends_with("agent-driver/src/main.ts"));
}

#[test]
fn every_missing_part_of_a_bundle_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("hooks")).unwrap();
    let problems = toolchain::verify(tmp.path()).unwrap_err();
    assert!(
        problems
            .iter()
            .any(|p| matches!(p, ToolchainProblem::NoVersion { .. }))
    );
    let what: Vec<&str> = problems
        .iter()
        .filter_map(|p| match p {
            ToolchainProblem::Missing { what, .. } => Some(*what),
            _ => None,
        })
        .collect();
    assert_eq!(
        what,
        [
            "Claude skills directory",
            "Codex skills directory",
            "wp wrapper",
            "agent driver"
        ]
    );
    assert!(problems.iter().all(|p| !p.message().is_empty()));
    assert!(matches!(
        toolchain::verify(&tmp.path().join("absent")).unwrap_err()[0],
        ToolchainProblem::NoBundle { .. }
    ));
}

#[test]
fn the_newest_version_directory_is_resolved() {
    let tmp = tempfile::tempdir().unwrap();
    make_bundle(&tmp.path().join("2026.10.0"), "2026.10.0");
    make_bundle(&tmp.path().join("2026.11.1"), "2026.11.1");
    std::fs::create_dir_all(tmp.path().join("scratch")).unwrap();
    assert_eq!(toolchain::resolve(tmp.path()).unwrap().version, "2026.11.1");
    // A directory that is itself a bundle resolves to itself.
    assert_eq!(
        toolchain::resolve(&tmp.path().join("2026.10.0"))
            .unwrap()
            .version,
        "2026.10.0"
    );
    assert!(toolchain::resolve(&tmp.path().join("scratch")).is_err());
}

#[test]
fn tools_are_found_on_the_path_and_asked_for_their_version_as_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let tool = bin.join("tmux");
    std::fs::write(&tool, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(bin.join("noexec"), "").unwrap();
    let path = bin.to_string_lossy().into_owned();
    assert_eq!(toolchain::find_in_path("tmux", &path), Some(tool.clone()));
    assert_eq!(toolchain::find_in_path("noexec", &path), None);
    assert_eq!(toolchain::find_in_path("../tmux", &path), None);
    let exec = RecordingUser::with_responder(Some("agent"), |inv: &Invocation| {
        let tool = inv.args.last().cloned().unwrap_or_default();
        match (inv.program.as_str(), tool.as_str()) {
            ("sh", "git") => Output {
                stdout: "/usr/bin/git\n".into(),
                ..Output::default()
            },
            ("sh", "claude") => Output {
                stdout: "/home/agent/.local/bin/claude\n".into(),
                ..Output::default()
            },
            ("sh", "opencode") => Output {
                stdout: "/home/agent/.opencode/bin/opencode\n".into(),
                ..Output::default()
            },
            ("sh", _) => Output {
                status: 1,
                ..Output::default()
            },
            ("/usr/bin/git", _) => Output {
                stdout: "git version 2.50.1\n".into(),
                ..Output::default()
            },
            (_, _) => Output {
                stdout: "2.1.0 (Claude Code)\n".into(),
                ..Output::default()
            },
        }
    });
    let git = toolchain::detect_tool(&exec, "git", "/usr/bin", "--version");
    assert_eq!(
        (git.found(), git.version.as_deref()),
        (true, Some("git version 2.50.1"))
    );
    let none = toolchain::detect_tool(&exec, "tmux", "/usr/bin", "-V");
    assert!(!none.found() && none.version.is_none());
    let all = toolchain::detect_all(&exec, "/usr/bin");
    assert!(all.git.found() && !all.tmux.found());
    assert_eq!(
        all.agents
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["claude", "codex", "opencode"]
    );
    assert!(all.agents[0].found() && !all.agents[1].found() && all.agents[2].found());
    // The lookup passes the tool name as a positional parameter, never inside a shell string.
    let lookup = exec
        .invocations()
        .into_iter()
        .find(|i| i.program == "sh")
        .unwrap();
    assert_eq!(&lookup.args[..2], ["-c", "command -v \"$1\""]);
}

/// A fictional Claude Code: one that knows the option complains about the relative folder.
fn fake_claude(dir: &Path, version: &str, knows_the_option: bool) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let answer = if knows_the_option {
        "Error: $1 must be an absolute local path"
    } else {
        "error: unknown option '$1'"
    };
    let path = dir.join("claude");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '{version} (Claude Code)'; exit 0; fi\necho \"{answer}\" >&2\nexit 1\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// ADR-0118, amendment 2026-12-20: a thread runs the first Claude Code on the `PATH` that can be kept
/// out of the person's own setup, so Wrapt's pinned copy is used when theirs is too old.
#[test]
fn a_thread_gets_the_first_claude_that_can_be_kept_out_of_the_persons_setup() {
    let tmp = tempfile::tempdir().unwrap();
    let (theirs, pinned) = (tmp.path().join("theirs"), tmp.path().join("pinned"));
    let old = fake_claude(&theirs, "2.1.200", false);
    let new = fake_claude(&pinned, "2.1.304", true);
    let choose = |dirs: &[&Path]| {
        let dirs: Vec<_> = dirs.iter().map(|d| d.display().to_string()).collect();
        let path = format!("{}:/usr/bin:/bin", dirs.join(":"));
        toolchain::claude_for_threads(
            &DirectUser,
            &path,
            &[
                ("PATH".to_owned(), path.clone()),
                ("HOME".to_owned(), tmp.path().display().to_string()),
            ],
            &|| true,
        )
    };
    let chosen = choose(&[&theirs, &pinned]);
    assert_eq!((chosen.binary, chosen.unusable), (Some(new.clone()), None));
    let chosen = choose(&[&pinned, &theirs]);
    assert_eq!((chosen.binary, chosen.unusable), (Some(new), None));

    let chosen = choose(&[&theirs]);
    assert_eq!(chosen.binary, Some(old));
    let reason = chosen.unusable.unwrap();
    assert!(
        reason.contains("Claude Code 2.1.200") && reason.contains("claude update"),
        "{reason}"
    );

    let chosen = choose(&[]);
    assert_eq!((chosen.binary, chosen.unusable), (None, None));
}

/// A copy that never answers does not hold up the thread: it is ended, with what it started, and the
/// thread itself shows the problem.
#[test]
fn a_claude_that_does_not_answer_is_ended() {
    let tmp = tempfile::tempdir().unwrap();
    let (claude, pids) = (tmp.path().join("claude"), tmp.path().join("pids"));
    let script = format!(
        "#!/bin/sh\n/bin/sleep 60 &\necho $$ $! > '{}'\nwait\n",
        pids.display()
    );
    std::fs::write(&claude, script).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = tmp.path().display().to_string();
    let seen = || std::fs::read_to_string(&pids).is_ok_and(|t| t.ends_with('\n'));
    let chosen = toolchain::claude_for_threads(&DirectUser, &path, &[], &|| !seen());
    assert_eq!((chosen.binary, chosen.unusable), (Some(claude), None));
    let text = std::fs::read_to_string(&pids).unwrap();
    for pid in text.split_whitespace() {
        let alive = || {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while alive() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!alive(), "{pid} still runs");
    }
}
