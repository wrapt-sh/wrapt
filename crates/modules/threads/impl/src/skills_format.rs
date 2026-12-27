//! The skill format (ADR-0094 decisions 2 and 9): names, the `SKILL.md` frontmatter allowlist,
//! file and size limits, the canonical digest and zip import. Everything here is pure: the
//! service calls it before any write, and `wrapt-threadd` re-validates with its own copy.
//!
//! The frontmatter is parsed by a small reader of the YAML subset skills use (scalars, folded and
//! literal blocks, a string map for `metadata`). It refuses anchors, aliases, tags and flow
//! collections, so a hostile file cannot expand into memory, and it refuses every key outside
//! the allowlist: Claude Code reads `allowed-tools`, `hooks` and `model` as permission grants and
//! executable hooks, so a library skill must never carry them.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use sha2::{Digest, Sha256};
use wrapt_core::FieldError;
use wrapt_threads_api::{SkillFile, ThreadsError};

pub(crate) const MAX_NAME: usize = 64;
pub(crate) const MAX_DESCRIPTION: usize = 1024;
pub(crate) const MAX_SKILL_MD: usize = 64 * 1024;
pub(crate) const MAX_FILE: usize = 128 * 1024;
pub(crate) const MAX_FILES: usize = 30;
pub(crate) const MAX_TOTAL: usize = 384 * 1024;
pub(crate) const MAX_ZIP: usize = 512 * 1024;
pub(crate) const MAX_DEPTH: usize = 4;
const MAX_PATH: usize = 200;
const MAX_SEGMENT: usize = 100;
const MAX_FRONTMATTER: usize = 16 * 1024;
const MAX_ZIP_ENTRIES: usize = 200;
/// A stored file may be at most this many times its compressed size (zip bomb guard).
const MAX_RATIO: u64 = 100;
const ALLOWED_KEYS: [&str; 5] = [
    "name",
    "description",
    "license",
    "compatibility",
    "metadata",
];

/// What a valid skill gives back to the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checked {
    pub(crate) description: String,
    pub(crate) files: Vec<SkillFile>,
    pub(crate) digest: String,
    pub(crate) size: usize,
}

fn bad(pointer: impl Into<String>, message: impl Into<String>) -> ThreadsError {
    ThreadsError::Invalid(vec![FieldError::new(
        pointer,
        "invalid_value",
        message.into(),
    )])
}

/// `^[a-z0-9]+(-[a-z0-9]+)*$`, at most 64 characters.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn valid_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() || path.len() > MAX_PATH {
        return Err("Use a path of 1 to 200 characters.");
    }
    if path.starts_with('/') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err("Use a relative path with forward slashes and no control characters.");
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() > MAX_DEPTH {
        return Err("Use at most 4 folders deep.");
    }
    for s in &segments {
        if s.is_empty() || *s == "." || *s == ".." {
            return Err("A path has no empty, `.` or `..` segments.");
        }
        if s.len() > MAX_SEGMENT {
            return Err("A path segment has at most 100 characters.");
        }
    }
    Ok(())
}

fn valid_text(content: &str) -> bool {
    // A `\r` is allowed only in a `\r\n` pair: a bare one is a line break to some YAML readers.
    let mut chars = content.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' if chars.peek() != Some(&'\n') => return false,
            '\n' | '\r' | '\t' => {}
            c if c.is_control() => return false,
            _ => {}
        }
    }
    true
}

/// The canonical digest: SHA-256 over the files sorted by path, each as
/// `len(path) ‖ path ‖ executable ‖ len(content) ‖ content` with big-endian `u64` lengths, as
/// lowercase hex. The same files always give the same digest, whatever their order.
pub(crate) fn digest(files: &[SkillFile]) -> String {
    let mut sorted: Vec<&SkillFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut h = Sha256::new();
    for f in sorted {
        h.update((f.path.len() as u64).to_be_bytes());
        h.update(f.path.as_bytes());
        h.update([u8::from(f.executable)]);
        h.update((f.content.len() as u64).to_be_bytes());
        h.update(f.content.as_bytes());
    }
    format!("{:x}", h.finalize())
}

