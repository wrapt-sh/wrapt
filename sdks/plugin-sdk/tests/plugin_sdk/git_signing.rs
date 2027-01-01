//! Git and SSH signature logic on local fixtures (no network). Repositories and ed25519 keys are
//! built in temp directories with `git` and `ssh-keygen`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};
use wrapt_plugin_sdk::git::{self, Source};
use wrapt_plugin_sdk::marketplace::{INDEX_NAMESPACE, SIGNATURE_FILE_NAME};
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugin_sdk::signing::{self, AllowedSigners};

/// False (with a message) when git or ssh-keygen is missing; a missing tool on CI is a failure.
fn tools() -> bool {
    let have = |program: &str, arg: &str| {
        Command::new(program)
            .arg(arg)
            .output()
            .is_ok_and(|o| o.status.success() || !o.stderr.is_empty())
    };
    let ok = have("git", "--version") && have("ssh-keygen", "-?");
    assert!(
        ok || std::env::var_os("CI").is_none(),
        "git and ssh-keygen are required on CI"
    );
    if !ok {
        eprintln!("SKIPPED: git or ssh-keygen is not installed");
    }
    ok
}

macro_rules! need_tools {
    () => {
        if !tools() {
            return;
        }
    };
}

fn sh(dir: &Path, program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.example")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.example")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Key {
    private: PathBuf,
    public_line: String,
}

fn keygen(dir: &Path, name: &str) -> Key {
    let private = dir.join(name);
    sh(
        dir,
        "ssh-keygen",
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "signer@example.example",
            "-f",
            name,
        ],
    );
    let public_line = std::fs::read_to_string(dir.join(format!("{name}.pub")))
        .unwrap()
        .trim()
        .to_string();
    Key {
        private,
        public_line,
    }
}

fn write(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A repository with a root plugin, a monorepo subdirectory, an executable and a safe symlink.
fn make_repo(root: &Path) -> (PathBuf, String) {
    let repo = root.join("plugin-repo");
    std::fs::create_dir_all(&repo).unwrap();
    sh(&repo, "git", &["init", "-q", "-b", "main"]);
    write(&repo, "wrapt-plugin.json", "{\"root\":true}\n");
    write(&repo, "skills/one.md", "# one\n");
    write(&repo, "packs/acme/wrapt-plugin.json", "{\"sub\":true}\n");
    write(&repo, "packs/acme/data/a.txt", "a\n");
    write(&repo, "packs/acme/run.sh", "#!/bin/sh\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            repo.join("packs/acme/run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::os::unix::fs::symlink("data/a.txt", repo.join("packs/acme/link")).unwrap();
    }
    commit(&repo, "first")
}

fn commit(repo: &Path, msg: &str) -> (PathBuf, String) {
    sh(repo, "git", &["add", "-A"]);
    sh(
        repo,
        "git",
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", msg],
    );
    (repo.to_path_buf(), sh(repo, "git", &["rev-parse", "HEAD"]))
}

fn signed_tag(repo: &Path, name: &str, key: &Key) {
    sh(
        repo,
        "git",
        &[
            "-c",
            "gpg.format=ssh",
            "-c",
            &format!("user.signingkey={}", key.private.display()),
            "tag",
            "-s",
            "-m",
            "release",
            name,
        ],
    );
}

fn signers(keys: &[&Key]) -> AllowedSigners {
    let lines: Vec<String> = keys.iter().map(|k| k.public_line.clone()).collect();
    AllowedSigners::new(&lines).unwrap()
}

fn local(repo: &Path) -> Source {
    Source::parse(repo.to_str().unwrap(), true).unwrap()
}

fn own_archive_hash(repo: &Path, commit: &str, subdir: &str) -> String {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo)
        .args(["-c", "tar.umask=0002", "archive", "--format=tar", commit]);
    if !subdir.is_empty() {
        cmd.args(["--", subdir]);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success());
    format!("{:x}", Sha256::digest(&out.stdout))
}

// URL checks ---------------------------------------------------------------------------

