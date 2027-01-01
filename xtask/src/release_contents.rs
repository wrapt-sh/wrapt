//! What is inside the files of a release (ADR-0135): Wrapt itself, and nothing of a plugin.
//!
//! `xtask dist-check` runs this on an archive and `xtask image-check` on an image. Both list what
//! they find and fail when a part of a plugin is there. The plugins are the manifests with
//! `plugin.core: false`, so a new plugin is covered the day it gets its manifest. Four checks:
//!
//! * **Programs.** A Rust program carries the paths of its source files (panics and log lines name
//!   them), in a release build too. A path in the folder of a plugin means that the plugin is
//!   compiled in. Its `api_crate` is allowed: that is the contract the core speaks, without any
//!   behaviour. The manifest of a plugin, embedded as text, is refused as well.
//! * **The web app.** Vite writes the source file of every page and part it splits off to
//!   `.vite/manifest.json`. A file in the `web` folder of a plugin is refused, and so is a file that
//!   is neither an output in this list, nor a library the page itself names, nor in [`WEB_FILES`].
//! * **Texts for agents.** Only the toolchain has any. The skill of a plugin comes with that plugin,
//!   so a text that the repository does not give to every server is refused.
//! * **Everything else.** Only the files listed here belong to a release, so an extra program, a
//!   browser script or a data file fails, whoever it belongs to.
//!
//! A check that sees nothing would always pass, so a server without the paths of the core and a web
//! app without the list of its parts fail too.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use regex::bytes::Regex;

use crate::dist::run_tar;
use crate::host_toolchain;
use crate::plugin_check;

/// The programs in the image `wrapt`.
const IMAGE_PROGRAMS: &[&str] = &[
    "wrapt-server",
    "wrapt-worker",
    "wrapt-sandbox",
    "wrapt-gateway",
    "wrapt",
];
/// The names before the rename, which are links to a program of [`IMAGE_PROGRAMS`].
const IMAGE_LINK_PREFIXES: &[&str] = &["harness", "workplace"];
/// The programs that contain the modules of the core.
const WITH_MODULES: &[&str] = &["wrapt-server", "wrapt-worker"];
/// The other files we add to the image `wrapt`, besides `app/config/*.toml`.
const IMAGE_FILES: &[&str] = &[
    "usr/local/share/workplace/image-inventory.sh",
    "usr/local/share/workplace/SOURCE-NOTICE.txt",
    "usr/share/doc/workplace/LICENSE",
    "usr/share/doc/workplace/NOTICE",
    "usr/share/doc/workplace/THIRD_PARTY_NOTICES.md",
    "usr/share/doc/workplace/SOURCE-NOTICE.txt",
    "usr/share/doc/workplace/image-inventory.tsv",
    "usr/share/doc/workplace/notices/server.md",
    "usr/share/doc/workplace/notices/worker.md",
    "usr/share/doc/workplace/notices/sandbox.md",
    "usr/share/doc/workplace/notices/gateway.md",
    "usr/share/doc/workplace/notices/cli.md",
    "usr/share/doc/workplace/notices/web.md",
];
/// The folders of an image that hold nothing of Debian: what is there, we put there.
const OUR_FOLDERS: &[&str] = &[
    "app",
    "home",
    "opt",
    "srv",
    "usr/local",
    "usr/share/doc/workplace",
    "var/lib/workplace",
    "var/lib/wrapt",
];
/// What Debian itself has in [`OUR_FOLDERS`]: a link to `/usr/share/man`.
const DEBIAN_LINK: &str = "usr/local/man";
/// The top-level folders of a Debian image, and the file Docker adds to a container.
const DEBIAN_TOP: &[&str] = &[
    "bin",
    "boot",
    "dev",
    "etc",
    "home",
    "lib",
    "lib32",
    "lib64",
    "libx32",
    "media",
    "mnt",
    "opt",
    "proc",
    "root",
    "run",
    "sbin",
    "srv",
    "sys",
    "tmp",
    "usr",
    "var",
    ".dockerenv",
];