/// Checks a whole skill: the file list, the limits and the frontmatter of `SKILL.md` against
/// `name`. Returns the files sorted by path with the description and digest.
pub(crate) fn check(name: &str, files: &[SkillFile]) -> Result<Checked, ThreadsError> {
    if !valid_name(name) {
        return Err(bad(
            "/name",
            "Use lowercase letters, digits and single hyphens, at most 64 characters.",
        ));
    }
    if files.is_empty() || files.len() > MAX_FILES {
        return Err(bad("/files", "Use 1 to 30 files."));
    }
    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    for (i, f) in files.iter().enumerate() {
        valid_path(&f.path).map_err(|m| bad(format!("/files/{i}/path"), m))?;
        if !seen.insert(f.path.to_lowercase()) {
            return Err(bad(
                format!("/files/{i}/path"),
                "Each path appears once, ignoring case.",
            ));
        }
        let limit = if f.path == "SKILL.md" {
            MAX_SKILL_MD
        } else {
            MAX_FILE
        };
        if f.content.len() > limit {
            return Err(bad(
                format!("/files/{i}/content"),
                if f.path == "SKILL.md" {
                    "SKILL.md has at most 64 KiB."
                } else {
                    "A file has at most 128 KiB."
                },
            ));
        }
        if f.content.contains('\0') || !valid_text(&f.content) {
            return Err(bad(
                format!("/files/{i}/content"),
                "Use UTF-8 text without control characters.",
            ));
        }
        total += f.content.len();
    }
    if total > MAX_TOTAL {
        return Err(bad("/files", "A version has at most 384 KiB in total."));
    }
    // A path may not be a folder of another (`a` and `a/b`).
    for (i, f) in files.iter().enumerate() {
        let prefix = format!("{}/", f.path.to_lowercase());
        if seen.iter().any(|p| p.starts_with(&prefix)) {
            return Err(bad(
                format!("/files/{i}/path"),
                "A path cannot be both a file and a folder.",
            ));
        }
    }
    let Some((skill_index, skill_md)) =
        files.iter().enumerate().find(|(_, f)| f.path == "SKILL.md")
    else {
        return Err(bad("/files", "A skill needs a SKILL.md at its top."));
    };
    let front = parse_frontmatter(&skill_md.content)
        .map_err(|m| bad(format!("/files/{skill_index}/content"), m))?;
    if front.name != name {
        return Err(bad(
            format!("/files/{skill_index}/content"),
            "The frontmatter name must equal the skill name.",
        ));
    }
    let mut files = files.to_vec();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let digest = digest(&files);
    Ok(Checked {
        description: front.description,
        files,
        digest,
        size: total,
    })
}

/// The allowed frontmatter fields of a `SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Frontmatter {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) license: Option<String>,
    pub(crate) compatibility: Option<String>,
    pub(crate) metadata: BTreeMap<String, String>,
}

