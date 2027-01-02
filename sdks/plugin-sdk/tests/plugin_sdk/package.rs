//! The package of a process plugin: building, reading and unpacking an archive.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::Write as _;
use std::path::Path;

use tempfile::TempDir;
use wrapt_plugin_sdk::manifest::Options;
use wrapt_plugin_sdk::package::{self, Packed};
use wrapt_plugin_sdk::process::PLATFORMS;
use wrapt_plugin_sdk::refusal::Refusal;

const MANIFEST: &str = include_str!("../fixtures/good/process.json");
const PLATFORM: &str = PLATFORMS[0];
/// As `wrapt-plugin-web build` writes it.
const WEB: &str = r#"{
  "sdk": "0.1.0", "entry": "entry-1a2b.js", "preload": [], "styles": ["styles-3c4d.css"],
  "modules": [{
    "id": "counters", "label": "Counters", "icon": "hash", "basePath": "/counters",
    "nav": { "placement": "top", "order": 45 }, "prefixes": ["CT"]
  }]
}"#;

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A folder with everything a package needs.
fn folder() -> TempDir {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "wrapt-plugin.json", MANIFEST);
    write(dir.path(), "bin/counters", "#!/bin/sh\n");
    write(dir.path(), "web/entry-1a2b.js", "export {};\n");
    write(dir.path(), "web/styles-3c4d.css", ".counters {}\n");
    write(dir.path(), "web/plugin-web.json", WEB);
    write(
        dir.path(),
        "migrations/20270101120000_create_counters.sql",
        "CREATE TABLE acme_counters.counter (id uuid PRIMARY KEY);\n",
    );
    write(dir.path(), "LICENSE", "Apache-2.0\n");
    write(dir.path(), "THIRD_PARTY_NOTICES.md", "None.\n");
    dir
}

fn pack(dir: &Path, out: &Path) -> Result<Packed, Vec<String>> {
    package::pack(dir, PLATFORM, out, &Options::default())
}

/// The size of the files in `dir`.
fn bytes(dir: &Path) -> u64 {
    let entries = fs::read_dir(dir).unwrap().map(|e| e.unwrap());
    entries
        .map(|e| match e.metadata().unwrap() {
            meta if meta.is_dir() => bytes(&e.path()),
            meta => meta.len(),
        })
        .sum()
}

#[test]
fn a_package_is_built_read_and_unpacked() {
    let (dir, out, into) = (folder(), TempDir::new().unwrap(), TempDir::new().unwrap());
    let packed = pack(dir.path(), out.path()).unwrap();
    assert_eq!(
        packed.path.file_name().unwrap(),
        "acme-counters-1.2.0-aarch64-apple-darwin.zip"
    );
    assert_eq!(package::sha256(&packed.path).unwrap(), packed.sha256);

    let manifest = package::read_manifest(&packed.path, &Options::default()).unwrap();
    assert_eq!(manifest.namespace(), "acme_counters");

    package::unpack(&packed.path, into.path()).unwrap();
    assert_eq!(
        package::unpacked_bytes(&packed.path).unwrap(),
        bytes(into.path())
    );
    assert_eq!(
        package::check(into.path(), &Options::default()).unwrap(),
        manifest
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |name: &str| {
            let meta = fs::metadata(into.path().join(name)).unwrap();
            meta.permissions().mode() & 0o777
        };
        assert_eq!(mode("bin/counters"), 0o755);
        assert_eq!(mode("LICENSE"), 0o644);
    }
}

#[test]
fn the_same_folder_gives_the_same_archive() {
    let (dir, a, b) = (folder(), TempDir::new().unwrap(), TempDir::new().unwrap());
    assert_eq!(
        pack(dir.path(), a.path()).unwrap().sha256,
        pack(dir.path(), b.path()).unwrap().sha256
    );
}

#[test]
fn what_is_missing_or_does_not_belong_is_named() {
    let out = TempDir::new().unwrap();
    for (remove, problem) in [
        ("LICENSE", "LICENSE is missing"),
        (
            "THIRD_PARTY_NOTICES.md",
            "THIRD_PARTY_NOTICES.md is missing",
        ),
        ("bin/counters", "bin/counters is missing"),
    ] {
        let dir = folder();
        fs::remove_file(dir.path().join(remove)).unwrap();
        assert_eq!(pack(dir.path(), out.path()).unwrap_err(), [problem]);
    }
    for (add, part) in [
        (".env", ".env is not a part of a package"),
        ("migrations/first.sql", "name it <14 digits>_<name>.sql"),
        (
            "migrations/20270101120000_again.sql",
            "another migration has the same number",
        ),
    ] {
        let dir = folder();
        write(dir.path(), add, "SELECT 1;");
        let problems = pack(dir.path(), out.path()).unwrap_err();
        assert!(problems[0].contains(part), "{problems:?}");
    }
    let unknown = package::pack(folder().path(), "windows", out.path(), &Options::default());
    assert!(unknown.unwrap_err()[0].contains("unknown platform"));
}

/// An archive made by hand, as somebody hostile would.
fn archive(entries: &[(&str, Option<&str>)]) -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("hostile.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    for (name, link) in entries {
        match link {
            Some(target) => zip.add_symlink(*name, *target, options).unwrap(),
            None => {
                zip.start_file(*name, options).unwrap();
                zip.write_all(b"x").unwrap();
            }
        }
    }
    zip.finish().unwrap();
    (dir, path)
}