/// What the web app has besides the outputs in Vite's list and the libraries its page names.
const WEB_FILES: &[&str] = &[
    ".vite/manifest.json",
    "THIRD_PARTY_NOTICES.txt",
    "apple-touch-icon.png",
    "favicon-32.png",
    "favicon.svg",
    "icon-192.png",
    "icon-512.png",
    "icon-maskable-512.png",
    "index.html",
    "manifest.webmanifest",
    "security-headers.json",
    "sw.js",
];
/// The libraries that the app shares with the screens of plugins. The build writes them itself, so
/// they are not in Vite's list; the import map of the page names them.
const WEB_LIBRARIES: &str = "assets/shared-";
/// What the image `wrapt-web` has besides the web app: our licence, and what Docker adds to a
/// container.
const WEB_IMAGE_FILES: &[&str] = &[
    "licenses/LICENSE",
    "licenses/NOTICE",
    ".dockerenv",
    "dev/console",
    "etc/hostname",
    "etc/hosts",
    "etc/mtab",
    "etc/resolv.conf",
];

/// Our compiled programs in the image `wrapt-thread`. Its other files come from Ubuntu and from the
/// makers of the tools, or are scripts and settings.
const THREAD_PROGRAMS: &[&str] = &[
    "usr/local/bin/wrapt-threadd",
    "usr/local/lib/wrapt/bin/wrapt",
];
/// The script in front of `wrapt`, and its name before the rename.
const THREAD_SCRIPTS: &[&str] = &["usr/local/bin/wrapt", "usr/local/bin/harness"];
/// Where `wrapt-thread` has what the agents read about Wrapt. A plugin brings its own texts.
const THREAD_AGENT_FOLDERS: &[&str] = &[
    "etc/claude-code",
    "etc/codex/skills",
    "opt/wrapt/plugins",
    "usr/local/lib/wrapt/plugins",
    "usr/local/lib/wrapt/sdks",
    "usr/local/lib/wrapt/skills",
];

/// The images we publish.
pub const IMAGES: &[&str] = &["wrapt", "wrapt-web", "wrapt-thread"];

/// One plugin that is not part of the core, from its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Optional {
    /// The plugin's id.
    pub id: String,
    /// Its folder, relative to the repository root.
    pub path: String,
    /// The folder of its contract, which the core may contain.
    pub api_crate: Option<String>,
    /// The folder of its screens.
    pub web: Option<String>,
    /// The manifest up to its id, as an embedded copy would start.
    manifest_start: Option<String>,
}

/// The plugins with `plugin.core: false`.
///
/// # Errors
/// When a manifest cannot be read or is not valid, or when there is none at all.
pub fn optional_plugins(root: &Path) -> Result<Vec<Optional>> {
    let (plugins, violations) = plugin_check::load(root)?;
    if let Some(v) = violations.first() {
        bail!("the manifests of the plugins are not valid: {v}");
    }
    if plugins.is_empty() {
        bail!(
            "{} has no plugin manifest, so nothing can be compared",
            root.display()
        );
    }
    let mut out = Vec::new();
    for plugin in plugins.iter().filter(|p| !p.manifest.plugin.core) {
        let id = plugin.manifest.plugin.id.clone();
        let native = plugin.manifest.native.as_ref();
        let file = root
            .join(&plugin.path)
            .join(wrapt_plugin_sdk::manifest::FILE_NAME);
        let text = fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
        let quoted = format!("\"{id}\"");
        out.push(Optional {
            manifest_start: text
                .find(&quoted)
                .map(|i| text[..i + quoted.len()].to_owned()),
            id,
            path: plugin.path.clone(),
            api_crate: native.and_then(|n| n.api_crate.clone()),
            web: native.and_then(|n| n.web.clone()),
        });
    }
    Ok(out)
}

