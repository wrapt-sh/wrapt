//! The worktree manager and the `AsUser` executor (OS4d). Local `file://` repositories in a
//! temp dir only: no network, no real home, no owner git configuration, no sudo.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use wrapt_sandbox::host::asuser::{
    AsUser, DirectUser, Invocation, Output, RecordingUser, sudo_wrap,
};
use wrapt_sandbox::host::worktree::{ASKPASS_SCRIPT, Credentials, WorktreeError, WorktreeManager};

fn path_env() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
}

/// Run a git command for test setup, isolated from every real configuration.
fn git(dir: &Path, home: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", path_env())
        .env("HOME", home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Fixture {
    _t: tempfile::TempDir,
    home: PathBuf,
    origin: PathBuf,
    root: PathBuf,
}

impl Fixture {
    /// A bare `origin` with branches `main` and `dev`, one commit each.
    fn new() -> Self {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let origin = t.path().join("origin.git");
        let seed = t.path().join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        git(
            t.path(),
            &home,
            &[
                "init",
                "--bare",
                "--quiet",
                "--initial-branch=main",
                origin.to_str().unwrap(),
            ],
        );
        git(&seed, &home, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(seed.join("a.txt"), "a\n").unwrap();
        git(&seed, &home, &["add", "."]);
        git(&seed, &home, &["commit", "--quiet", "-m", "first"]);
        git(&seed, &home, &["checkout", "--quiet", "-b", "dev"]);
        std::fs::write(seed.join("b.txt"), "b\n").unwrap();
        git(&seed, &home, &["add", "."]);
        git(&seed, &home, &["commit", "--quiet", "-m", "dev"]);
        git(
            &seed,
            &home,
            &["push", "--quiet", origin.to_str().unwrap(), "main", "dev"],
        );
        let root = t.path().join("runner-host");
        Self {
            _t: t,
            home,
            origin,
            root,
        }
    }

    fn url(&self) -> String {
        format!("file://{}", self.origin.display())
    }

    fn manager(&self) -> WorktreeManager {
        WorktreeManager::new(&self.root, Arc::new(DirectUser), &path_env())
    }

    fn origin_refs(&self) -> String {
        git(
            &self.origin,
            &self.home,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
    }
}

fn env_with_author(mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    for (k, v) in [
        ("GIT_AUTHOR_NAME", "Test"),
        ("GIT_AUTHOR_EMAIL", "test@example.test"),
        ("GIT_COMMITTER_NAME", "Test"),
        ("GIT_COMMITTER_EMAIL", "test@example.test"),
    ] {
        env.push((k.to_owned(), v.to_owned()));
    }
    env
}

fn setup(f: &Fixture, m: &WorktreeManager, sb: &str, branch: &str) -> PathBuf {
    m.ensure_cache(sb, "proj", "repo", &f.url(), None).unwrap();
    m.create_worktree(sb, "proj", "repo", branch).unwrap()
}

#[test]
fn create_makes_a_private_branch_worktree_with_push_configuration() {
    let f = Fixture::new();
    let m = f.manager();
    let dir = setup(&f, &m, "sb1", "main");
    assert_eq!(dir, f.root.join("run/sb1/workspace/repo"));
    assert!(dir.join("a.txt").exists());
    assert_eq!(
        git(&dir, &f.home, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "workplace/sb1"
    );
    let cfg = |k: &str| git(&dir, &f.home, &["config", "--get", k]);
    assert_eq!(cfg("branch.workplace/sb1.remote"), "origin");
    assert_eq!(cfg("branch.workplace/sb1.merge"), "refs/heads/main");
    assert_eq!(cfg("push.default"), "upstream");
    // The cache is a plain bare repository fetching into refs/upstream/*, not a mirror.
    let cache = f.root.join("cache/proj/repo.git");
    assert_eq!(
        git(&cache, &f.home, &["rev-parse", "--is-bare-repository"]),
        "true"
    );
    let cache_cfg = std::fs::read_to_string(cache.join("config")).unwrap();
    assert!(cache_cfg.contains("+refs/heads/*:refs/upstream/*"));
    assert!(!cache_cfg.contains("mirror"));
    let refs = git(
        &cache,
        &f.home,
        &["for-each-ref", "--format=%(refname)", "refs/upstream"],
    );
    assert_eq!(
        refs.lines().collect::<Vec<_>>(),
        ["refs/upstream/dev", "refs/upstream/main"]
    );
    // The run directory is private.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(f.root.join("run/sb1"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn two_sandboxes_on_the_same_branch_do_not_contend() {
    let f = Fixture::new();
    let m = f.manager();
    m.ensure_cache("sb1", "proj", "repo", &f.url(), None)
        .unwrap();
    m.ensure_cache("sb2", "proj", "repo", &f.url(), None)
        .unwrap();
    let results: Vec<_> = std::thread::scope(|s| {
        let a = s.spawn(|| m.create_worktree("sb1", "proj", "repo", "main"));
        let b = s.spawn(|| m.create_worktree("sb2", "proj", "repo", "main"));
        vec![a.join().unwrap(), b.join().unwrap()]
    });
    let dirs: Vec<PathBuf> = results.into_iter().map(|r| r.unwrap()).collect();
    assert_ne!(dirs[0], dirs[1]);
    assert_eq!(
        git(&dirs[0], &f.home, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "workplace/sb1"
    );
    assert_eq!(
        git(&dirs[1], &f.home, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "workplace/sb2"
    );
    // Work in one does not show in the other.
    std::fs::write(dirs[0].join("only1.txt"), "x").unwrap();
    assert!(!dirs[1].join("only1.txt").exists());
}

#[test]
fn a_push_advances_only_the_requested_branch() {
    let f = Fixture::new();
    let m = f.manager();
    let dir = setup(&f, &m, "sb1", "main");
    let before = f.origin_refs();
    std::fs::write(dir.join("new.txt"), "n\n").unwrap();
    let env = env_with_author(m.git_env("sb1", None).unwrap());
    let d = dir.to_string_lossy().into_owned();
    for args in [
        vec!["-C", &d, "add", "."],
        vec!["-C", &d, "commit", "--quiet", "-m", "change"],
        vec!["-C", &d, "push", "--quiet"],
    ] {
        let out = DirectUser
            .run(&Invocation::new("git", &args).with_env(env.clone()))
            .unwrap();
        assert!(out.success(), "{args:?}: {}", out.stderr);
    }
    let after = f.origin_refs();
    let (b, a): (Vec<_>, Vec<_>) = (before.lines().collect(), after.lines().collect());
    assert_eq!(b.len(), a.len(), "no ref was added: {after}");
    let changed: Vec<_> = b.iter().zip(&a).filter(|(x, y)| x != y).collect();
    assert_eq!(changed.len(), 1);
    assert!(changed[0].1.starts_with("refs/heads/main "), "{changed:?}");
    assert!(a.iter().any(|l| l.starts_with("refs/heads/dev ")) && !after.contains("workplace/"));
}

#[test]
fn cleanup_leaves_no_worktree_branch_directory_or_cache_residue() {
    let f = Fixture::new();
    let m = f.manager();
    let dir = setup(&f, &m, "sb1", "dev");
    let cache = f.root.join("cache/proj/repo.git");
    assert_eq!(
        git(&cache, &f.home, &["worktree", "list"]).lines().count(),
        2
    );
    m.delete_workspace("sb1", "proj", "repo").unwrap();
    assert!(!dir.exists());
    assert_eq!(
        git(&cache, &f.home, &["worktree", "list"]).lines().count(),
        1
    );
    assert_eq!(git(&cache, &f.home, &["for-each-ref", "refs/heads"]), "");
    let wt = cache.join("worktrees");
    assert!(!wt.exists() || std::fs::read_dir(&wt).unwrap().next().is_none());
    m.delete_run_dir("sb1").unwrap();
    assert!(!f.root.join("run/sb1").exists());
    // Deleting again is not an error.
    m.delete_workspace("sb1", "proj", "repo").unwrap();
    m.delete_run_dir("sb1").unwrap();
}

#[test]
fn git_never_reads_the_owners_configuration() {
    let f = Fixture::new();
    let owner_home = f.home.join("owner");
    std::fs::create_dir_all(&owner_home).unwrap();
    let owner_cfg = owner_home.join(".gitconfig");
    std::fs::write(&owner_cfg, "[user]\n\tname = Owner\n").unwrap();
    let before = std::fs::read(&owner_cfg).unwrap();
    let m = f.manager();
    setup(&f, &m, "sb1", "main");
    let env = m.git_env("sb1", None).unwrap();
    let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(get("GIT_CONFIG_GLOBAL").as_deref(), Some("/dev/null"));
    assert_eq!(get("GIT_CONFIG_SYSTEM").as_deref(), Some("/dev/null"));
    assert_eq!(
        get("HOME"),
        Some(f.root.join("run/sb1").to_string_lossy().into_owned())
    );
    assert!(get("GIT_ASKPASS").is_none());
    // Control: with only HOME pointed at the owner, git would read the owner's name.
    let ask = |env: Vec<(String, String)>| {
        DirectUser
            .run(&Invocation::new("git", &["config", "--get", "user.name"]).with_env(env))
            .unwrap()
    };
    let control = ask(vec![
        ("PATH".into(), path_env()),
        ("HOME".into(), owner_home.to_string_lossy().into_owned()),
    ]);
    assert_eq!(control.stdout.trim(), "Owner");
    assert!(!ask(env).success());
    assert_eq!(std::fs::read(&owner_cfg).unwrap(), before);
}

#[test]
fn a_missing_repository_reports_repository_missing_and_leaves_no_cache() {
    let f = Fixture::new();
    let m = f.manager();
    let err = m
        .ensure_cache(
            "sb1",
            "proj",
            "repo",
            &format!("file://{}/nope.git", f.root.display()),
            None,
        )
        .unwrap_err();
    assert!(matches!(err, WorktreeError::RepositoryMissing), "{err}");
    assert_eq!(err.to_string(), "repository missing");
    assert!(!f.root.join("cache/proj/repo.git").exists());
}

#[test]
fn a_missing_branch_and_unsafe_names_are_refused() {
    let f = Fixture::new();
    let m = f.manager();
    m.ensure_cache("sb1", "proj", "repo", &f.url(), None)
        .unwrap();
    assert!(matches!(
        m.create_worktree("sb1", "proj", "repo", "nope"),
        Err(WorktreeError::BranchMissing(_))
    ));
    for bad in ["../x", "a/../b", "-rf", "", "a b"] {
        assert!(
            matches!(
                m.create_worktree("sb1", "proj", "repo", bad),
                Err(WorktreeError::InvalidName(_))
            ),
            "{bad:?}"
        );
    }
    assert!(matches!(
        m.run_dir("../evil"),
        Err(WorktreeError::InvalidName(_))
    ));
    assert!(matches!(
        m.workspace_dir("sb1", "a/b"),
        Err(WorktreeError::InvalidName(_))
    ));
    assert!(matches!(
        m.cache_dir("p", ".."),
        Err(WorktreeError::InvalidName(_))
    ));
}

#[test]
fn a_fetch_without_credentials_fails_typed_and_leaves_no_residue() {
    // No network: a fake executor answers the way git does for a private HTTPS remote.
    let rec = Arc::new(RecordingUser::with_responder(None, |inv: &Invocation| {
        if inv.program == "test" {
            // The cache does not exist yet: a first fetch.
            Output {
                status: 1,
                ..Output::default()
            }
        } else if inv.args.iter().any(|a| a == "fetch") {
            Output {
                status: 128,
                stderr: "fatal: could not read Username for 'https://git.example': terminal prompts disabled\n".into(),
                ..Output::default()
            }
        } else {
            Output::default()
        }
    }));
    let m = WorktreeManager::new(Path::new("/r"), rec.clone(), "/usr/bin");
    let err = m
        .ensure_cache("sb1", "proj", "repo", "https://git.example/o/r.git", None)
        .unwrap_err();
    assert!(matches!(err, WorktreeError::CredentialsRequired), "{err}");
    let calls = rec.invocations();
    let last = calls.last().unwrap();
    assert_eq!(
        (last.program.as_str(), last.args.as_slice()),
        (
            "rm",
            ["-rf".to_owned(), "/r/cache/proj/repo.git".to_owned()].as_slice()
        )
    );
    let fetch = calls
        .iter()
        .find(|c| c.args.iter().any(|a| a == "fetch"))
        .unwrap();
    assert!(
        fetch
            .env
            .iter()
            .all(|(k, _)| k != "GIT_ASKPASS" && k != "WRAPT_GIT_TOKEN_FILE")
    );
}

#[test]
fn askpass_environment_and_script_use_the_token_file_and_are_removed() {
    let rec = Arc::new(RecordingUser::new(None));
    let m = WorktreeManager::new(Path::new("/r"), rec.clone(), "/usr/bin");
    let creds = Credentials {
        token_file: PathBuf::from("/dev/shm/wp/git-token"),
    };
    m.ensure_cache(
        "sb1",
        "proj",
        "repo",
        "https://git.example/o/r.git",
        Some(&creds),
    )
    .unwrap();
    let calls = rec.invocations();
    let fetch = calls
        .iter()
        .find(|c| c.args.iter().any(|a| a == "fetch"))
        .unwrap();
    let env = |k: &str| {
        fetch
            .env
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(env("GIT_ASKPASS"), Some("/r/run/sb1/askpass.sh"));
    assert_eq!(env("WRAPT_GIT_TOKEN_FILE"), Some("/dev/shm/wp/git-token"));
    assert_eq!(env("GIT_TERMINAL_PROMPT"), Some("0"));
    let tee = calls.iter().find(|c| c.program == "tee").unwrap();
    assert_eq!(tee.args, ["/r/run/sb1/askpass.sh"]);
    assert_eq!(tee.stdin.as_deref(), Some(ASKPASS_SCRIPT.as_bytes()));
    assert!(
        calls
            .iter()
            .any(|c| c.program == "chmod" && c.args == ["700", "/r/run/sb1/askpass.sh"])
    );
    let last = calls.last().unwrap();
    assert_eq!(
        (last.program.as_str(), last.args.as_slice()),
        (
            "rm",
            ["-rf".to_owned(), "/r/run/sb1/askpass.sh".to_owned()].as_slice()
        )
    );
    // The script carries no secret and no path.
    assert!(!ASKPASS_SCRIPT.contains("/dev/shm") && !ASKPASS_SCRIPT.contains("fake-token"));
}

#[test]
fn the_askpass_script_answers_username_and_password_prompts() {
    let t = tempfile::tempdir().unwrap();
    let script = t.path().join("askpass.sh");
    std::fs::write(&script, ASKPASS_SCRIPT).unwrap();
    let token = t.path().join("token");
    std::fs::write(&token, "fake-token-123\n").unwrap();
    let run = |prompt: &str| {
        let out = Command::new("sh")
            .arg(&script)
            .arg(prompt)
            .env_clear()
            .env("PATH", path_env())
            .env("WRAPT_GIT_TOKEN_FILE", &token)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    assert_eq!(
        run("Username for 'https://git.example': "),
        "x-access-token"
    );
    assert_eq!(
        run("Password for 'https://x-access-token@git.example': "),
        "fake-token-123"
    );
}

#[test]
fn with_an_agent_user_every_operation_goes_through_the_executor() {
    let f = Fixture::new();
    let rec = Arc::new(RecordingUser::new(Some("wp-agent")));
    let m = WorktreeManager::new(&f.root, rec.clone(), "/usr/bin");
    // The fake runs nothing, so the first fetch "succeeds" and nothing exists on disk.
    m.ensure_cache("sb1", "proj", "repo", "https://git.example/o/r.git", None)
        .unwrap();
    // The controller opens only the shared roots; every directory below them is the agent's.
    assert!(!f.root.join("run/sb1").exists());
    assert!(!f.root.join("cache/proj").exists());
    let programs: Vec<String> = rec
        .invocations()
        .iter()
        .map(|c| c.program.clone())
        .collect();
    assert!(
        programs
            .iter()
            .all(|p| p == "git" || p == "mkdir" || p == "test"),
        "{programs:?}"
    );
    // Every recorded call wraps into `sudo -n -u wp-agent -- env -i ... <program>`.
    for c in rec.invocations() {
        let w = sudo_wrap("wp-agent", &c);
        assert_eq!(w.program, "sudo");
        assert_eq!(&w.args[..6], ["-n", "-u", "wp-agent", "--", "env", "-i"]);
        assert!(w.env.is_empty());
        assert!(w.args.contains(&c.program));
    }
}

#[test]
fn sudo_wrapping_is_exact_and_never_a_shell_string() {
    let inv = Invocation::new("git", &["-C", "/r/a b", "status"])
        .with_env(vec![
            ("HOME".into(), "/r".into()),
            ("X".into(), "a=b".into()),
        ])
        .with_stdin(b"in".to_vec());
    let w = sudo_wrap("wp-agent", &inv);
    assert_eq!(w.program, "sudo");
    assert_eq!(
        w.args,
        [
            "-n", "-u", "wp-agent", "--", "env", "-i", "HOME=/r", "X=a=b", "git", "-C", "/r/a b",
            "status"
        ]
    );
    assert_eq!(w.stdin.as_deref(), Some(&b"in"[..]));
    // A hostile user name stays one argument after `-u`.
    let w = sudo_wrap("a; rm -rf /", &Invocation::new("true", &[]));
    assert_eq!(w.args[2], "a; rm -rf /");
    assert_eq!(w.args[3], "--");
}

/// What threadd's `default_reference` (crates/sandbox/threadd/src/steps.rs) accepts for the
/// repository's default branch: `origin/HEAD` in the worktree, then `HEAD` of the cache the
/// worktree shares. Returns the commit it resolves to, or `None` ("repository default branch
/// unavailable").
fn threadd_default_reference(dir: &Path, home: &Path) -> Option<String> {
    let resolve = |cwd: &Path, reference: &str| -> Option<String> {
        let out = Command::new("git")
            .args(["rev-parse", "--verify", "--quiet"])
            .arg(format!("{reference}^{{commit}}"))
            .current_dir(cwd)
            .env_clear()
            .env("PATH", path_env())
            .env("HOME", home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    if let Some(c) = resolve(dir, "origin/HEAD") {
        return Some(c);
    }
    let common = git(
        dir,
        home,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    resolve(Path::new(&common), "HEAD")
}

#[test]
fn m2_a_host_made_cache_records_the_remote_default_branch_for_threadd() {
    let f = Fixture::new();
    let m = f.manager();
    // The work is on `dev`; the repository's default branch is `main`.
    let dir = setup(&f, &m, "sb1", "dev");
    let main = git(&f.origin, &f.home, &["rev-parse", "refs/heads/main"]);
    assert_eq!(
        threadd_default_reference(&dir, &f.home),
        Some(main),
        "threadd must find the default branch, not the base branch of the work"
    );
}

/// Git's automatic maintenance (after a fetch, or `gc --auto`) runs in the foreground of the host
/// runner's own command, so it stays in the controller's process group and inside the call that
/// triggered it: the command-level
/// configuration of `git_env` overrides a repository that asks for detaching.
#[test]
fn git_maintenance_runs_in_the_foreground_of_the_call() {
    let f = Fixture::new();
    let m = f.manager();
    setup(&f, &m, "sb1", "main");
    let env = m.git_env("sb1", None).unwrap();
    // A repository whose own configuration triggers automatic packing and asks to detach it.
    let repo = f.home.join("busy");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &f.home, &["init", "--quiet"]);
    for (key, value) in [
        ("gc.autoPackLimit", "1"),
        ("gc.autoDetach", "true"),
        ("maintenance.autoDetach", "true"),
    ] {
        git(&repo, &f.home, &["config", key, value]);
    }
    let repo_s = repo.to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let mut all = vec!["-C", repo_s.as_str()];
        all.extend_from_slice(args);
        DirectUser
            .run(&Invocation::new("git", &all).with_env(env.clone()))
            .unwrap()
    };
    for key in ["gc.autoDetach", "maintenance.autoDetach"] {
        let out = run(&["config", "--get", key]);
        assert_eq!(
            out.stdout.trim(),
            "false",
            "{key} as the host runner's git sees it"
        );
    }
    // Three packs (over the limit of one): the next `gc --auto` packs, and has packed when it
    // returns, because nothing was left running in the background.
    for n in 0..3 {
        std::fs::write(repo.join(format!("f{n}")), format!("{n}\n")).unwrap();
        git(&repo, &f.home, &["add", "."]);
        git(
            &repo,
            &f.home,
            &["-c", "gc.auto=0", "commit", "--quiet", "-m", "c"],
        );
        git(&repo, &f.home, &["-c", "gc.auto=0", "repack", "-q"]);
    }
    let packs = || {
        std::fs::read_dir(repo.join(".git/objects/pack"))
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "pack"))
            })
            .count()
    };
    assert_eq!(packs(), 3);
    let out = run(&["gc", "--auto"]);
    assert!(out.success(), "{}", out.stderr);
    assert_eq!(packs(), 1, "packed in the foreground: {}", out.stderr);
}