#[test]
fn urls_are_checked() {
    for ok in [
        "https://git.example/wrapt-plugins/acme",
        "ssh://git@git.example/wrapt-plugins/acme.git",
        "git@git.example:wrapt-plugins/acme.git",
    ] {
        assert!(
            matches!(Source::parse(ok, false), Ok(Source::Remote(_))),
            "{ok}"
        );
    }
    for bad in [
        "-oProxyCommand=touch /tmp/x",
        "--upload-pack=x",
        "ext::sh -c touch% /tmp/x",
        "ext::example",
        "fd::17",
        "http://git.example/x",
        "git://git.example/x",
        "ftp://git.example/x",
        "https://",
        "https://-oProxy/x",
        "ssh://-oProxyCommand=x/y",
        "-oFoo@host:path",
        "host:path",
        "some/relative/path",
        "",
        "https://git.example/a b",
        "git@git.example:a\nb",
    ] {
        let err = Source::parse(bad, true).expect_err(bad);
        assert_eq!(err.code(), "source_not_allowed", "{bad}");
    }
}

#[test]
fn local_sources_need_the_instance_setting() {
    for url in [
        "/srv/repos/acme",
        "file:///srv/repos/acme",
        "./acme",
        "../acme",
    ] {
        let err = Source::parse(url, false).unwrap_err();
        assert_eq!(err.code(), "source_not_allowed", "{url}");
        let ok = Source::parse(url, true).unwrap();
        assert!(ok.is_local(), "{url}");
    }
    assert_eq!(
        Source::parse("file:///srv/repos/acme", true).unwrap(),
        Source::Local(PathBuf::from("/srv/repos/acme"))
    );
    assert!(Source::parse("file://host/x", true).is_err());
}

// fingerprint -----------------------------------------------------------------------------

#[test]
fn fingerprint_equals_ssh_keygen() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "k1");
    let listed = sh(
        dir.path(),
        "ssh-keygen",
        &["-l", "-E", "sha256", "-f", "k1.pub"],
    );
    let expected = listed.split_whitespace().nth(1).unwrap();
    assert_eq!(signing::fingerprint(&key.public_line).unwrap(), expected);
    assert!(expected.starts_with("SHA256:") && !expected.ends_with('='));
}

/// A public key line: the kind and its fields, each with its length in front.
fn key_line(kind: &str, fields: &[&[u8]]) -> String {
    let mut blob = Vec::new();
    for field in std::iter::once(&kind.as_bytes()).chain(fields) {
        blob.extend(u32::try_from(field.len()).unwrap().to_be_bytes());
        blob.extend(*field);
    }
    format!("{kind} {} signer@example.example", STANDARD.encode(blob))
}

/// One key of every kind that `ssh-keygen -Y` signs with.
fn one_of_every_kind(dir: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    for kind in [
        &["ed25519"][..],
        &["rsa", "-b", "2048"],
        &["ecdsa", "-b", "256"],
        &["ecdsa", "-b", "384"],
        &["ecdsa", "-b", "521"],
    ] {
        let name = kind.concat();
        let mut args = vec!["-q", "-N", "", "-f", &name, "-t"];
        args.extend(kind);
        sh(dir, "ssh-keygen", &args);
        keys.push(std::fs::read_to_string(dir.join(format!("{name}.pub"))).unwrap());
    }
    // These two live in hardware.
    let point = STANDARD
        .decode(keys[2].split(' ').nth(1).unwrap())
        .unwrap()
        .split_off(4 + 19 + 4 + 8 + 4);
    keys.push(key_line("sk-ssh-ed25519@openssh.com", &[&[7; 32], b"ssh:"]));
    keys.push(key_line(
        "sk-ecdsa-sha2-nistp256@openssh.com",
        &[b"nistp256", &point, b"ssh:"],
    ));
    keys
}

/// The fingerprint that `ssh-keygen` shows for a line, if it reads the line.
fn listed(dir: &Path, line: &str) -> Option<String> {
    std::fs::write(dir.join("line.pub"), line).unwrap();
    let out = Command::new("ssh-keygen")
        .args(["-l", "-E", "sha256", "-f", "line.pub"])
        .current_dir(dir)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let print = text.split_whitespace().nth(1).map(str::to_owned);
    print.filter(|_| out.status.success())
}