#[test]
fn a_hostile_archive_writes_nothing_outside_its_folder() {
    for entries in [
        vec![("../outside", None)],
        vec![("bin/../../outside", None)],
        vec![("/outside", None)],
        vec![("bin\\outside", None)],
        vec![("bin", Some("/")), ("bin/outside", None)],
        vec![("a", None), ("A", None)],
    ] {
        let (dir, path) = archive(&entries);
        let into = dir.path().join("into");
        fs::create_dir(&into).unwrap();
        let refused = package::unpack(&path, &into).unwrap_err();
        assert!(
            matches!(refused, Refusal::PackageInvalid(_)),
            "{entries:?}: {refused}"
        );
        assert!(!dir.path().join("outside").exists(), "{entries:?}");
    }
}

#[test]
fn something_else_than_an_archive_is_refused() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("plugin.zip");
    fs::write(&path, "not an archive").unwrap();
    let read = |path| package::read_manifest(path, &Options::default()).unwrap_err();
    assert_eq!(read(&path).code(), "package_invalid");
    let (_dir, empty) = archive(&[("LICENSE", None)]);
    assert_eq!(read(&empty).code(), "manifest_missing");
}

#[test]
fn the_screens_of_a_package_are_read_without_unpacking_it() {
    let (dir, out) = (folder(), TempDir::new().unwrap());
    let web = package::read_web(&pack(dir.path(), out.path()).unwrap().path)
        .unwrap()
        .unwrap();
    assert_eq!(web.addresses(), ["counters"]);
    let served = web.served_at("/plugins/acme-counters/1.2.0/");
    assert_eq!(served.entry, "/plugins/acme-counters/1.2.0/entry-1a2b.js");
    assert_eq!(
        served.styles,
        ["/plugins/acme-counters/1.2.0/styles-3c4d.css"]
    );
    assert_eq!(served.modules, web.modules);

    fs::remove_dir_all(dir.path().join("web")).unwrap();
    let packed = pack(dir.path(), out.path()).unwrap();
    assert_eq!(package::read_web(&packed.path).unwrap(), None);
}

#[test]
fn screens_that_cannot_work_are_named() {
    let out = TempDir::new().unwrap();
    for (file, problem) in [
        (None, "web/plugin-web.json: "),
        (Some("{}".to_owned()), "web/plugin-web.json: missing field"),
        (
            Some(WEB.replace("entry-1a2b.js", "../bin/counters")),
            "\"../bin/counters\" is not a path in web/",
        ),
        (
            Some(WEB.replace("\"/counters\"", "\"counters\"")),
            "the path \"counters\" of counters does not begin with /",
        ),
        (
            Some(WEB.replace("styles-3c4d.css", "gone.css")),
            "names gone.css, which is not there",
        ),
    ] {
        let dir = folder();
        match file {
            Some(text) => write(dir.path(), "web/plugin-web.json", &text),
            None => fs::remove_file(dir.path().join("web/plugin-web.json")).unwrap(),
        }
        let problems = pack(dir.path(), out.path()).unwrap_err();
        assert!(
            problems.len() == 1 && problems[0].contains(problem),
            "{problems:?}"
        );
    }
}

/// An archive with one migration, as it comes from somewhere else than [`package::pack`].
#[cfg(feature = "sql")]
fn with_migration(name: &str, sql: &str) -> Result<(), Refusal> {
    let manifest = wrapt_plugin_sdk::manifest::parse_with(MANIFEST, &Options::default()).unwrap();
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("package.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    zip.start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(sql.as_bytes()).unwrap();
    zip.finish().unwrap();
    let archive = package::check_migrations(&path, &manifest);
    // What is on the disk afterwards gives the same answer.
    if name.starts_with("migrations/") {
        let into = TempDir::new().unwrap();
        package::unpack(&path, into.path()).unwrap();
        let folder = package::check_unpacked_migrations(into.path(), &manifest);
        assert_eq!(folder, archive);
    }
    archive
}

#[cfg(feature = "sql")]
#[test]
fn who_installs_a_package_checks_its_migrations_too() {
    let good = "CREATE TABLE acme_counters.counter (id uuid PRIMARY KEY);";
    let name = "migrations/20270101120000_create_counters.sql";
    assert_eq!(with_migration(name, good), Ok(()));
    let refused = |name: &str, sql: &str| match with_migration(name, sql) {
        Err(Refusal::PackageInvalid(why)) => why,
        other => panic!("{name}, {sql}: {other:?}"),
    };
    for end in ["COMMIT", "ROLLBACK", "END", "ABORT", "SAVEPOINT a", "BEGIN"] {
        let why = refused(
            name,
            &format!("{good} {end}; DROP TABLE acme_counters.counter;"),
        );
        assert!(why.contains("BEGIN and COMMIT is not allowed"), "{why}");
    }
    let why = refused(name, "DELETE FROM identity.person;");
    assert!(why.contains("outside the schema"), "{why}");
    let why = refused("migrations/first.sql", good);
    assert!(why.contains("14 digits"), "{why}");
    // On most Macs this is the same folder as `migrations`.
    let why = refused("Migrations/20270101120000_create_counters.sql", good);
    assert!(why.contains("Migrations/"), "{why}");
}
