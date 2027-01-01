//! The package of a process plugin: one archive per platform and version.
//!
//! ```text
//! wrapt-plugin.json         the manifest
//! bin/<program>             the program
//! web/                      the built screens, with plugin-web.json (optional)
//! migrations/               <14 digits>_<name>.sql, the plugin's own schema
//! LICENSE
//! THIRD_PARTY_NOTICES.md
//! ```
//!
//! The archive is a zip file: its manifest can be read without unpacking anything.
//! [`pack`] builds one from a folder and [`unpack`] writes one to disk. Nothing in an archive
//! decides about file modes or links: files in `bin/` can be run, the others cannot, and
//! anything that is not a plain file or folder is refused.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Write as _};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::manifest::{self, FILE_NAME, Manifest, Options};
use crate::process::PLATFORMS;
use crate::refusal::Refusal;
use crate::web::{self, WebFile};

/// The largest archive accepted.
pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// The most bytes an archive may unpack to.
pub const MAX_UNPACKED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// The most files in an archive.
pub const MAX_FILES: usize = 20_000;
/// The most that is read of the manifest, and of the description of the screens.
const MAX_TEXT_BYTES: u64 = 1024 * 1024;
/// The most that is read of one migration.
const MAX_MIGRATION_BYTES: u64 = 16 * 1024 * 1024;
/// The files every package has besides the manifest and the program.
const REQUIRED: [&str; 2] = ["LICENSE", "THIRD_PARTY_NOTICES.md"];

/// An archive that [`pack`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    /// The archive.
    pub path: PathBuf,
    /// Its SHA-256, for the marketplace index.
    pub sha256: String,
    /// The platform it is for.
    pub platform: String,
}

/// The name of an archive: `<id>-<version>-<platform>.zip`.
#[must_use]
pub fn archive_name(manifest: &Manifest, platform: &str) -> String {
    format!(
        "{}-{}-{platform}.zip",
        manifest.plugin.id, manifest.plugin.version
    )
}

fn invalid(message: impl std::fmt::Display) -> Refusal {
    Refusal::PackageInvalid(message.to_string())
}

/// The SHA-256 of a file, in hex.
///
/// # Errors
/// The I/O error.
pub fn sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn open(archive: &Path) -> Result<ZipArchive<io::BufReader<File>>, Refusal> {
    let file = File::open(archive).map_err(invalid)?;
    let zip = ZipArchive::new(io::BufReader::new(file)).map_err(invalid)?;
    if zip.len() > MAX_FILES {
        return Err(invalid(format!("more than {MAX_FILES} files")));
    }
    Ok(zip)
}

/// Reads the manifest from an archive without unpacking it.
///
/// # Errors
/// [`Refusal::PackageInvalid`] for something that is not an archive,
/// [`Refusal::ManifestMissing`] and [`Refusal::ManifestInvalid`].
pub fn read_manifest(archive: &Path, options: &Options) -> Result<Manifest, Refusal> {
    let text = read_text(archive, FILE_NAME)?.ok_or(Refusal::ManifestMissing)?;
    manifest::parse_with(&text, options).map_err(|e| Refusal::from_manifest_error(&e))
}

/// Reads what an archive says about its screens without unpacking it; `None` when it has none.
///
/// # Errors
/// [`Refusal::PackageInvalid`] for something that is not an archive, or whose description of the
/// screens cannot be used.
pub fn read_web(archive: &Path) -> Result<Option<WebFile>, Refusal> {
    read_text(archive, web::FILE)?
        .map(|text| WebFile::parse(&text).map_err(invalid))
        .transpose()
}

/// A small text file of an archive.
fn read_text(archive: &Path, name: &str) -> Result<Option<String>, Refusal> {
    let mut zip = open(archive)?;
    let entry = match zip.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(invalid(e)),
    };
    let mut text = String::new();
    entry
        .take(MAX_TEXT_BYTES)
        .read_to_string(&mut text)
        .map_err(invalid)?;
    Ok(Some(text))
}

/// A path of an archive: plain segments below the root.
pub(crate) fn safe_path(name: &str) -> Option<PathBuf> {
    let name = name.strip_suffix('/').unwrap_or(name);
    let plain = !name.is_empty()
        && !name.contains(['\\', '\0', ':'])
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    plain.then(|| name.split('/').collect())
}