/// What a check found: the lines to print, and the parts of plugins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// The contents, one line each.
    pub contents: Vec<String>,
    /// What does not belong there; empty when the check passes.
    pub problems: Vec<String>,
}

impl Report {
    /// Prints the contents and fails when there is a problem.
    ///
    /// # Errors
    /// With every problem, one per line.
    pub fn conclude(&self, subject: &str) -> Result<()> {
        println!("{subject} contains:");
        for line in &self.contents {
            println!("  {line}");
        }
        if self.problems.is_empty() {
            return Ok(());
        }
        bail!(
            "{subject} has parts that are not Wrapt itself (ADR-0135):\n  {}",
            self.problems.join("\n  ")
        );
    }
}

fn within(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// The path at the start of `bytes`. Strings lie next to each other in a program without an end
/// mark, so it stops after `.rs`, or where the next path starts.
fn path_at(bytes: &[u8]) -> String {
    const LONGEST: usize = 512;
    let text: String = bytes
        .iter()
        .take(LONGEST)
        .map(|b| char::from(*b))
        .take_while(|c| c.is_ascii_alphanumeric() || "_./-".contains(*c))
        .collect();
    let end = match text.find(".rs") {
        Some(i) => i + ".rs".len(),
        None => text.len(),
    };
    let next = text[1..].find("crates/").map_or(text.len(), |i| i + 1);
    text[..end.min(next)].to_owned()
}

/// Looks for the modules in a program.
///
/// # Errors
/// When the search pattern cannot be built.
pub fn check_program(
    name: &str,
    bytes: &[u8],
    plugins: &[Optional],
    report: &mut Report,
) -> Result<()> {
    let folders = Regex::new(&format!(
        "(?-u)(?:{}|{})/",
        regex::escape(plugin_check::MODULES_DIR),
        regex::escape(plugin_check::CONNECTORS_DIR)
    ))?;
    let mut crates: BTreeSet<String> = BTreeSet::new();
    let mut found: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for m in folders.find_iter(bytes) {
        let path = path_at(&bytes[m.start()..]);
        let path = path.as_str();
        if let Some((folder, _)) = path.split_once("/src/") {
            crates.insert(folder.to_owned());
        }
        for plugin in plugins {
            let contract = plugin.api_crate.as_deref();
            if path.ends_with(".rs")
                && within(path, &plugin.path)
                && !contract.is_some_and(|api| within(path, api))
            {
                found.entry(&plugin.id).or_default().insert(path.to_owned());
            }
        }
    }
    for (id, files) in &found {
        report.problems.push(format!(
            "the program {name} contains the plugin `{id}`: {} source files, for example {}",
            files.len(),
            files.first().map_or("", String::as_str)
        ));
    }
    let starts: Vec<(&Optional, &str)> = plugins
        .iter()
        .filter_map(|p| Some((p, p.manifest_start.as_deref()?)))
        .collect();
    if !starts.is_empty() {
        let any = starts
            .iter()
            .map(|(_, s)| regex::escape(s))
            .collect::<Vec<_>>()
            .join("|");
        for m in Regex::new(&format!("(?-u)(?:{any})"))?.find_iter(bytes) {
            for (plugin, start) in &starts {
                if start.as_bytes() == m.as_bytes() {
                    report.problems.push(format!(
                        "the program {name} contains the manifest of the plugin `{}`",
                        plugin.id
                    ));
                }
            }
        }
    }
    if WITH_MODULES.contains(&name) && crates.is_empty() {
        report.problems.push(format!(
            "the program {name} names no source file of any module, so its contents cannot be \
             checked: was it built with other settings?"
        ));
    }
    report.contents.push(if crates.is_empty() {
        format!("program {name}, no module")
    } else {
        format!(
            "program {name}, with {}",
            crates.into_iter().collect::<Vec<_>>().join(", ")
        )
    });
    Ok(())
}

/// The libraries that the import map of the page names, as files of the web app.
fn libraries_of(page: &str) -> Result<BTreeSet<String>> {
    let Some((_, rest)) = page.split_once("<script type=\"importmap\">") else {
        return Ok(BTreeSet::new());
    };
    let map = rest.split_once("</script>").map_or(rest, |(map, _)| map);
    let doc: serde_json::Value =
        serde_json::from_str(map).context("parse the import map of the web app")?;
    Ok(doc["imports"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, file)| file.as_str()?.strip_prefix('/'))
        .filter(|file| file.starts_with(WEB_LIBRARIES))
        .map(str::to_owned)
        .collect())
}