/// A key that `ssh-keygen` does not read checks no signature, so it must not count as one.
#[test]
fn a_key_is_read_whole_or_not_at_all() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    for key in one_of_every_kind(dir.path()) {
        let (kind, rest) = key.split_once(' ').unwrap();
        let expected = listed(dir.path(), &key);
        assert!(expected.is_some(), "{key}");
        assert_eq!(signing::fingerprint(&key).ok(), expected, "{kind}");

        let blob = STANDARD.decode(rest.split(' ').next().unwrap().trim());
        let blob = blob.unwrap();
        let mut last = 0;
        let mut next = 0;
        while next < blob.len() {
            last = next;
            let len = <[u8; 4]>::try_from(&blob[next..next + 4]).unwrap();
            next += 4 + usize::try_from(u32::from_be_bytes(len)).unwrap();
        }
        let longer = |more: &[u8]| [&blob, more].concat();
        for (bad, why) in [
            (blob[..blob.len() - 1].to_vec(), "without its last byte"),
            (blob[..last].to_vec(), "without its last field"),
            (longer(&[0]), "with a byte more"),
            (longer(&[0, 0, 0, 1, 7]), "with a field more"),
        ] {
            let line = format!("{kind} {}", STANDARD.encode(bad));
            assert_eq!(listed(dir.path(), &line), None, "{kind} {why}");
            let e = signing::fingerprint(&line).unwrap_err();
            assert_eq!(e.code(), "index_invalid", "{kind} {why}");
            assert!(AllowedSigners::new(&[line]).is_err(), "{kind} {why}");
        }
    }
    // Each field has its length in front, and still it is no key.
    for (kind, fields) in [
        ("ssh-ed25519", &[&[7; 31][..]][..]),
        ("ssh-ed25519", &[&[7; 33]]),
        ("ssh-rsa", &[b"", &[7; 256]]),
        ("ssh-dss", &[&[7; 128], &[7; 20], &[7; 128], &[7; 128]]),
        ("ssh-example", &[&[7; 32]]),
    ] {
        let line = key_line(kind, fields);
        assert!(signing::fingerprint(&line).is_err(), "{line}");
    }
}

#[test]
fn fingerprint_refuses_non_keys() {
    for bad in [
        "",
        "ssh-ed25519",
        "ssh-ed25519 !!!notbase64",
        "ssh-ed25519 AAAA",
        "ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIEexampleexampleexampleexampleexampleexample",
    ] {
        assert_eq!(
            signing::fingerprint(bad).unwrap_err().code(),
            "index_invalid",
            "{bad}"
        );
    }
    assert!(AllowedSigners::new(&["nonsense".to_string()]).is_err());
}

// index signatures --------------------------------------------------------------------------

fn sign_index(dir: &Path, key: &Key, index: &str) -> (Vec<u8>, Vec<u8>) {
    write(dir, "wrapt-marketplace.json", index);
    sh(
        dir,
        "ssh-keygen",
        &[
            "-Y",
            "sign",
            "-f",
            key.private.to_str().unwrap(),
            "-n",
            INDEX_NAMESPACE,
            "wrapt-marketplace.json",
        ],
    );
    (
        std::fs::read(dir.join("wrapt-marketplace.json")).unwrap(),
        std::fs::read(dir.join(SIGNATURE_FILE_NAME)).unwrap(),
    )
}

#[test]
fn an_index_signed_before_the_sweep_still_verifies() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "good");
    write(
        dir.path(),
        "workplace-marketplace.json",
        "{\"marketplace\":{}}\n",
    );
    sh(
        dir.path(),
        "ssh-keygen",
        &[
            "-Y",
            "sign",
            "-f",
            key.private.to_str().unwrap(),
            "-n",
            "workplace-marketplace", // legacy (ADR-0124): removed in WR3
            "workplace-marketplace.json",
        ],
    );
    let index = std::fs::read(dir.path().join("workplace-marketplace.json")).unwrap();
    let sig = std::fs::read(dir.path().join("workplace-marketplace.json.sig")).unwrap();
    signing::verify_index(&index, Some(&sig), &signers(&[&key])).unwrap();
    // A tampered index is still refused.
    let mut bad = index.clone();
    bad.push(b'\n');
    assert!(signing::verify_index(&bad, Some(&sig), &signers(&[&key])).is_err());
}