fn unquote(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let mut chars = raw.chars();
    match chars.next() {
        Some('"') => {
            let mut out = String::new();
            let mut escaped = false;
            let mut closed = None;
            for (i, c) in raw.char_indices().skip(1) {
                if escaped {
                    out.push(match c {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    closed = Some(i + 1);
                    break;
                } else {
                    out.push(c);
                }
            }
            let end = closed.ok_or("Close the quoted frontmatter value on its line.")?;
            rest_is_comment(&raw[end..])?;
            Ok(out)
        }
        Some('\'') => {
            let body = &raw[1..];
            let mut out = String::new();
            let mut it = body.char_indices().peekable();
            let mut end = None;
            while let Some((i, c)) = it.next() {
                if c == '\'' {
                    if it.peek().is_some_and(|(_, n)| *n == '\'') {
                        out.push('\'');
                        it.next();
                    } else {
                        end = Some(i + 1);
                        break;
                    }
                } else {
                    out.push(c);
                }
            }
            let end = end.ok_or("Close the quoted frontmatter value on its line.")?;
            rest_is_comment(&body[end..])?;
            Ok(out)
        }
        Some('[' | '{' | '&' | '*' | '!' | '%' | '@' | '`') => {
            if raw == "{}" {
                return Ok(String::new());
            }
            Err(
                "Anchors, aliases, tags and flow collections are not supported in frontmatter."
                    .to_owned(),
            )
        }
        _ => {
            let value = match raw.find(" #") {
                Some(i) => &raw[..i],
                None => raw,
            };
            Ok(value.trim().to_owned())
        }
    }
}

fn rest_is_comment(rest: &str) -> Result<(), String> {
    let rest = rest.trim();
    if rest.is_empty() || rest.starts_with('#') {
        Ok(())
    } else {
        Err("Unexpected text after a quoted frontmatter value.".to_owned())
    }
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Parses and validates the frontmatter of a `SKILL.md`.
pub(crate) fn parse_frontmatter(md: &str) -> Result<Frontmatter, String> {
    let mut lines = md.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Err("SKILL.md starts with a `---` frontmatter block.".to_owned());
    }
    let mut block: Vec<&str> = Vec::new();
    let mut closed = false;
    let mut size = 0usize;
    for line in lines {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        // `lines()` splits on `\n` only: these would hide a key from the allowlist.
        if line.contains(['\r', '\u{85}', '\u{2028}', '\u{2029}']) {
            return Err("Use plain line breaks in the frontmatter.".to_owned());
        }
        size += line.len() + 1;
        if size > MAX_FRONTMATTER {
            return Err("The frontmatter has at most 16 KiB.".to_owned());
        }
        block.push(line);
    }
    if !closed {
        return Err("Close the frontmatter with a `---` line.".to_owned());
    }
    if block.iter().any(|l| l.contains('\t')) {
        return Err("Indent frontmatter with spaces, not tabs.".to_owned());
    }
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut metadata = BTreeMap::new();
    let mut i = 0;
    while i < block.len() {
        let line = block[i];
        i += 1;
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if indent_of(line) > 0 {
            return Err("Unexpected indented line in the frontmatter.".to_owned());
        }
        let Some((key, raw)) = line.split_once(':') else {
            return Err("Write each frontmatter line as `key: value`.".to_owned());
        };
        let key = key.trim();
        if !ALLOWED_KEYS.contains(&key) {
            return Err(format!(
                "The frontmatter key `{}` is not allowed; use only name, description, license, compatibility and metadata.",
                key.chars().take(40).collect::<String>()
            ));
        }
        if fields.contains_key(key) || (key == "metadata" && !metadata.is_empty()) {
            return Err(format!("The frontmatter key `{key}` appears twice."));
        }
        // The indented lines that belong to this key.
        let mut body: Vec<&str> = Vec::new();
        while i < block.len() && (block[i].trim().is_empty() || indent_of(block[i]) > 0) {
            body.push(block[i]);
            i += 1;
        }
        let raw = raw.trim();
        if key == "metadata" {
            if !raw.is_empty() && raw != "{}" {
                return Err("`metadata` is a map of strings, one `key: value` per line.".to_owned());
            }
            for l in body.iter().filter(|l| !l.trim().is_empty()) {
                let Some((k, v)) = l.trim().split_once(':') else {
                    return Err("Write each metadata line as `key: value`.".to_owned());
                };
                let v = v.trim();
                if v.is_empty() || v.starts_with('-') && v.len() == 1 {
                    return Err("Metadata values are strings.".to_owned());
                }
                if metadata.insert(k.trim().to_owned(), unquote(v)?).is_some() {
                    return Err("A metadata key appears twice.".to_owned());
                }
            }
            fields.insert("metadata".to_owned(), String::new());
            continue;
        }
        let first = raw.chars().next();
        let value = if matches!(first, Some('>' | '|')) {
            let literal = first == Some('|');
            let flags = &raw[1..];
            if !flags.chars().all(|c| matches!(c, '+' | '-' | '0'..='9')) {
                return Err("Unsupported block scalar header in the frontmatter.".to_owned());
            }
            let texts: Vec<&str> = body.iter().map(|l| l.trim()).collect();
            let joined = if literal {
                texts.join("\n")
            } else {
                texts
                    .split(|t| t.is_empty())
                    .map(|p| p.join(" "))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            joined.trim().to_owned()
        } else if raw.is_empty() {
            body.iter()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            let mut value = unquote(raw)?;
            let cont: Vec<&str> = body
                .iter()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .collect();
            if !cont.is_empty() {
                if matches!(first, Some('"' | '\'')) {
                    return Err("A quoted frontmatter value stays on one line.".to_owned());
                }
                value = format!("{value} {}", cont.join(" "));
            }
            value
        };
        fields.insert(key.to_owned(), value);
    }
    let name = fields
        .remove("name")
        .filter(|n| !n.is_empty())
        .ok_or("The frontmatter needs a `name`.")?;
    let description = fields
        .remove("description")
        .ok_or("The frontmatter needs a `description`.")?;
    if description.is_empty() || description.chars().count() > MAX_DESCRIPTION {
        return Err("The description has 1 to 1024 characters.".to_owned());
    }
    Ok(Frontmatter {
        name,
        description,
        license: fields.remove("license"),
        compatibility: fields.remove("compatibility"),
        metadata,
    })
}

/// Reads a zip of a skill folder: `SKILL.md` at the top, or inside a single top folder, which is
/// stripped. Refuses traversal and absolute names, symlinks, oversize entries and files,
/// ratios above 100, too many entries and non-UTF-8 content. Returns the files, unchecked
/// beyond that (call [`check`] next).
pub(crate) fn read_zip(bytes: &[u8]) -> Result<Vec<SkillFile>, ThreadsError> {
    let ptr = "/zip_base64";
    if bytes.len() > MAX_ZIP {
        return Err(bad(ptr, "The zip has at most 512 KiB."));
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|_| bad(ptr, "That is not a readable zip."))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(bad(ptr, "The zip has too many entries."));
    }
    let mut found: Vec<(String, SkillFile)> = Vec::new();
    let mut total = 0usize;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|_| {
            bad(
                ptr,
                "The zip has an unreadable entry (encrypted or damaged).",
            )
        })?;
        let raw_name = entry
            .name()
            .map(std::borrow::Cow::into_owned)
            .map_err(|_| bad(ptr, "The zip has an entry name that is not UTF-8."))?;
        if raw_name.starts_with("__MACOSX/") || raw_name.ends_with(".DS_Store") {
            continue;
        }
        if entry.is_symlink() {
            return Err(bad(ptr, "The zip has a symlink; links are not allowed."));
        }
        if raw_name.contains('\\') || raw_name.starts_with('/') {
            return Err(bad(ptr, "The zip has an entry with an unsafe name."));
        }
        let Some(enclosed) = entry.enclosed_name() else {
            return Err(bad(ptr, "The zip has an entry that leaves the folder."));
        };
        if entry.is_dir() {
            continue;
        }
        let path = enclosed
            .components()
            .map(|c| c.as_os_str().to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| bad(ptr, "The zip has an entry name that is not UTF-8."))?
            .join("/");
        let size = entry.size();
        if size > MAX_FILE as u64 {
            return Err(bad(ptr, "A file in the zip is over 128 KiB."));
        }
        let packed = entry.compressed_size().max(1);
        if size / packed > MAX_RATIO && size > 1024 {
            return Err(bad(ptr, "The zip compresses suspiciously well."));
        }
        let mut content = Vec::new();
        let read = entry
            .by_ref()
            .take(MAX_FILE as u64 + 1)
            .read_to_end(&mut content)
            .map_err(|_| bad(ptr, "A file in the zip cannot be read."))?;
        if read > MAX_FILE {
            return Err(bad(ptr, "A file in the zip is over 128 KiB."));
        }
        total += read;
        if total > MAX_TOTAL {
            return Err(bad(ptr, "The zip holds more than 384 KiB of files."));
        }
        let content = String::from_utf8(content)
            .map_err(|_| bad(ptr, format!("`{path}` is not UTF-8 text.")))?;
        let executable = entry.unix_mode().is_some_and(|m| m & 0o111 != 0);
        found.push((
            path.clone(),
            SkillFile {
                path,
                content,
                executable,
            },
        ));
    }
    // Strip one common top folder when SKILL.md is not at the top.
    let top = found.iter().any(|(p, _)| p == "SKILL.md");
    if !top {
        let roots: BTreeSet<&str> = found
            .iter()
            .filter_map(|(p, _)| p.split_once('/').map(|(r, _)| r))
            .collect();
        let all_nested = found.iter().all(|(p, _)| p.contains('/'));
        if roots.len() == 1 && all_nested {
            for (p, f) in &mut found {
                if let Some((_, rest)) = p.split_once('/') {
                    f.path = rest.to_owned();
                }
            }
        }
    }
    Ok(found.into_iter().map(|(_, f)| f).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn md(front: &str) -> String {
        format!("---\n{front}\n---\n\n# Body\n")
    }

    fn file(path: &str, content: &str) -> SkillFile {
        SkillFile {
            path: path.to_owned(),
            content: content.to_owned(),
            executable: false,
        }
    }

    fn skill(name: &str) -> Vec<SkillFile> {
        vec![file(
            "SKILL.md",
            &md(&format!("name: {name}\ndescription: Does a thing.")),
        )]
    }

    fn pointer(e: ThreadsError) -> String {
        match e {
            ThreadsError::Invalid(v) => v[0].pointer.clone(),
            other => panic!("not a validation error: {other:?}"),
        }
    }

    #[test]
    fn names_follow_the_pattern() {
        for ok in ["a", "triage-errors", "x1-y2-z3", &"a".repeat(64)] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "",
            "A",
            "-a",
            "a-",
            "a--b",
            "a_b",
            "a b",
            "é",
            &"a".repeat(65),
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_plain_skill_passes_and_gives_its_description() {
        let c = check("demo", &skill("demo")).unwrap();
        assert_eq!(c.description, "Does a thing.");
        assert_eq!(c.digest.len(), 64);
    }

    #[test]
    fn the_frontmatter_allowlist_refuses_every_other_key() {
        for key in [
            "allowed-tools",
            "hooks",
            "model",
            "tools",
            "permissions",
            "x",
        ] {
            let f = vec![file(
                "SKILL.md",
                &md(&format!("name: demo\ndescription: d\n{key}: Bash")),
            )];
            let e = check("demo", &f).unwrap_err();
            assert_eq!(pointer(e), "/files/0/content", "{key}");
        }
        // Allowed keys, quoted and block values, a metadata map.
        let front = "name: \"demo\"\ndescription: >\n  First line\n  second line\nlicense: MIT\ncompatibility: 'claude, codex'\nmetadata:\n  owner: team-a\n  tier: \"2\"";
        let p = parse_frontmatter(&md(front)).unwrap();
        assert_eq!(p.description, "First line second line");
        assert_eq!(p.license.as_deref(), Some("MIT"));
        assert_eq!(p.compatibility.as_deref(), Some("claude, codex"));
        assert_eq!(p.metadata["tier"], "2");
    }

    #[test]
    fn the_frontmatter_refuses_bombs_and_malformed_blocks() {
        for front in [
            "name: demo\ndescription: &a [x]",
            "name: demo\ndescription: *a",
            "name: demo\ndescription: !!str x",
            "name: demo\ndescription: [a, b]",
            "name: demo\nname: demo\ndescription: d",
            "name: demo",
            "description: d",
            "name: demo\ndescription: \"\"",
            "name: demo\ndescription: d\nmetadata: x",
            "name: demo\ndescription: d\n\tmetadata:",
        ] {
            assert!(parse_frontmatter(&md(front)).is_err(), "{front}");
        }
        assert!(parse_frontmatter("# no frontmatter").is_err());
        assert!(parse_frontmatter("---\nname: a\ndescription: b\n").is_err());
        let long = format!("name: demo\ndescription: {}", "x".repeat(1025));
        assert!(parse_frontmatter(&md(&long)).is_err());
    }

    #[test]
    fn the_frontmatter_name_must_equal_the_library_name() {
        let e = check("other", &skill("demo")).unwrap_err();
        assert_eq!(pointer(e), "/files/0/content");
    }

    #[test]
    fn paths_are_checked() {
        for path in [
            "",
            "/abs",
            "../x",
            "a/../b",
            "a//b",
            "./x",
            "a\\b",
            "a/b/c/d/e",
            "bad\u{7}name",
        ] {
            let mut f = skill("demo");
            f.push(file(path, "x"));
            let e = check("demo", &f).unwrap_err();
            assert_eq!(pointer(e), "/files/1/path", "{path:?}");
        }
        let mut f = skill("demo");
        f.push(file("a/b/c/d", "x"));
        assert!(check("demo", &f).is_ok());
    }

    #[test]
    fn duplicates_ignoring_case_and_file_folder_clashes_are_refused() {
        let mut f = skill("demo");
        f.push(file("notes.md", "a"));
        f.push(file("Notes.md", "b"));
        assert_eq!(pointer(check("demo", &f).unwrap_err()), "/files/2/path");
        let mut f = skill("demo");
        f.push(file("a", "x"));
        f.push(file("a/b", "y"));
        assert_eq!(pointer(check("demo", &f).unwrap_err()), "/files/1/path");
        // No SKILL.md.
        assert_eq!(
            pointer(check("demo", &[file("x.md", "x")]).unwrap_err()),
            "/files"
        );
        assert_eq!(pointer(check("demo", &[]).unwrap_err()), "/files");
    }

    #[test]
    fn limits_hold() {
        let mut f = skill("demo");
        f.push(file("big.txt", &"x".repeat(MAX_FILE + 1)));
        assert_eq!(pointer(check("demo", &f).unwrap_err()), "/files/1/content");
        let mut f = skill("demo");
        f.push(file("big.txt", &"x".repeat(MAX_FILE)));
        assert!(check("demo", &f).is_ok());
        let big_md = format!(
            "---\nname: demo\ndescription: d\n---\n{}",
            "x".repeat(MAX_SKILL_MD)
        );
        assert_eq!(
            pointer(check("demo", &[file("SKILL.md", &big_md)]).unwrap_err()),
            "/files/0/content"
        );
        // 31 files; and 4 x 100 KiB over the total.
        let mut f = skill("demo");
        for i in 0..MAX_FILES {
            f.push(file(&format!("f{i}.txt"), "x"));
        }
        assert_eq!(pointer(check("demo", &f).unwrap_err()), "/files");
        let mut f = skill("demo");
        for i in 0..4 {
            f.push(file(&format!("f{i}.txt"), &"x".repeat(100 * 1024)));
        }
        assert_eq!(pointer(check("demo", &f).unwrap_err()), "/files");
    }

    #[test]
    fn nul_and_control_characters_are_refused() {
        for content in ["a\0b", "a\u{1b}[0m"] {
            let mut f = skill("demo");
            f.push(file("x.txt", content));
            assert_eq!(pointer(check("demo", &f).unwrap_err()), "/files/1/content");
        }
        let mut f = skill("demo");
        f.push(file("x.txt", "tabs\tand\r\nnewlines ok é"));
        assert!(check("demo", &f).is_ok());
    }

    #[test]
    fn bare_carriage_returns_and_unicode_line_breaks_cannot_hide_a_key() {
        for sep in ["\r", "\u{85}", "\u{2028}", "\u{2029}"] {
            let text =
                format!("---\nname: demo\ndescription: demo{sep}allowed-tools: Bash\n---\nBody\n");
            assert!(parse_frontmatter(&text).is_err(), "{sep:?}");
            // Authoring.
            let e = check("demo", &[file("SKILL.md", &text)]).unwrap_err();
            assert_eq!(pointer(e), "/files/0/content", "{sep:?}");
            // Zip import.
            let z = zip_of(&[("SKILL.md", text.as_bytes(), None)]);
            let files = read_zip(&z).unwrap();
            assert!(check("demo", &files).is_err(), "{sep:?}");
        }
        // A bare CR in any text file is refused; CRLF pairs stay fine.
        let mut f = skill("demo");
        f.push(file("x.txt", "a\rb"));
        assert_eq!(pointer(check("demo", &f).unwrap_err()), "/files/1/content");
        let mut f = skill("demo");
        f.push(file("x.txt", "a\r\nb\r\n"));
        assert!(check("demo", &f).is_ok());
    }

    #[test]
    fn the_digest_is_stable_and_covers_content_path_and_the_executable_flag() {
        let a = vec![file("SKILL.md", "1"), file("b.sh", "2")];
        let mut b = a.clone();
        b.reverse();
        assert_eq!(digest(&a), digest(&b));
        assert_eq!(digest(&a), digest(&a.clone()));
        let mut c = a.clone();
        c[1].executable = true;
        assert_ne!(digest(&a), digest(&c));
        let mut d = a.clone();
        d[1].content = "3".into();
        assert_ne!(digest(&a), digest(&d));
        let mut e = a.clone();
        e[1].path = "c.sh".into();
        assert_ne!(digest(&a), digest(&e));
        // Boundaries between fields cannot be shifted.
        assert_ne!(digest(&[file("ab", "c")]), digest(&[file("a", "bc")]));
        assert_eq!(digest(&a).len(), 64);
    }

    fn zip_of(entries: &[(&str, &[u8], Option<u32>)]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut out);
            for (name, data, mode) in entries {
                let mut opts = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                if let Some(m) = mode {
                    opts = opts.unix_permissions(*m);
                }
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        out.into_inner()
    }

    #[test]
    fn a_zip_with_a_top_folder_is_unwrapped() {
        let skill_md = md("name: demo\ndescription: d");
        let z = zip_of(&[
            ("demo/SKILL.md", skill_md.as_bytes(), None),
            ("demo/scripts/run.sh", b"#!/bin/sh\n", Some(0o755)),
            ("__MACOSX/demo/._SKILL.md", b"junk", None),
        ]);
        let files = read_zip(&z).unwrap();
        let mut paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["SKILL.md", "scripts/run.sh"]);
        assert!(
            files
                .iter()
                .any(|f| f.path == "scripts/run.sh" && f.executable)
        );
        assert!(check("demo", &files).is_ok());
        // SKILL.md at the top works too.
        let z = zip_of(&[("SKILL.md", skill_md.as_bytes(), None)]);
        assert_eq!(read_zip(&z).unwrap().len(), 1);
    }

    #[test]
    fn a_hostile_zip_is_refused() {
        // Traversal and absolute names.
        for name in ["../evil.md", "a/../../evil.md", "/etc/passwd"] {
            let z = zip_of(&[(name, b"x", None)]);
            assert!(read_zip(&z).is_err(), "{name}");
        }
        // A symlink (unix mode S_IFLNK).
        let mut out = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut out);
            w.add_symlink(
                "link",
                "/etc/passwd",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            w.finish().unwrap();
        }
        assert!(read_zip(&out.into_inner()).is_err());
        // One entry over 128 KiB.
        let z = zip_of(&[("big.txt", &vec![b'a'; MAX_FILE + 1], None)]);
        assert!(read_zip(&z).is_err());
        // A bomb: 100 KiB of zeros compresses far beyond 100 to 1.
        let z = zip_of(&[("zeros.txt", &vec![0u8; 100 * 1024], None)]);
        assert!(read_zip(&z).is_err());
        // Not UTF-8.
        let z = zip_of(&[("bin.dat", &[0xff, 0xfe, 0x80], None)]);
        assert!(read_zip(&z).is_err());
        // Not a zip, and a zip over 512 KiB.
        assert!(read_zip(b"not a zip").is_err());
        assert!(read_zip(&vec![0u8; MAX_ZIP + 1]).is_err());
        // Too many entries.
        let names: Vec<String> = (0..MAX_ZIP_ENTRIES + 1).map(|i| format!("f{i}")).collect();
        let entries: Vec<(&str, &[u8], Option<u32>)> = names
            .iter()
            .map(|n| (n.as_str(), &b"x"[..], None))
            .collect();
        assert!(read_zip(&zip_of(&entries)).is_err());
    }
}