/// Unpacks an archive into `into`, an empty folder.
///
/// # Errors
/// [`Refusal::PackageInvalid`] for a path that leaves the folder, a link, a file twice or an
/// archive that unpacks to more than [`MAX_UNPACKED_BYTES`]; [`Refusal::FetchFailed`] when the
/// disk refuses.
pub fn unpack(archive: &Path, into: &Path) -> Result<(), Refusal> {
    let disk = |e: io::Error| Refusal::FetchFailed(format!("cannot unpack the package: {e}"));
    let mut zip = open(archive)?;
    let mut seen = BTreeSet::new();
    let mut left = MAX_UNPACKED_BYTES;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(invalid)?;
        let name = entry.name().map_err(invalid)?.into_owned();
        let path = safe_path(&name).ok_or_else(|| invalid(format!("unsafe path {name:?}")))?;
        if entry.is_symlink() || !(entry.is_file() || entry.is_dir()) {
            return Err(invalid(format!("{name:?} is not a plain file")));
        }
        let target = into.join(&path);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(disk)?;
            continue;
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(invalid(format!("{name:?} is in the package twice")));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(disk)?;
        }
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(disk)?;
        let copied = io::copy(&mut (&mut entry).take(left + 1), &mut file).map_err(invalid)?;
        left = left
            .checked_sub(copied)
            .ok_or_else(|| invalid("the package unpacks to too many bytes"))?;
        make_mode(&target, path.starts_with("bin")).map_err(disk)?;
    }
    Ok(())
}

/// How many bytes the files of an archive have once they are unpacked, as the archive says.
///
/// # Errors
/// [`Refusal::PackageInvalid`] for something that is no archive.
pub fn unpacked_bytes(archive: &Path) -> Result<u64, Refusal> {
    let mut zip = open(archive)?;
    (0..zip.len()).try_fold(0_u64, |sum, index| {
        let entry = zip.by_index_raw(index).map_err(invalid)?;
        Ok(sum.saturating_add(entry.size()))
    })
}

#[cfg(unix)]
fn make_mode(path: &Path, program: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(if program { 0o755 } else { 0o644 }),
    )
}

#[cfg(not(unix))]
fn make_mode(_path: &Path, _program: bool) -> io::Result<()> {
    Ok(())
}

