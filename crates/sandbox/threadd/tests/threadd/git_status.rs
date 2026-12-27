//! TC8: the live git status report (`git.status`), on real git and a paused clock.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common::{settings, temp};
use serde_json::json;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{broadcast, watch};
use wrapt_threadd::{
    git_status::{self, FileStatus, GitPoke, RepoStatus},
    protocol::RepoSpec,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(["-c", "safe.directory=*"])
        .args(["-c", "user.name=Example Builder"])
        .args(["-c", "user.email=builder@wrapt.example"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn spec() -> RepoSpec {
    RepoSpec {
        repo: "acme/app".into(),
        branch: "main".into(),
        base_branch: "main".into(),
        created_branch: false,
        start_from: None,
    }
}

fn lines(n: usize, tag: &str) -> String {
    (0..n).map(|i| format!("{tag} {i}\n")).collect()
}

struct Fixture {
    _dir: tempfile::TempDir,
    work: std::path::PathBuf,
    cfg: wrapt_threadd::Settings,
}

/// A clone with an upstream, one pushed commit and the files the cases below change.
fn fixture() -> Fixture {
    let dir = temp();
    let bare = dir.path().join("remote.git");
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    git(
        dir.path(),
        &[
            "init",
            "--bare",
            "--initial-branch=main",
            bare.to_str().unwrap(),
        ],
    );
    git(&work, &["init", "--initial-branch=main"]);
    git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
    std::fs::write(work.join("a.rs"), lines(10, "a")).unwrap();
    std::fs::write(work.join("c.rs"), lines(2, "c")).unwrap();
    std::fs::write(work.join("old.rs"), lines(20, "old")).unwrap();
    std::fs::write(work.join("bin.dat"), [0_u8, 1, 2, 0, 3]).unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "fixture"]);
    git(&work, &["push", "-u", "origin", "main"]);
    let cfg = settings(dir.path());
    Fixture {
        _dir: dir,
        work,
        cfg,
    }
}

fn change_set(work: &Path) {
    // One local commit, so the branch is one ahead.
    std::fs::write(work.join("local.txt"), "local\n").unwrap();
    git(work, &["add", "local.txt"]);
    git(work, &["commit", "-m", "local"]);
    // Modified: one line replaced and one added.
    let mut a = lines(10, "a");
    a = a.replacen("a 0\n", "changed\n", 1);
    a.push_str("extra\n");
    std::fs::write(work.join("a.rs"), a).unwrap();
    // Added (staged), deleted, renamed (staged), binary modified, untracked (text, empty, binary).
    std::fs::write(work.join("added.rs"), lines(4, "n")).unwrap();
    git(work, &["add", "added.rs"]);
    std::fs::remove_file(work.join("c.rs")).unwrap();
    git(work, &["mv", "old.rs", "new.rs"]);
    std::fs::write(work.join("bin.dat"), [9_u8, 0, 0, 7]).unwrap();
    std::fs::write(work.join("u.txt"), lines(3, "u")).unwrap();
    std::fs::write(work.join("e.txt"), "").unwrap();
    std::fs::write(work.join("u.bin"), [0_u8, 255, 0, 1]).unwrap();
}

fn file(path: &str, additions: u64, deletions: u64, status: &str) -> serde_json::Value {
    json!({"path":path,"additions":additions,"deletions":deletions,"status":status})
}

#[tokio::test]
async fn a_change_set_gives_per_file_status_counts_totals_branch_and_ahead() {
    let f = fixture();
    change_set(&f.work);
    let status = git_status::repo_status(&f.cfg, &f.work, &spec())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&status).unwrap(),
        json!({
            "repo":"acme/app","branch":"main","ahead":1,"files_changed":8,"additions":9,"deletions":3,
            "files":[
                file("a.rs",2,1,"modified"),
                file("added.rs",4,0,"added"),
                file("bin.dat",0,0,"modified"),
                file("c.rs",0,2,"deleted"),
                file("e.txt",0,0,"untracked"),
                file("new.rs",0,0,"renamed"),
                file("u.bin",0,0,"untracked"),
                file("u.txt",3,0,"untracked"),
            ],
            "more":0
        })
    );
    // Without an upstream the base branch's remote-tracking ref is the reference.
    git(&f.work, &["branch", "--unset-upstream"]);
    let status = git_status::repo_status(&f.cfg, &f.work, &spec())
        .await
        .unwrap();
    assert_eq!(status.ahead, 1);
    // A detached HEAD has no branch.
    git(&f.work, &["checkout", "--detach"]);
    let status = git_status::repo_status(&f.cfg, &f.work, &spec())
        .await
        .unwrap();
    assert_eq!(status.branch, None);
    assert_eq!(status.files_changed, 8);
}

