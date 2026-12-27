//! Shared helpers: copy the fixture workspace into a temp dir and mutate it.
// Test helpers outside `#[test]` fns: panicking on setup failure is the point.
#![allow(dead_code, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use xtask::arch_check::{self, Report, Rules};
use xtask::conformance;
use xtask::metadata::{self, Workspace};

/// A private, mutable copy of `tests/fixtures/workspace-ok`.
pub struct Fixture {
    dir: TempDir,
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            if entry.file_name() != "target" {
                copy_dir(&entry.path(), &target);
            }
        } else {
            fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}

impl Fixture {
    pub fn new() -> Self {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workspace-ok");
        let dir = TempDir::new().expect("tempdir");
        copy_dir(&src, dir.path());
        Self { dir }
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn manifest(&self) -> PathBuf {
        self.root().join("Cargo.toml")
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root().join(rel)
    }

    pub fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).expect("read file")
    }

    pub fn write(&self, rel: &str, content: &str) {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(p, content).expect("write file");
    }

    /// Replace `from` with `to` in a file; panics when `from` is absent so a
    /// stale mutation cannot silently turn into a no-op.
    pub fn replace(&self, rel: &str, from: &str, to: &str) {
        let text = self.read(rel);
        assert!(text.contains(from), "{rel} does not contain {from:?}");
        self.write(rel, &text.replacen(from, to, 1));
    }

    /// Append a line to the `[dependencies]` (or other) section by appending text.
    pub fn append(&self, rel: &str, text: &str) {
        let mut content = self.read(rel);
        content.push_str(text);
        self.write(rel, &content);
    }

    pub fn remove_dir(&self, rel: &str) {
        fs::remove_dir_all(self.path(rel)).expect("remove dir");
    }

    pub fn remove_file(&self, rel: &str) {
        fs::remove_file(self.path(rel)).expect("remove file");
    }

    pub fn add_member(&self, dir: &str) {
        self.replace(
            "Cargo.toml",
            "members = [\n",
            &format!("members = [\n    \"{dir}\",\n"),
        );
    }

    pub fn remove_member(&self, dir: &str) {
        self.replace("Cargo.toml", &format!("    \"{dir}\",\n"), "");
    }

    /// Create a minimal crate at `dir` (relative to the fixture root).
    pub fn add_crate(&self, dir: &str, name: &str, extra_toml: &str) {
        self.write(
            &format!("{dir}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\n{extra_toml}\n[lints]\nworkspace = true\n"
            ),
        );
        self.write(&format!("{dir}/src/lib.rs"), &format!("//! Stub {name}.\n"));
    }

    pub fn load(&self) -> Workspace {
        metadata::load(Some(&self.manifest())).expect("load fixture workspace")
    }

    pub fn arch(&self) -> Report {
        arch_check::check(&self.load(), &Rules::default())
    }

    pub fn conformance(&self) -> conformance::Report {
        conformance::check(&self.load())
    }
}