/// Looks at the built web app in `dist`: at the list of its parts, and at `files`, everything that
/// is there, relative to `dist`.
///
/// # Errors
/// When the list or the import map of the page is not JSON.
pub fn check_web(
    dist: &Path,
    files: &[String],
    plugins: &[Optional],
    report: &mut Report,
) -> Result<()> {
    let list = dist.join(".vite/manifest.json");
    let Ok(text) = fs::read_to_string(&list) else {
        report.problems.push(
            "the web app has no .vite/manifest.json, so its contents cannot be checked".to_owned(),
        );
        return Ok(());
    };
    let doc: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&text).with_context(|| format!("parse {}", list.display()))?;
    let page = fs::read_to_string(dist.join("index.html")).unwrap_or_default();
    let mut outputs = libraries_of(&page)?;
    let mut sources: BTreeSet<String> = BTreeSet::new();
    for (key, entry) in &doc {
        let more = ["css", "assets"].map(|kind| entry[kind].as_array().into_iter().flatten());
        for file in more.into_iter().flatten().chain([&entry["file"]]) {
            outputs.extend(file.as_str().map(str::to_owned));
        }
        for source in [Some(key.as_str()), entry["src"].as_str()]
            .into_iter()
            .flatten()
        {
            sources.insert(format!("apps/web/{source}"));
        }
    }
    let mut folders: BTreeSet<&str> = BTreeSet::new();
    for source in &sources {
        if let Some(rest) = source.strip_prefix("apps/web/src/modules/") {
            folders.extend(rest.split('/').next());
        }
    }
    for plugin in plugins {
        let Some(web) = plugin.web.as_deref() else {
            continue;
        };
        let files: Vec<&String> = sources.iter().filter(|s| within(s, web)).collect();
        if let Some(first) = files.first() {
            report.problems.push(format!(
                "the web app contains the plugin `{}`: {} parts, for example {first}",
                plugin.id,
                files.len()
            ));
        }
    }
    for file in files {
        if !outputs.contains(file) && !WEB_FILES.contains(&file.as_str()) {
            report.problems.push(format!(
                "the web app has {file}, which its build did not make"
            ));
        }
    }
    if folders.is_empty() {
        report.problems.push(
            "the web app names no file of any module, so its contents cannot be checked".to_owned(),
        );
    }
    report.contents.push(format!(
        "the web app, {} files, with {}",
        files.len(),
        folders.into_iter().collect::<Vec<_>>().join(", ")
    ));
    Ok(())
}