#[tokio::test]
async fn a_clean_clone_is_empty_and_a_repository_without_commits_diffs_the_empty_tree() {
    let f = fixture();
    let status = git_status::repo_status(&f.cfg, &f.work, &spec())
        .await
        .unwrap();
    assert_eq!((status.files_changed, status.ahead, status.more), (0, 0, 0));
    assert!(status.files.is_empty());

    let dir = temp();
    git(dir.path(), &["init", "--initial-branch=main"]);
    std::fs::write(dir.path().join("first.txt"), lines(2, "x")).unwrap();
    std::fs::write(dir.path().join("staged.txt"), lines(5, "s")).unwrap();
    git(dir.path(), &["add", "staged.txt"]);
    let status = git_status::repo_status(&f.cfg, dir.path(), &spec())
        .await
        .unwrap();
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert_eq!(status.ahead, 0);
    assert_eq!(
        (status.files_changed, status.additions, status.deletions),
        (2, 7, 0)
    );
    assert_eq!(status.files[0].path, "first.txt");
    assert_eq!(status.files[1].status, "added");
}

#[tokio::test]
async fn a_merge_conflict_is_conflicted() {
    let f = fixture();
    git(&f.work, &["checkout", "-b", "side"]);
    std::fs::write(f.work.join("a.rs"), "side\n").unwrap();
    git(&f.work, &["commit", "-am", "side"]);
    git(&f.work, &["checkout", "main"]);
    std::fs::write(f.work.join("a.rs"), "main\n").unwrap();
    git(&f.work, &["commit", "-am", "main"]);
    // The identity is given, as in `git()`: without one (CI) the merge stops before it conflicts.
    let merge = std::process::Command::new("git")
        .current_dir(&f.work)
        .args(["-c", "user.name=Example Builder"])
        .args(["-c", "user.email=builder@wrapt.example"])
        .args(["merge", "side"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(!merge.status.success());
    assert!(
        String::from_utf8_lossy(&merge.stdout).contains("CONFLICT"),
        "{}",
        String::from_utf8_lossy(&merge.stderr)
    );
    let status = git_status::repo_status(&f.cfg, &f.work, &spec())
        .await
        .unwrap();
    assert_eq!(status.files.len(), 1);
    assert_eq!(status.files[0].path, "a.rs");
    assert_eq!(status.files[0].status, "conflicted");
}

#[tokio::test]
async fn untracked_lines_are_counted_when_the_repository_forces_colour() {
    // `color.ui=always` must not hide the untracked files' lines.
    let f = fixture();
    git(&f.work, &["config", "color.ui", "always"]);
    std::fs::write(f.work.join("u.txt"), lines(3, "u")).unwrap();
    let status = git_status::repo_status(&f.cfg, &f.work, &spec())
        .await
        .unwrap();
    assert_eq!(
        status.files,
        vec![FileStatus {
            path: "u.txt".into(),
            additions: 3,
            deletions: 0,
            status: "untracked".into(),
        }]
    );
}

#[tokio::test]
async fn a_rename_that_the_diff_does_not_pair_keeps_the_old_paths_deletions() {
    // Status pairs a staged rename, but the rewritten file is no
    // longer similar enough for `git diff -M`, which then lists the old path as deleted.
    let f = fixture();
    git(&f.work, &["mv", "old.rs", "new.rs"]);
    std::fs::write(f.work.join("new.rs"), lines(31, "rewritten")).unwrap();
    let status = git_status::repo_status(&f.cfg, &f.work, &spec())
        .await
        .unwrap();
    assert_eq!(
        status.files,
        vec![FileStatus {
            path: "new.rs".into(),
            additions: 31,
            deletions: 20,
            status: "renamed".into(),
        }]
    );
    assert_eq!((status.additions, status.deletions), (31, 20));
}

#[tokio::test]
async fn a_directory_that_is_not_a_repository_is_an_error() {
    let f = fixture();
    let plain = temp();
    assert!(
        git_status::repo_status(&f.cfg, plain.path(), &spec())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn two_hundred_and_fifty_files_give_two_hundred_paths_and_a_more_count() {
    let f = fixture();
    for n in 0..250 {
        std::fs::write(f.work.join(format!("f{n:03}.txt")), "one\n").unwrap();
    }
    let status = git_status::repo_status(&f.cfg, &f.work, &spec())
        .await
        .unwrap();
    assert_eq!(status.files.len(), 200);
    assert_eq!(status.more, 50);
    assert_eq!(status.files_changed, 250);
    assert_eq!((status.additions, status.deletions), (250, 0));
    assert_eq!(status.files[0].path, "f000.txt");
    assert_eq!(status.files[199].path, "f199.txt");
}

fn repo_with(n: usize, path_len: usize, name: &str) -> RepoStatus {
    RepoStatus {
        repo: name.into(),
        branch: Some("main".into()),
        ahead: 0,
        files_changed: n as u64,
        additions: n as u64,
        deletions: 0,
        files: (0..n)
            .map(|i| FileStatus {
                path: format!("{i:04}{}", "x".repeat(path_len)),
                additions: 1,
                deletions: 0,
                status: "modified".into(),
            })
            .collect(),
        more: 0,
    }
}

#[test]
fn the_size_bound_moves_files_from_the_longest_list_into_more() {
    let mut repos = vec![
        repo_with(200, 3000, "acme/app"),
        repo_with(3, 10, "acme/small"),
    ];
    assert!(
        serde_json::to_vec(&json!({"repos":repos})).unwrap().len() > git_status::MAX_DATA_BYTES
    );
    git_status::bound(&mut repos);
    let size = serde_json::to_vec(&json!({"repos":repos})).unwrap().len();
    assert!(size <= git_status::MAX_DATA_BYTES, "{size}");
    assert!(repos[0].files.len() < 200);
    assert_eq!(repos[0].files.len() as u64 + repos[0].more, 200);
    assert_eq!(repos[0].files_changed, 200);
    assert_eq!(
        repos[0].files[0].path[..4],
        *"0000",
        "the head of the list stays"
    );
    assert_eq!(repos[1].files.len(), 3, "a short list is untouched");
    // A report that already fits is not changed.
    let mut small = vec![repo_with(5, 10, "acme/app")];
    let before = serde_json::to_value(&small).unwrap();
    git_status::bound(&mut small);
    assert_eq!(serde_json::to_value(&small).unwrap(), before);
}

fn counter() -> (Arc<AtomicUsize>, impl FnMut() -> std::future::Ready<()>) {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    (count, move || {
        seen.fetch_add(1, Ordering::SeqCst);
        std::future::ready(())
    })
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(10)).await;
}

#[tokio::test(start_paused = true)]
async fn debounced_pokes_give_one_report_per_window_and_now_reports_at_once() {
    let (tx, rx) = broadcast::channel(64);
    let (stop_tx, stop) = watch::channel(false);
    let (count, report) = counter();
    let task = tokio::spawn(git_status::run_scheduler(
        Duration::from_secs(5),
        rx,
        stop,
        report,
    ));
    // The first poke after a quiet period reports at once.
    tx.send(GitPoke::Debounced).unwrap();
    settle().await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    // Several pokes inside the window wait and give exactly one report at its end.
    for _ in 0..4 {
        tx.send(GitPoke::Debounced).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(count.load(Ordering::SeqCst), 1, "still inside the window");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(count.load(Ordering::SeqCst), 2);
    // Nothing more without a poke.
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(count.load(Ordering::SeqCst), 2);
    // Now reports at once, inside a window too, and restarts the window.
    tx.send(GitPoke::Debounced).unwrap();
    settle().await;
    assert_eq!(count.load(Ordering::SeqCst), 3);
    tx.send(GitPoke::Now).unwrap();
    settle().await;
    assert_eq!(count.load(Ordering::SeqCst), 4);
    tx.send(GitPoke::Debounced).unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(count.load(Ordering::SeqCst), 4);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(count.load(Ordering::SeqCst), 5);
    stop_tx.send(true).unwrap();
    task.await.unwrap();
}

#[test]
fn the_capability_is_named_git_status_v1() {
    assert_eq!(git_status::CAPABILITY, "git_status_v1");
}