#[test]
fn index_signature_accepts_the_right_key_and_refuses_three_failures() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "good");
    let other = keygen(dir.path(), "other");
    let (index, sig) = sign_index(dir.path(), &key, "{\"marketplace\":{}}\n");

    signing::verify_index(&index, Some(&sig), &signers(&[&key])).unwrap();
    // Several approved keys: any one may have signed.
    signing::verify_index(&index, Some(&sig), &signers(&[&other, &key])).unwrap();

    let wrong = signing::verify_index(&index, Some(&sig), &signers(&[&other])).unwrap_err();
    assert!(
        matches!(wrong, Refusal::IndexSignatureInvalid(_)),
        "{wrong:?}"
    );

    let mut tampered = index.clone();
    tampered.extend_from_slice(b" ");
    let t = signing::verify_index(&tampered, Some(&sig), &signers(&[&key])).unwrap_err();
    assert!(matches!(t, Refusal::IndexSignatureInvalid(_)), "{t:?}");

    let missing = signing::verify_index(&index, None, &signers(&[&key])).unwrap_err();
    assert_eq!(missing, Refusal::IndexSignatureMissing);
    let empty = signing::verify_index(&index, Some(b""), &signers(&[&key])).unwrap_err();
    assert_eq!(empty, Refusal::IndexSignatureMissing);

    assert_eq!(missing.code(), "index_signature_missing");
    assert_eq!(wrong.code(), "index_signature_invalid");
    assert_ne!(missing, wrong);
}

#[test]
fn index_signature_needs_the_index_namespace_and_some_key() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "good");
    write(dir.path(), "msg", "hello\n");
    // A signature made for another namespace must not verify as an index signature.
    sh(
        dir.path(),
        "ssh-keygen",
        &[
            "-Y",
            "sign",
            "-f",
            key.private.to_str().unwrap(),
            "-n",
            "git",
            "msg",
        ],
    );
    let msg = std::fs::read(dir.path().join("msg")).unwrap();
    let sig = std::fs::read(dir.path().join("msg.sig")).unwrap();
    let err = signing::verify_index(&msg, Some(&sig), &signers(&[&key])).unwrap_err();
    assert!(matches!(err, Refusal::IndexSignatureInvalid(_)));
    let none = signing::verify_index(&msg, Some(&sig), &AllowedSigners::new(&[]).unwrap());
    assert!(matches!(none, Err(Refusal::IndexSignatureInvalid(_))));
    let garbage = signing::verify_index(&msg, Some(b"not a signature"), &signers(&[&key]));
    assert!(matches!(garbage, Err(Refusal::IndexSignatureInvalid(_))));
}

// fetch, hash, read, extract ------------------------------------------------------------

#[test]
fn fetch_tag_returns_the_peeled_commit() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "k");
    let (repo, head) = make_repo(dir.path());
    signed_tag(&repo, "v1.0.0", &key);
    let bare = dir.path().join("fetched");
    let commit = git::fetch_tag(&local(&repo), "v1.0.0", &bare).unwrap();
    assert_eq!(commit, head);
    assert_eq!(git::peel(&bare, "v1.0.0").unwrap(), head);

    let missing = git::fetch_tag(&local(&repo), "v9.9.9", &dir.path().join("m")).unwrap_err();
    assert_eq!(missing.code(), "tag_missing");
    for bad in ["-x", "a..b", "a b", "", "v1:v2"] {
        let err = git::fetch_tag(&local(&repo), bad, &dir.path().join("b")).unwrap_err();
        assert_eq!(err.code(), "tag_missing", "{bad}");
    }
    let gone = git::fetch_tag(
        &Source::Local(dir.path().join("nope")),
        "v1.0.0",
        &dir.path().join("g"),
    )
    .unwrap_err();
    assert_eq!(gone.code(), "fetch_failed");
}

