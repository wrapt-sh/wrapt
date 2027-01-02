//! The packages of a plugin and the marketplace on disk that offers them. What is special about the
//! plugin is in `plugin.rs`, so that the tests of another plugin can use this file.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;
use wrapt_plugin_sdk::manifest::Options;
use wrapt_plugin_sdk::package;

use crate::market::{Fixture, IndexOpts};
use crate::plugin;

pub(crate) const MARKET: &str = "example-market";

/// The marketplace with the versions of the plugin.
pub(crate) struct Packages {
    pub market: Fixture,
    pub packages: TempDir,
    pub(crate) entries: Vec<Value>,
    /// The other plugins of the marketplace.
    pub(crate) beside: Vec<Value>,
    /// The plugin's id in the marketplace.
    pub(crate) id: &'static str,
    /// The prefixes that the index gives the plugin.
    pub(crate) prefixes: Vec<&'static str>,
}

/// What a version of the plugin looks like. The package in the repository is the first one.
pub(crate) struct Version<'a> {
    pub number: &'a str,
    /// The oldest version that runs on this version's tables.
    pub oldest: &'a str,
    /// One more migration.
    pub migration: Option<&'a str>,
    /// One that the pack command would refuse: it is put into the finished archive.
    pub smuggled: Option<&'a str>,
    /// A program of its own instead of the real one, as a shell script.
    pub script: Option<&'a str>,
    /// How many files it has beside the program. Many take a while to unpack.
    pub files: usize,
    /// Changes the manifest.
    pub manifest: fn(&mut Value),
}

impl Default for Version<'_> {
    fn default() -> Self {
        Self {
            number: plugin::VERSION,
            oldest: plugin::VERSION,
            migration: None,
            smuggled: None,
            script: None,
            files: 0,
            manifest: |_| {},
        }
    }
}

/// An empty folder for the plugins, and its path as seen from the folder the test runs in: the
/// configured default is a relative path too.
pub(crate) fn store() -> (TempDir, PathBuf) {
    let root = Path::new(plugin::SCRATCH);
    std::fs::create_dir_all(root).unwrap();
    let store = tempfile::tempdir_in(root).unwrap();
    let here = std::env::current_dir().unwrap();
    let both = here.components().zip(store.path().components());
    let shared = both.take_while(|(a, b)| a == b).count();
    let mut path: PathBuf = here.components().skip(shared).map(|_| "..").collect();
    path.extend(store.path().components().skip(shared));
    (store, path)
}

/// Adds a file to a finished archive and gives its new hash.
fn smuggle(archive: &Path, name: &str, text: &str) -> String {
    use std::io::Write as _;
    let new = archive.with_extension("new");
    let mut from = zip::ZipArchive::new(std::fs::File::open(archive).unwrap()).unwrap();
    let mut to = zip::ZipWriter::new(std::fs::File::create(&new).unwrap());
    for index in 0..from.len() {
        to.raw_copy_file(from.by_index(index).unwrap()).unwrap();
    }
    to.start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
    to.write_all(text.as_bytes()).unwrap();
    to.finish().unwrap();
    std::fs::rename(new, archive).unwrap();
    package::sha256(archive).unwrap()
}