/// Looks at the texts for agents in a toolchain `bundle`. Each has to be one the repository gives to
/// every server: a company skill, or a file of the Wrapt plugin for agents that is not in one of
/// its folders for plugins ([`host_toolchain::PLUGIN_TEXTS`]).
///
/// # Errors
/// When a folder cannot be read.
pub fn check_agent_texts(bundle: &Path, root: &Path, report: &mut Report) -> Result<()> {
    let plugin = root.join(host_toolchain::AGENT_PLUGIN);
    let company = root.join(host_toolchain::COMPANY_SKILLS);
    let is_core = |from: &Path, rel: &str| {
        !rel.split('/').any(|c| c == host_toolchain::PLUGIN_TEXTS) && from.join(rel).is_file()
    };
    let mut skills: BTreeSet<String> = BTreeSet::new();
    for file in files_below(bundle, "skills")?
        .into_iter()
        .chain(files_below(bundle, "plugins")?)
    {
        let ours = if let Some(rel) = file.strip_prefix("plugins/wrapt/") {
            is_core(&plugin, rel)
        } else if let Some(rel) = file
            .strip_prefix("skills/codex/")
            .or_else(|| file.strip_prefix("skills/claude/"))
        {
            is_core(&plugin.join("skills"), rel) || is_core(&company, rel)
        } else {
            file.starts_with("plugins/.claude-plugin/")
        };
        if !ours {
            report
                .problems
                .push(format!("toolchain/{file} is not a text of the core"));
        }
        if let Some(skill) = file.strip_suffix("/SKILL.md") {
            skills.insert(skill.rsplit('/').next().unwrap_or(skill).to_owned());
        }
    }
    report.contents.push(format!(
        "the skills {}",
        skills.into_iter().collect::<Vec<_>>().join(", ")
    ));
    Ok(())
}

/// The files below `folder` in `top` (all of `top` when it is empty), relative to `top`; none when
/// there is no such folder.
pub(crate) fn files_below(top: &Path, folder: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        let dir = top.join(&folder);
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if folder.is_empty() {
                name
            } else {
                format!("{folder}/{name}")
            };
            if entry.file_type()?.is_dir() {
                folders.push(rel);
            } else {
                out.push(rel);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Whether `rest`, a path inside `config/`, is a settings file of the server.
#[must_use]
pub fn is_settings_file(rest: &str) -> bool {
    !rest.contains('/') && rest.ends_with(".toml")
}

/// Whether a path in the image `wrapt` is one of ours. `None` when the path is Debian's.
fn is_ours(path: &str) -> Option<bool> {
    let top = path.split('/').next().unwrap_or(path);
    if !DEBIAN_TOP.contains(&top) && top != "app" {
        return Some(false);
    }
    if path == DEBIAN_LINK || !OUR_FOLDERS.iter().any(|f| within(path, f)) {
        return None;
    }
    if let Some(name) = path.strip_prefix("usr/local/bin/") {
        let link = IMAGE_LINK_PREFIXES.iter().any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| IMAGE_PROGRAMS.contains(&format!("wrapt{rest}").as_str()))
        });
        return Some(IMAGE_PROGRAMS.contains(&name) || link);
    }
    if let Some(rest) = path.strip_prefix("app/config/") {
        return Some(is_settings_file(rest));
    }
    Some(IMAGE_FILES.contains(&path))
}

/// Whether a path in the image `wrapt-thread` is a part of a plugin: a program of ours that does not
/// belong there, or a text for agents that is named after the plugin (`tasks`, `tasks.md`,
/// `tasks-plan`).
fn is_foreign_in_thread(path: &str, plugins: &[Optional]) -> bool {
    let program = ["usr/local/bin/", "usr/local/lib/wrapt/bin/"]
        .iter()
        .find_map(|folder| path.strip_prefix(folder));
    if let Some(name) = program {
        return ["wrapt", "harness", "workplace"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            && !THREAD_PROGRAMS.contains(&path)
            && !THREAD_SCRIPTS.contains(&path);
    }
    THREAD_AGENT_FOLDERS.iter().any(|f| within(path, f))
        && path.split('/').any(|part| {
            plugins.iter().any(|p| {
                part.strip_prefix(p.id.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '.']))
            })
        })
}