#[test]
fn archive_hash_matches_git_archive_and_is_stable() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let (repo, head) = make_repo(dir.path());
    let whole = git::archive_hash(&repo, &head, "").unwrap();
    assert_eq!(whole, own_archive_hash(&repo, &head, ""));
    assert_eq!(whole, git::archive_hash(&repo, &head, "").unwrap());
    let sub = git::archive_hash(&repo, &head, "packs/acme").unwrap();
    assert_eq!(sub, own_archive_hash(&repo, &head, "packs/acme"));
    assert_ne!(sub, whole);
    assert_eq!(whole.len(), 64);
    assert_eq!(
        git::archive_hash(&repo, &head, "../x").unwrap_err().code(),
        "fetch_failed"
    );
    assert_eq!(
        git::archive_hash(&repo, &head, "no/such/dir")
            .unwrap_err()
            .code(),
        "fetch_failed"
    );
    assert_eq!(
        git::archive_hash(&repo, "HEAD", "").unwrap_err().code(),
        "fetch_failed"
    );
}

#[test]
fn archive_hash_is_capped() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let (repo, head) = make_repo(dir.path());
    let err = git::archive_hash_with_limit(&repo, &head, "", 1024).unwrap_err();
    assert_eq!(err, Refusal::ArchiveTooLarge(1024));
    assert_eq!(err.code(), "archive_too_large");
    git::archive_hash_with_limit(&repo, &head, "", 1024 * 1024).unwrap();
}

#[test]
fn read_file_at_reads_and_reports_absence() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let (repo, head) = make_repo(dir.path());
    assert_eq!(
        git::read_file_at(&repo, &head, "wrapt-plugin.json").unwrap(),
        Some(b"{\"root\":true}\n".to_vec())
    );
    assert_eq!(
        git::read_file_at(&repo, &head, "packs/acme/wrapt-plugin.json").unwrap(),
        Some(b"{\"sub\":true}\n".to_vec())
    );
    assert_eq!(git::read_file_at(&repo, &head, "nope.json").unwrap(), None);
    assert_eq!(git::read_file_at(&repo, &head, "packs").unwrap(), None);
    assert!(git::read_file_at(&repo, &head, "../x").is_err());
}

#[test]
fn extract_strips_the_subdir_and_keeps_modes_and_safe_links() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let (repo, head) = make_repo(dir.path());
    let dest = dir.path().join("out");
    git::extract(&repo, &head, "packs/acme", &dest).unwrap();
    assert_eq!(
        std::fs::read_to_string(dest.join("wrapt-plugin.json")).unwrap(),
        "{\"sub\":true}\n"
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("data/a.txt")).unwrap(),
        "a\n"
    );
    assert!(!dest.join("skills").exists() && !dest.join("packs").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dest.join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        let mode = std::fs::metadata(dest.join("data/a.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
        assert_eq!(
            std::fs::read_link(dest.join("link")).unwrap(),
            PathBuf::from("data/a.txt")
        );
    }

    let whole = dir.path().join("whole");
    git::extract(&repo, &head, "", &whole).unwrap();
    assert!(whole.join("skills/one.md").exists());
    assert!(whole.join("packs/acme/wrapt-plugin.json").exists());

    let err =
        git::extract_with_limit(&repo, &head, "", &dir.path().join("small"), 2048).unwrap_err();
    assert_eq!(err.code(), "archive_too_large");
}

#[cfg(unix)]
#[test]
fn extract_refuses_symlinks_that_leave_the_destination() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("evil");
    std::fs::create_dir_all(&repo).unwrap();
    sh(&repo, "git", &["init", "-q", "-b", "main"]);
    write(&repo, "p/ok.txt", "ok\n");
    std::os::unix::fs::symlink("../../outside", repo.join("p/up")).unwrap();
    let (repo, head) = commit(&repo, "evil");
    let err = git::extract(&repo, &head, "p", &dir.path().join("out")).unwrap_err();
    assert_eq!(err.code(), "fetch_failed");
    assert!(err.to_string().contains("outside"), "{err}");

    let abs = dir.path().join("evil2");
    std::fs::create_dir_all(&abs).unwrap();
    sh(&abs, "git", &["init", "-q", "-b", "main"]);
    std::os::unix::fs::symlink("/etc/passwd", abs.join("pw")).unwrap();
    let (abs, head2) = commit(&abs, "abs");
    assert!(git::extract(&abs, &head2, "", &dir.path().join("out2")).is_err());
    assert!(!dir.path().join("outside").exists());
}