fn copy_folder(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_folder(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// The name of a migration that comes `hours` after the baseline.
fn later(hours: u64, name: &str) -> String {
    let baseline: u64 = plugin::BASELINE[..14].parse().unwrap();
    format!("migrations/{}_{name}.sql", baseline + hours * 10_000)
}

impl Packages {
    /// A marketplace without plugins.
    pub(crate) fn new() -> Self {
        Self {
            market: Fixture::new(),
            packages: tempfile::tempdir().unwrap(),
            entries: Vec::new(),
            beside: Vec::new(),
            id: plugin::ID,
            prefixes: plugin::PREFIXES.to_vec(),
        }
    }

    /// The folder of a version, before it is packed.
    pub(crate) fn folder(&self, version: &Version<'_>) -> PathBuf {
        let dir = self
            .packages
            .path()
            .join(format!("source-{}", version.number));
        let _ = std::fs::remove_dir_all(&dir);
        copy_folder(Path::new(plugin::PACKAGE), &dir);
        let path = dir.join("wrapt-plugin.json");
        let mut manifest: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        manifest["plugin"]["version"] = json!(version.number);
        manifest["database"]["oldest_program"] = json!(version.oldest);
        (version.manifest)(&mut manifest);
        std::fs::write(&path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
        // Another plugin has its tables in a place of its own.
        let id = manifest["plugin"]["id"].as_str().unwrap();
        if id != plugin::ID {
            let baseline = dir.join("migrations").join(plugin::BASELINE);
            let sql = std::fs::read_to_string(&baseline).unwrap();
            let (here, there) = (format!("{}.", plugin::ID), format!("{id}."));
            std::fs::write(baseline, sql.replace(&here, &there)).unwrap();
        }
        if let Some(sql) = version.migration {
            std::fs::write(dir.join(later(1, "more")), sql).unwrap();
        }
        // Its screens, as `wrapt-plugin-web build` writes them.
        let entry = format!("entry-{}.js", version.number);
        let web = json!({
            "sdk": "0.1.0",
            "entry": entry,
            "preload": [],
            "styles": [],
            "modules": plugin::screens(),
        });
        std::fs::create_dir_all(dir.join("web")).unwrap();
        std::fs::write(dir.join("web").join(entry), "export default {};\n").unwrap();
        std::fs::write(dir.join("web/plugin-web.json"), web.to_string()).unwrap();
        // The program itself is large. The packages of the tests hold a script that becomes it.
        let real = format!("exec '{}'", plugin::EXECUTABLE);
        let script = version.script.unwrap_or(&real);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(
            dir.join("bin").join(plugin::PROGRAM),
            format!("#!/bin/sh\n{script}\n"),
        )
        .unwrap();
        for n in 0..version.files {
            std::fs::write(dir.join(format!("bin/more-{n}")), n.to_string()).unwrap();
        }
        dir
    }

    /// Packs a version and gives its entry for the index.
    pub(crate) fn pack(&self, version: &Version<'_>) -> Value {
        let here = wrapt_plugin_sdk::process::platform().expect("a platform with packages");
        self.pack_for(version, here)
    }

    /// As [`pack`](Self::pack), for computers of another kind.
    pub(crate) fn pack_for(&self, version: &Version<'_>, platform: &str) -> Value {
        let options = Options {
            first_party: plugin::FIRST_PARTY || self.id != plugin::ID,
        };
        let packed = package::pack(
            &self.folder(version),
            platform,
            self.packages.path(),
            &options,
        )
        .unwrap();
        let manifest = package::read_manifest(&packed.path, &options).unwrap();
        let sha256 = version.smuggled.map_or(packed.sha256, |sql| {
            smuggle(&packed.path, &later(2, "other"), sql)
        });
        json!({
            "version": version.number,
            "commit": "0123456789abcdef0123456789abcdef01234567",
            "compat": {
                "wrapt": manifest.compat.wrapt.to_string(),
                "plugin_api": "1",
            },
            "archives": [{
                "platform": platform,
                "url": format!("file://{}", packed.path.display()),
                "sha256": sha256,
            }],
        })
    }

    pub(crate) fn publish_index(&self, options: &IndexOpts) {
        let mut plugins = self.beside.clone();
        plugins.push(self.entry(self.id, &self.prefixes, &self.entries));
        self.market.publish(options, plugins);
    }

    /// What the index says about a plugin.
    pub(crate) fn entry(&self, id: &str, prefixes: &[&str], versions: &[Value]) -> Value {
        json!({
            "id": id,
            "repository": self.market.plugin_url(),
            "kind": "module",
            "tier": "process",
            "license": "Apache-2.0",
            "prefixes": prefixes,
            "versions": versions,
        })
    }

    /// Adds another plugin to the index; the next index shows it.
    pub(crate) fn publish_beside(&mut self, id: &str, prefixes: &[&str], version: &Version<'_>) {
        let entry = self.pack(version);
        self.beside.push(self.entry(id, prefixes, &[entry]));
    }
}