/// Checks the files of an image, as a flat tar (`docker export`, or `type=tar` of buildx).
///
/// # Errors
/// When the image is not one of [`IMAGES`] or the tar cannot be read.
pub fn check_image(image: &str, tar: &Path, root: &Path, scratch: &Path) -> Result<Report> {
    let plugins = optional_plugins(root)?;
    let listing = run_tar(&["-tf".as_ref(), tar.as_os_str()])?;
    let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
    // Folders end in `/`; only files and links count.
    let entries: Vec<&str> = listing
        .lines()
        .filter(|l| !l.is_empty() && !l.ends_with('/'))
        .collect();
    let plain = |entry: &str| entry.trim_start_matches("./").to_owned();
    let mut report = Report::default();
    match image {
        "wrapt" => {
            let mut wanted = Vec::new();
            for entry in &entries {
                let path = plain(entry);
                match is_ours(&path) {
                    None => {}
                    Some(false) => report
                        .problems
                        .push(format!("/{path} is not a file of the image")),
                    Some(true) => {
                        if IMAGE_PROGRAMS
                            .iter()
                            .any(|p| path == format!("usr/local/bin/{p}"))
                        {
                            wanted.push(*entry);
                        } else {
                            report.contents.push(format!("/{path}"));
                        }
                    }
                }
            }
            extract(tar, &wanted, scratch)?;
            for program in IMAGE_PROGRAMS {
                let path = format!("usr/local/bin/{program}");
                if !wanted.iter().any(|e| plain(e) == path) {
                    report.problems.push(format!("/{path} is missing"));
                    continue;
                }
                let file = scratch.join(&path);
                let bytes = fs::read(&file).with_context(|| format!("read {}", file.display()))?;
                check_program(program, &bytes, &plugins, &mut report)?;
            }
        }
        "wrapt-web" => {
            extract(tar, &entries, scratch)?;
            let files: Vec<String> = entries
                .iter()
                .map(|e| plain(e))
                .filter(|f| !WEB_IMAGE_FILES.contains(&f.as_str()))
                .collect();
            check_web(scratch, &files, &plugins, &mut report)?;
            for name in ["index.html", "licenses/LICENSE", "licenses/NOTICE"] {
                if !entries.iter().any(|e| plain(e) == name) {
                    report.problems.push(format!("/{name} is missing"));
                }
            }
        }
        "wrapt-thread" => {
            let mut wanted = Vec::new();
            for entry in &entries {
                let path = plain(entry);
                if is_foreign_in_thread(&path, &plugins) {
                    report
                        .problems
                        .push(format!("/{path} is not a file of the image"));
                } else if THREAD_PROGRAMS.contains(&path.as_str()) {
                    wanted.push(*entry);
                }
            }
            extract(tar, &wanted, scratch)?;
            for path in THREAD_PROGRAMS {
                if !wanted.iter().any(|e| plain(e) == *path) {
                    report.problems.push(format!("/{path} is missing"));
                    continue;
                }
                let file = scratch.join(path);
                let bytes = fs::read(&file).with_context(|| format!("read {}", file.display()))?;
                check_program(path, &bytes, &plugins, &mut report)?;
            }
        }
        other => bail!(
            "unknown image `{other}` (expected one of {})",
            IMAGES.join(", ")
        ),
    }
    Ok(report)
}

/// Unpacks some entries of a tar. Their names go through a file: an image has thousands.
fn extract(tar: &Path, entries: &[&str], into: &Path) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(into)?;
    let names = into.join(".names");
    fs::write(&names, entries.join("\n") + "\n")?;
    run_tar(&[
        "-xf".as_ref(),
        tar.as_os_str(),
        "-C".as_ref(),
        into.as_os_str(),
        "-T".as_ref(),
        names.as_os_str(),
    ])?;
    Ok(())
}

/// CLI entry of `image-check`.
///
/// # Errors
/// As [`check_image`], and when a part does not belong to the image.
pub fn run_image_check(image: &str, tar: &Path, root: &Path) -> Result<i32> {
    let scratch = crate::dist::scratch_dir()?;
    let report = check_image(image, tar, root, &scratch);
    let _ = fs::remove_dir_all(&scratch);
    report?.conclude(&format!("the image {image}"))?;
    println!("ok: {}", tar.display());
    Ok(0)
}