/// A repository whose root holds only the given `(name, target)` symlinks plus one file.
#[cfg(unix)]
fn link_repo(base: &std::path::Path, name: &str, links: &[(&str, &str)]) -> (PathBuf, String) {
    let repo = base.join(name);
    std::fs::create_dir_all(&repo).unwrap();
    sh(&repo, "git", &["init", "-q", "-b", "main"]);
    write(&repo, "real/ok.txt", "ok\n");
    for (link, target) in links {
        std::os::unix::fs::symlink(target, repo.join(link)).unwrap();
    }
    commit(&repo, name)
}

#[cfg(unix)]
#[test]
fn extract_refuses_a_chain_of_symlinks_that_resolves_outside_the_destination() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    // a -> "." is inside; b -> "a/.." is the parent of the destination once a is resolved.
    let (repo, head) = link_repo(dir.path(), "chain", &[("a", "."), ("b", "a/..")]);
    let out = dir.path().join("out");
    let err = git::extract(&repo, &head, "", &out).unwrap_err();
    assert_eq!(err.code(), "fetch_failed");
    assert!(err.to_string().contains("outside"), "{err}");
    assert!(
        std::fs::symlink_metadata(out.join("b")).is_err(),
        "no escaping link is left in the destination"
    );
}

#[cfg(unix)]
#[test]
fn extract_refuses_a_forward_reference_that_resolves_outside_the_destination() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    // "a" comes first in the archive and goes through "b", which is declared after it.
    let (repo, head) = link_repo(dir.path(), "forward", &[("a", "b/.."), ("b", ".")]);
    let err = git::extract(&repo, &head, "", &dir.path().join("out")).unwrap_err();
    assert_eq!(err.code(), "fetch_failed");
    assert!(err.to_string().contains("outside"), "{err}");
}

#[cfg(unix)]
#[test]
fn extract_refuses_symlink_loops_and_keeps_harmless_chains() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let (repo, head) = link_repo(dir.path(), "loop", &[("x", "y"), ("y", "x")]);
    assert!(git::extract(&repo, &head, "", &dir.path().join("out")).is_err());
    let (repo, head) = link_repo(
        dir.path(),
        "fine",
        &[("a", "."), ("b", "a/real"), ("c", "real/../real/ok.txt")],
    );
    let out = dir.path().join("fine-out");
    git::extract(&repo, &head, "", &out).unwrap();
    assert_eq!(std::fs::read_to_string(out.join("c")).unwrap(), "ok\n");
}

#[test]
fn fetch_commit_gets_an_untagged_commit() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let (repo, head) = make_repo(dir.path());
    let dest = dir.path().join("by-commit");
    git::fetch_commit(&local(&repo), &head, &dest).unwrap();
    assert_eq!(
        git::archive_hash(&dest, &head, "packs/acme").unwrap(),
        own_archive_hash(&repo, &head, "packs/acme")
    );
    let unknown = "0123456789abcdef0123456789abcdef01234567";
    let err = git::fetch_commit(&local(&repo), unknown, &dir.path().join("x")).unwrap_err();
    assert_eq!(err.code(), "fetch_failed");
    let err = git::fetch_commit(&local(&repo), "HEAD", &dir.path().join("y")).unwrap_err();
    assert_eq!(err.code(), "fetch_failed");
}

// tag signatures -------------------------------------------------------------------------

#[test]
fn verify_tag_accepts_a_signed_tag() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "k");
    let other = keygen(dir.path(), "other");
    let (repo, head) = make_repo(dir.path());
    signed_tag(&repo, "v1.0.0", &key);
    let bare = dir.path().join("fetched");
    git::fetch_tag(&local(&repo), "v1.0.0", &bare).unwrap();
    signing::verify_tag(&bare, "v1.0.0", &head, &signers(&[&key])).unwrap();
    signing::verify_tag(&bare, "v1.0.0", &head, &signers(&[&other, &key])).unwrap();
    // Also verifies in the source repository itself.
    signing::verify_tag(&repo, "v1.0.0", &head, &signers(&[&key])).unwrap();
}

