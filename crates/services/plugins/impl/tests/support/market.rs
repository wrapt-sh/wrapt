//! Local git fixtures for the marketplace tests: a marketplace repository (an index, optionally
//! signed with `ssh-keygen -Y sign`) and a plugin repository (releases with a manifest, optional
//! subdirectory, tagged or tagless, signed, lightweight or unsigned tags). No network; keys are
//! made with `ssh-keygen -t ed25519`; fictional data only. Install tests reuse this module.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tempfile::TempDir;
use wrapt_plugin_sdk::git;
use wrapt_plugin_sdk::marketplace::{FILE_NAME, INDEX_NAMESPACE, SIGNATURE_FILE_NAME};

/// Runs a program in `dir` with a fixed git identity; panics with its stderr when it fails.
pub fn sh(dir: &Path, program: &str, args: &[&str]) -> String {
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

/// An ed25519 signing key.
#[derive(Debug, Clone)]
pub struct Signer {
    pub private: PathBuf,
    /// The public key line, as an index lists it.
    pub public: String,
    pub fingerprint: String,
}

pub fn keygen(dir: &Path, name: &str) -> Signer {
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
    let public = std::fs::read_to_string(dir.join(format!("{name}.pub")))
        .unwrap()
        .trim()
        .to_string();
    let fingerprint = wrapt_plugin_sdk::signing::fingerprint(&public).unwrap();
    Signer {
        private: dir.join(name),
        public,
        fingerprint,
    }
}

fn write(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn commit_all(repo: &Path, msg: &str) -> String {
    sh(repo, "git", &["add", "-A"]);
    sh(
        repo,
        "git",
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            msg,
        ],
    );
    sh(repo, "git", &["rev-parse", "HEAD"])
}

/// How a release is tagged.
#[derive(Debug, Clone)]
pub enum Tag {
    /// No tag (a monorepo entry pinned by commit).
    None,
    /// An annotated tag signed with the fixture's `key`.
    Signed,
    /// An annotated tag signed with the fixture's `other_key`.
    SignedByOther,
    /// An annotated tag without a signature.
    Unsigned,
    /// A lightweight tag.
    Lightweight,
}

/// One release of a plugin.
#[derive(Debug, Clone)]
pub struct Release {
    pub id: String,
    pub version: String,
    /// `skin`, `skill-pack`, `template-pack`, `harness`, `module`, ...
    pub kind: String,
    /// `content`, `native` or `service`.
    pub tier: String,
    /// The plugin's directory in the repository; empty for the root.
    pub subdir: String,
    pub tag: Tag,
    /// `id -> range` of the manifest's `dependencies.requires`.
    pub requires: Vec<(String, String)>,
    /// The manifest's `permissions` block, merged as is.
    pub permissions: Option<Value>,
    /// `compat.workplace` of the manifest and the index entry.
    pub compat: String,
    pub removable: bool,
    /// `plugin.core` of the manifest (a marketplace plugin must not set it).
    pub core: bool,
    /// `plugin.foundation` of the manifest (only a first-party plugin may set it).
    pub foundation: bool,
    /// Extra files `(path relative to the plugin directory, text)`.
    pub files: Vec<(String, String)>,
    pub yanked: bool,
    pub prefixes: Vec<String>,
    /// The plugin repository's directory name in the fixture (`plugin-repo` by default); a
    /// second plugin with the same version needs its own, as tags are per repository.
    pub repo: String,
    /// The manifest's `service` block (a service-tier plugin, PL8).
    pub service: Option<Value>,
    /// Replaces the content block of a content plugin.
    pub content: Option<Value>,
    /// The `harness` block.
    pub harness: Option<Value>,
    /// A manifest used as is instead of the generated one (its `plugin.version` must equal
    /// `version`).
    pub raw_manifest: Option<Value>,
}

impl Release {
    /// A content skin with no dependencies, tagged and signed.
    pub fn content(id: &str, version: &str) -> Self {
        Self {
            id: id.into(),
            version: version.into(),
            kind: "skin".into(),
            tier: "content".into(),
            subdir: String::new(),
            tag: Tag::Signed,
            requires: Vec::new(),
            permissions: None,
            compat: ">=1.0, <2".into(),
            removable: true,
            core: false,
            foundation: false,
            files: vec![("skins/theme.css".into(), "--accent: #3366ff;\n".into())],
            yanked: false,
            prefixes: Vec::new(),
            repo: "plugin-repo".into(),
            service: None,
            content: None,
            harness: None,
            raw_manifest: None,
        }
    }
    /// A service-tier plugin (kind `connector`) whose `service` block names `endpoint`.
    pub fn service(id: &str, version: &str, endpoint: &str) -> Self {
        let mut r = Self::content(id, version);
        r.kind = "connector".into();
        r.tier = "service".into();
        r.files = Vec::new();
        r.service = Some(json!({
            "endpoint": endpoint,
            "health": "/healthz",
            "mcp": "/mcp",
            "webhooks": "/webhooks",
        }));
        r
    }
    pub fn service_block(mut self, s: Value) -> Self {
        self.service = Some(s);
        self
    }
    /// The release a plugin directory on disk would make: its manifest as is and every other
    /// file as text (the directory must hold text files only).
    pub fn from_dir(dir: &Path) -> Self {
        fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
            let mut entries: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(Result::unwrap)
                .collect();
            entries.sort_by_key(std::fs::DirEntry::file_name);
            for e in entries {
                let path = e.path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else {
                    let rel = path
                        .strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    out.push((rel, std::fs::read_to_string(&path).unwrap()));
                }
            }
        }
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("wrapt-plugin.json")).unwrap())
                .unwrap();
        let mut files = Vec::new();
        walk(dir, dir, &mut files);
        files.retain(|(p, _)| p != "wrapt-plugin.json");
        let plugin = &raw["plugin"];
        let mut r = Self::content(
            plugin["id"].as_str().unwrap(),
            plugin["version"].as_str().unwrap(),
        );
        r.kind = plugin["kind"].as_str().unwrap().into();
        r.compat = raw["compat"]["wrapt"].as_str().unwrap().into();
        r.files = files;
        r.raw_manifest = Some(raw);
        r
    }
    pub fn raw_manifest(mut self, m: Value) -> Self {
        self.raw_manifest = Some(m);
        self
    }
    pub fn content_block(mut self, c: Value) -> Self {
        self.content = Some(c);
        self
    }
    pub fn harness_block(mut self, h: Value) -> Self {
        self.harness = Some(h);
        self
    }
    pub fn repo(mut self, name: &str) -> Self {
        self.repo = name.into();
        self
    }
    pub fn subdir(mut self, s: &str) -> Self {
        self.subdir = s.into();
        self
    }
    pub fn tag(mut self, t: Tag) -> Self {
        self.tag = t;
        self
    }
    pub fn tier(mut self, t: &str) -> Self {
        self.tier = t.into();
        self
    }
    pub fn kind(mut self, k: &str) -> Self {
        self.kind = k.into();
        self
    }
    pub fn requires(mut self, id: &str, range: &str) -> Self {
        self.requires.push((id.into(), range.into()));
        self
    }
    pub fn permissions(mut self, p: Value) -> Self {
        self.permissions = Some(p);
        self
    }
    pub fn compat(mut self, c: &str) -> Self {
        self.compat = c.into();
        self
    }
    pub fn file(mut self, path: &str, text: &str) -> Self {
        self.files.push((path.into(), text.into()));
        self
    }
    pub fn prefixes(mut self, p: &[&str]) -> Self {
        self.prefixes = p.iter().map(|s| (*s).to_owned()).collect();
        self
    }
    pub fn core(mut self) -> Self {
        self.core = true;
        self
    }
    pub fn foundation(mut self) -> Self {
        self.foundation = true;
        self
    }
    pub fn yanked(mut self) -> Self {
        self.yanked = true;
        self
    }

    /// The manifest text of this release.
    pub fn manifest(&self) -> Value {
        if let Some(raw) = &self.raw_manifest {
            return raw.clone();
        }
        let mut m = json!({
            "plugin": {
                "id": self.id,
                "name": format!("Plugin {}", self.id),
                "version": self.version,
                "kind": self.kind,
                "tier": self.tier,
                "license": "Apache-2.0",
                "repository": "https://git.example/wrapt-plugins/fixture",
                "authors": ["Example Maintainers"],
                "description": "A fictional plugin.",
                "removable": self.removable,
            },
            "compat": {"wrapt": self.compat, "plugin_api": "1"},
        });
        if self.core {
            m["plugin"]["core"] = json!(true);
        }
        if self.foundation {
            m["plugin"]["foundation"] = json!(true);
        }
        if !self.requires.is_empty() {
            let reqs: serde_json::Map<String, Value> = self
                .requires
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            m["dependencies"] = json!({"requires": reqs});
        }
        if let Some(p) = &self.permissions {
            m["permissions"] = p.clone();
        }
        if self.tier == "content" {
            m["content"] = json!({"skills": [], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": [], "tokens": ["skins/*.css"]});
            if let Some(c) = &self.content {
                m["content"] = c.clone();
            }
            if let Some(h) = &self.harness {
                m["harness"] = h.clone();
            }
        }
        if let Some(s) = &self.service {
            m["service"] = s.clone();
        }
        if self.tier == "native" {
            m["native"] = json!({"key_prefixes": self.prefixes});
        }
        m
    }
}

/// What a release produced: the pins an index entry needs.
#[derive(Debug, Clone)]
pub struct Released {
    pub release: Release,
    pub commit: String,
    pub sha256: String,
    pub tag: Option<String>,
}

/// How the index is written.
#[derive(Debug, Clone)]
pub struct IndexOpts {
    pub id: String,
    pub name: String,
    /// The keys the index lists (the proposal the admin approves).
    pub listed_keys: Vec<String>,
    /// Sign the index with this key (`ssh-keygen -Y sign`).
    pub sign_with: Option<Signer>,
    /// Change the index after signing, so the signature no longer matches.
    pub tamper_after_signing: bool,
    /// The directory of the index in the marketplace repository.
    pub subdir: String,
    /// The number of a signed index; `None` takes the next one.
    pub serial: Option<u64>,
    /// Fields that go into the top of the index, over those that are there.
    pub top: serde_json::Map<String, Value>,
}

impl IndexOpts {
    pub fn unsigned(id: &str) -> Self {
        Self {
            id: id.into(),
            name: format!("Marketplace {id}"),
            listed_keys: Vec::new(),
            sign_with: None,
            tamper_after_signing: false,
            subdir: String::new(),
            serial: None,
            top: serde_json::Map::new(),
        }
    }
    pub fn signed(id: &str, key: &Signer) -> Self {
        Self {
            listed_keys: vec![key.public.clone()],
            sign_with: Some(key.clone()),
            ..Self::unsigned(id)
        }
    }
    /// The same with this number.
    pub fn serial(&self, number: u64) -> Self {
        Self {
            serial: Some(number),
            ..self.clone()
        }
    }
    /// The same with this field at the top of the index.
    pub fn top(&self, field: &str, value: Value) -> Self {
        let mut opts = self.clone();
        opts.top.insert(field.to_owned(), value);
        opts
    }
}

/// A marketplace repository and a plugin repository in a temp directory, and two keys.
pub struct Fixture {
    pub dir: TempDir,
    pub plugin_repo: PathBuf,
    pub market_repo: PathBuf,
    /// The marketplace's signing key.
    pub key: Signer,
    /// A key nobody approved.
    pub other_key: Signer,
    /// The highest number of an index so far.
    serial: AtomicU64,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("keys");
        std::fs::create_dir_all(&keys).unwrap();
        let key = keygen(&keys, "market");
        let other_key = keygen(&keys, "other");
        let plugin_repo = dir.path().join("plugin-repo");
        let market_repo = dir.path().join("market-repo");
        for repo in [&plugin_repo, &market_repo] {
            std::fs::create_dir_all(repo).unwrap();
            sh(repo, "git", &["init", "-q", "-b", "main"]);
        }
        Self {
            dir,
            plugin_repo,
            market_repo,
            key,
            other_key,
            serial: AtomicU64::new(0),
        }
    }

    /// The marketplace repository as a source URL (a local path).
    pub fn market_url(&self) -> String {
        self.market_repo.to_str().unwrap().to_owned()
    }

    /// The default plugin repository as a source URL (a local path).
    pub fn plugin_url(&self) -> String {
        self.plugin_repo.to_str().unwrap().to_owned()
    }

    /// The directory of the plugin repository `name` (created on its first release).
    pub fn repo_path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The URL of the plugin repository `name`.
    pub fn repo_url(&self, name: &str) -> String {
        self.repo_path(name).to_str().unwrap().to_owned()
    }

    /// Commits a release to the plugin repository and tags it as asked.
    pub fn release(&self, r: Release) -> Released {
        let repo = self.repo_path(&r.repo);
        if !repo.join(".git").exists() {
            std::fs::create_dir_all(&repo).unwrap();
            sh(&repo, "git", &["init", "-q", "-b", "main"]);
        }
        let root = if r.subdir.is_empty() {
            repo.clone()
        } else {
            repo.join(&r.subdir)
        };
        let manifest = serde_json::to_string_pretty(&r.manifest()).unwrap();
        write(&root, "wrapt-plugin.json", &manifest);
        for (path, text) in &r.files {
            write(&root, path, text);
        }
        let commit = commit_all(&repo, &format!("{} {}", r.id, r.version));
        let tag_name = format!("v{}", r.version);
        let signing = |key: &Signer| {
            vec![
                "-c".to_owned(),
                "gpg.format=ssh".to_owned(),
                "-c".to_owned(),
                format!("user.signingkey={}", key.private.display()),
            ]
        };
        let tagged = match &r.tag {
            Tag::None => None,
            Tag::Signed | Tag::SignedByOther => {
                let key = if matches!(r.tag, Tag::Signed) {
                    &self.key
                } else {
                    &self.other_key
                };
                let mut args = signing(key);
                args.extend(["tag", "-s", "-m", "release", tag_name.as_str()].map(String::from));
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                sh(&repo, "git", &refs);
                Some(tag_name)
            }
            Tag::Unsigned => {
                sh(
                    &repo,
                    "git",
                    &[
                        "-c",
                        "tag.gpgsign=false",
                        "tag",
                        "-a",
                        "-m",
                        "release",
                        &tag_name,
                    ],
                );
                Some(tag_name)
            }
            Tag::Lightweight => {
                sh(&repo, "git", &["tag", &tag_name]);
                Some(tag_name)
            }
        };
        let sha256 = git::archive_hash(&repo, &commit, &r.subdir).unwrap();
        Released {
            release: r,
            commit,
            sha256,
            tag: tagged,
        }
    }

    /// Commits a change to the plugin repository `repo` and moves the signed tag `tag` onto it
    /// (signed with the marketplace key); returns the new commit.
    pub fn move_signed_tag(&self, repo: &str, tag: &str) -> String {
        let dir = self.repo_path(repo);
        write(&dir, "moved.txt", "the tag moved\n");
        let commit = commit_all(&dir, "move");
        let key = format!("user.signingkey={}", self.key.private.display());
        sh(
            &dir,
            "git",
            &[
                "-c",
                "gpg.format=ssh",
                "-c",
                &key,
                "tag",
                "-f",
                "-s",
                "-m",
                "moved",
                tag,
            ],
        );
        commit
    }

    /// The index entry of released versions of one plugin (all of the same id).
    pub fn entry(&self, versions: &[&Released]) -> Value {
        let first = &versions[0].release;
        let vs: Vec<Value> = versions
            .iter()
            .map(|v| {
                let mut e = json!({
                    "version": v.release.version,
                    "commit": v.commit,
                    "sha256": v.sha256,
                    "compat": {"wrapt": v.release.compat, "plugin_api": "1"},
                });
                if let Some(tag) = &v.tag {
                    e["tag"] = json!(tag);
                }
                if v.release.yanked {
                    e["yanked"] = json!(true);
                }
                e
            })
            .collect();
        json!({
            "id": first.id,
            "repository": self.repo_url(&first.repo),
            "subdir": first.subdir,
            "kind": first.kind,
            "tier": first.tier,
            "license": "Apache-2.0",
            "prefixes": first.prefixes,
            "versions": vs,
        })
    }

    /// Writes (and signs) the index in the marketplace repository and commits it; returns the
    /// commit. `plugins` are index entries from [`Fixture::entry`].
    pub fn publish(&self, opts: &IndexOpts, plugins: Vec<Value>) -> String {
        let mut index = json!({
            "marketplace": {
                "id": opts.id,
                "name": opts.name,
                "keys": opts.listed_keys,
            },
            "plugins": plugins,
        });
        if opts.sign_with.is_some() || opts.serial.is_some() {
            let next = self.serial.load(Ordering::SeqCst) + 1;
            let serial = opts.serial.unwrap_or(next);
            self.serial.fetch_max(serial, Ordering::SeqCst);
            index["serial"] = json!(serial);
        }
        for (field, value) in &opts.top {
            index[field] = value.clone();
        }
        let text = serde_json::to_string_pretty(&index).unwrap() + "\n";
        let dir = if opts.subdir.is_empty() {
            self.market_repo.clone()
        } else {
            self.market_repo.join(&opts.subdir)
        };
        write(&dir, FILE_NAME, &text);
        let sig_path = dir.join(SIGNATURE_FILE_NAME);
        let _ = std::fs::remove_file(&sig_path);
        if let Some(key) = &opts.sign_with {
            sh(
                &dir,
                "ssh-keygen",
                &[
                    "-Y",
                    "sign",
                    "-f",
                    key.private.to_str().unwrap(),
                    "-n",
                    INDEX_NAMESPACE,
                    FILE_NAME,
                ],
            );
            assert!(sig_path.exists(), "ssh-keygen wrote the signature");
        }
        if opts.tamper_after_signing {
            write(&dir, FILE_NAME, &(text + "\n"));
        }
        commit_all(&self.market_repo, "index")
    }

    /// Shows the marketplace repository as it was at `commit`, which [`Fixture::publish`] returned:
    /// what somebody who holds the account can do.
    pub fn show(&self, commit: &str) {
        sh(&self.market_repo, "git", &["reset", "-q", "--hard", commit]);
    }

    /// The SHA-256 of the index file that is published now.
    pub fn index_sha256(&self) -> String {
        wrapt_plugin_sdk::package::sha256(&self.market_repo.join(FILE_NAME)).unwrap()
    }
}