/// Whether `name` is a migration's file name: `<14 digits>_<name>.sql`.
fn migration_name(name: &str) -> bool {
    name.strip_suffix(".sql")
        .and_then(|stem| stem.split_once('_'))
        .is_some_and(|(version, rest)| {
            version.len() == 14
                && version.bytes().all(|b| b.is_ascii_digit())
                && !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// The migrations of a package folder, in the order they run.
///
/// # Errors
/// The I/O error of a folder that exists and cannot be read.
pub fn migrations(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let folder = dir.join("migrations");
    if !folder.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = fs::read_dir(folder)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    files.sort();
    Ok(files)
}

/// The name of a migration's file, and its text or why it has none.
type Migration = (String, io::Result<String>);

/// The text of a migration; one that is too long is refused and never cut.
fn migration_text(from: impl Read) -> io::Result<String> {
    let mut text = String::new();
    from.take(MAX_MIGRATION_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_MIGRATION_BYTES {
        return Err(io::Error::other(format!(
            "it has more than {MAX_MIGRATION_BYTES} bytes"
        )));
    }
    Ok(text)
}

/// The migrations in the folder of a package.
fn migrations_of_folder(dir: &Path) -> io::Result<Vec<Migration>> {
    let read = |path: PathBuf| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let text = File::open(&path).and_then(migration_text);
        (name.into_owned(), text)
    };
    Ok(migrations(dir)?.into_iter().map(read).collect())
}

/// The problems of a package's migrations: their names, their numbers and what they do. The author
/// hears of them when the package is built, and the server asks again before it runs one.
fn migration_problems(manifest: &Manifest, files: Vec<Migration>) -> Vec<String> {
    let mut problems = Vec::new();
    let mut versions = BTreeSet::new();
    for (name, text) in files {
        if !migration_name(&name) {
            problems.push(format!(
                "migrations/{name}: name it <14 digits>_<name>.sql, for example \
                 20270101120000_create_counters.sql"
            ));
            continue;
        }
        if !versions.insert(name[..14].to_owned()) {
            problems.push(format!(
                "migrations/{name}: another migration has the same number"
            ));
        }
        match text {
            Err(e) => problems.push(format!("migrations/{name}: {e}")),
            #[cfg(feature = "sql")]
            Ok(sql) => problems.extend(
                crate::sql::check_migration(&manifest.namespace(), &sql)
                    .into_iter()
                    .map(|problem| format!("migrations/{name}: {problem}")),
            ),
            #[cfg(not(feature = "sql"))]
            Ok(_) => {
                let _ = manifest;
            }
        }
    }
    problems
}

#[cfg(feature = "sql")]
fn no_problems(problems: &[String]) -> Result<(), Refusal> {
    if problems.is_empty() {
        Ok(())
    } else {
        Err(invalid(problems.join("; ")))
    }
}

/// Checks the migrations in an archive without unpacking it, as [`check`] does for a folder. An
/// archive need not come from [`pack`], so who installs it asks here.
///
/// # Errors
/// [`Refusal::PackageInvalid`] with every problem.
#[cfg(feature = "sql")]
pub fn check_migrations(archive: &Path, manifest: &Manifest) -> Result<(), Refusal> {
    let mut zip = open(archive)?;
    let mut files = Vec::new();
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(invalid)?;
        let name = entry.name().map_err(invalid)?.into_owned();
        let Some((folder, file)) = name.split_once('/') else {
            continue;
        };
        if !folder.eq_ignore_ascii_case("migrations") || file.is_empty() {
            continue;
        }
        if folder != "migrations" {
            return Err(invalid(format!("{name}: name the folder migrations")));
        }
        files.push((file.to_owned(), migration_text(entry)));
    }
    no_problems(&migration_problems(manifest, files))
}

/// Checks the migrations of an unpacked archive: what is on the disk is what runs, also where the
/// disk takes two names for the same one.
///
/// # Errors
/// [`Refusal::PackageInvalid`] with every problem.
#[cfg(feature = "sql")]
pub fn check_unpacked_migrations(dir: &Path, manifest: &Manifest) -> Result<(), Refusal> {
    let files = migrations_of_folder(dir)
        .map_err(|e| invalid(format!("migrations/ cannot be read: {e}")))?;
    no_problems(&migration_problems(manifest, files))
}

/// Checks what a package folder contains. Every problem is one line for people.
///
/// # Errors
/// The problems, when there are any.
pub fn check(dir: &Path, options: &Options) -> Result<Manifest, Vec<String>> {
    let manifest =
        manifest::read_with(dir.join(FILE_NAME), options).map_err(|e| vec![e.to_string()])?;
    let Some((process, _)) = manifest.process_blocks() else {
        return Err(vec![format!(
            "only a plugin of tier process has a package, this one has tier {}",
            manifest.plugin.tier
        )]);
    };
    let mut problems = Vec::new();
    let program = format!("bin/{}", process.program);
    for file in REQUIRED.into_iter().chain([program.as_str()]) {
        if !dir.join(file).is_file() {
            problems.push(format!("{file} is missing"));
        }
    }
    if dir.join(web::FOLDER).exists() {
        match fs::read_to_string(dir.join(web::FILE)) {
            Err(e) => problems.push(format!("{}: {e}", web::FILE)),
            Ok(text) => match WebFile::parse(&text) {
                Err(problem) => problems.push(problem),
                Ok(web) => problems.extend(
                    web.missing(dir)
                        .into_iter()
                        .map(|file| format!("{} names {file}, which is not there", web::FILE)),
                ),
            },
        }
    }
    match migrations_of_folder(dir) {
        Err(e) => problems.push(format!("migrations/ cannot be read: {e}")),
        Ok(files) => problems.extend(migration_problems(&manifest, files)),
    }
    if problems.is_empty() {
        Ok(manifest)
    } else {
        Err(problems)
    }
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let kind = fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if kind.is_dir() {
            collect(root, &path, out)?;
        } else if kind.is_file() {
            let name = path
                .strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(|| format!("{} is not a usable name", path.display()))?;
            out.push((name.to_owned(), path.clone()));
        } else {
            return Err(format!("{} is not a plain file", path.display()));
        }
    }
    Ok(())
}

/// Checks the folder `dir` and writes its archive for `platform` into `out`. The same content
/// gives the same bytes.
///
/// Only the parts of a package go in: another file in the folder is a problem, so that nothing
/// private is published by accident.
///
/// # Errors
/// The problems, one line each.
pub fn pack(
    dir: &Path,
    platform: &str,
    out: &Path,
    options: &Options,
) -> Result<Packed, Vec<String>> {
    if !PLATFORMS.contains(&platform) {
        return Err(vec![format!(
            "unknown platform {platform:?}: use one of {}",
            PLATFORMS.join(", ")
        )]);
    }
    let manifest = check(dir, options)?;
    let one = |message: String| vec![message];
    let mut files = Vec::new();
    collect(dir, dir, &mut files).map_err(one)?;
    files.sort();
    let foreign: Vec<String> = files
        .iter()
        .map(|(name, _)| name)
        .filter(|name| {
            let known = [FILE_NAME, REQUIRED[0], REQUIRED[1]].contains(&name.as_str());
            !known
                && !["bin/", "web/", "migrations/"]
                    .iter()
                    .any(|folder| name.starts_with(folder))
        })
        .map(|name| format!("{name} is not a part of a package: remove it from the folder"))
        .collect();
    if !foreign.is_empty() {
        return Err(foreign);
    }
    let path = out.join(archive_name(&manifest, platform));
    write_archive(&path, &files).map_err(|e| one(format!("{}: {e}", path.display())))?;
    // What was written must be what a server accepts.
    read_manifest(&path, options).map_err(|e| one(e.to_string()))?;
    let sha256 = sha256(&path).map_err(|e| one(e.to_string()))?;
    Ok(Packed {
        path,
        sha256,
        platform: platform.to_owned(),
    })
}

fn write_archive(path: &Path, files: &[(String, PathBuf)]) -> Result<(), zip::result::ZipError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut zip = ZipWriter::new(io::BufWriter::new(File::create(path)?));
    for (name, source) in files {
        let mode = if name.starts_with("bin/") {
            0o755
        } else {
            0o644
        };
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::DEFAULT)
            .unix_permissions(mode);
        zip.start_file(name.as_str(), options)?;
        io::copy(&mut File::open(source)?, &mut zip)?;
    }
    zip.finish()?.flush()?;
    Ok(())
}