#[test]
fn verify_tag_refuses_unsigned_tags() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "k");
    let (repo, head) = make_repo(dir.path());
    sh(
        &repo,
        "git",
        &[
            "-c",
            "tag.gpgsign=false",
            "tag",
            "-a",
            "-m",
            "plain",
            "annotated",
        ],
    );
    sh(&repo, "git", &["-c", "tag.gpgsign=false", "tag", "light"]);
    for tag in ["annotated", "light"] {
        let bare = dir.path().join(format!("f-{tag}"));
        git::fetch_tag(&local(&repo), tag, &bare).unwrap();
        let err = signing::verify_tag(&bare, tag, &head, &signers(&[&key])).unwrap_err();
        assert_eq!(err, Refusal::TagUnsigned(tag.to_string()), "{tag}");
    }
}

#[test]
fn verify_tag_refuses_another_key_and_no_key() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "k");
    let other = keygen(dir.path(), "other");
    let (repo, head) = make_repo(dir.path());
    signed_tag(&repo, "v1.0.0", &other);
    let bare = dir.path().join("fetched");
    git::fetch_tag(&local(&repo), "v1.0.0", &bare).unwrap();
    let err = signing::verify_tag(&bare, "v1.0.0", &head, &signers(&[&key])).unwrap_err();
    assert!(
        matches!(err, Refusal::TagSignatureInvalid { .. }),
        "{err:?}"
    );
    assert_eq!(err.code(), "tag_signature_invalid");
    let err = signing::verify_tag(&bare, "v1.0.0", &head, &AllowedSigners::new(&[]).unwrap())
        .unwrap_err();
    assert!(matches!(err, Refusal::TagSignatureInvalid { .. }));
}

#[test]
fn verify_tag_refuses_a_moved_tag_and_a_missing_tag() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "k");
    let (repo, head) = make_repo(dir.path());
    write(&repo, "later.txt", "later\n");
    let (_, later) = commit(&repo, "later");
    // The tag points at the later commit but the index pins the first one.
    signed_tag(&repo, "v1.0.0", &key);
    let bare = dir.path().join("fetched");
    git::fetch_tag(&local(&repo), "v1.0.0", &bare).unwrap();
    let err = signing::verify_tag(&bare, "v1.0.0", &head, &signers(&[&key])).unwrap_err();
    assert_eq!(
        err,
        Refusal::CommitMismatch {
            expected: head.clone(),
            actual: later.clone()
        }
    );
    assert_eq!(err.code(), "commit_mismatch");
    signing::verify_tag(&bare, "v1.0.0", &later, &signers(&[&key])).unwrap();
    let err = signing::verify_tag(&bare, "v2.0.0", &later, &signers(&[&key])).unwrap_err();
    assert_eq!(err.code(), "tag_missing");
}

#[test]
fn a_tampered_tag_object_does_not_verify() {
    need_tools!();
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "k");
    let (repo, head) = make_repo(dir.path());
    signed_tag(&repo, "v1.0.0", &key);
    // Re-create the tag object with another message but the old signature block.
    let raw = sh(&repo, "git", &["cat-file", "tag", "v1.0.0"]);
    let forged = raw.replacen("release", "forged", 1);
    let path = dir.path().join("forged.txt");
    std::fs::write(&path, format!("{forged}\n")).unwrap();
    let id = sh(
        &repo,
        "git",
        &[
            "hash-object",
            "-t",
            "tag",
            "-w",
            "--literally",
            path.to_str().unwrap(),
        ],
    );
    sh(&repo, "git", &["update-ref", "refs/tags/v1.0.0", &id]);
    let err = signing::verify_tag(&repo, "v1.0.0", &head, &signers(&[&key])).unwrap_err();
    assert!(
        matches!(err, Refusal::TagSignatureInvalid { .. }),
        "{err:?}"
    );
}
