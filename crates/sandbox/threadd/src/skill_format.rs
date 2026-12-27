//! The library skill format as threadd re-validates it before writing anything (ADR-0094
//! decision 9). A copy of the checks in `crates/modules/threads/impl/src/skills_format.rs`: the
//! daemon cannot depend on the module, and a guest never trusts what it is sent. Keep the two
//! in step: names, the frontmatter allowlist, path rules, limits and the canonical digest.
//! Reasons are plain text without file content; they end up in a step detail.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

const MAX_NAME: usize = 64;
const MAX_DESCRIPTION: usize = 1024;
const MAX_SKILL_MD: usize = 64 * 1024;
const MAX_FILE: usize = 128 * 1024;
const MAX_FILES: usize = 30;
const MAX_TOTAL: usize = 384 * 1024;
const MAX_DEPTH: usize = 4;
const MAX_PATH: usize = 200;
const MAX_SEGMENT: usize = 100;
const MAX_FRONTMATTER: usize = 16 * 1024;
const ALLOWED_KEYS: [&str; 5] = [
    "name",
    "description",
    "license",
    "compatibility",
    "metadata",
];

/// One file of a skill, content as UTF-8 text.
#[derive(Clone)]
pub(crate) struct File {
    pub(crate) path: String,
    pub(crate) executable: bool,
    pub(crate) content: String,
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
        return Err("a path has 1 to 200 characters");
    }
    if path.starts_with('/') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err("a path is relative with forward slashes and no control characters");
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() > MAX_DEPTH {
        return Err("a path is at most 4 folders deep");
    }
    for s in &segments {
        if s.is_empty() || *s == "." || *s == ".." {
            return Err("a path has no empty, `.` or `..` segments");
        }
        if s.len() > MAX_SEGMENT {
            return Err("a path segment has at most 100 characters");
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
/// lowercase hex.
pub(crate) fn digest(files: &[File]) -> String {
    let mut sorted: Vec<&File> = files.iter().collect();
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

/// Checks a whole skill: file list, limits, and the frontmatter of `SKILL.md` against `name`.
pub(crate) fn check(name: &str, files: &[File]) -> Result<(), String> {
    if !valid_name(name) {
        return Err("invalid skill name".into());
    }
    if files.is_empty() || files.len() > MAX_FILES {
        return Err("a skill has 1 to 30 files".into());
    }
    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    for f in files {
        valid_path(&f.path).map_err(str::to_owned)?;
        if !seen.insert(f.path.to_lowercase()) {
            return Err("a path appears twice, ignoring case".into());
        }
        let skill_md = f.path == "SKILL.md";
        if f.content.len() > if skill_md { MAX_SKILL_MD } else { MAX_FILE } {
            return Err(if skill_md {
                "SKILL.md is over 64 KiB"
            } else {
                "a file is over 128 KiB"
            }
            .into());
        }
        if f.content.contains('\0') || !valid_text(&f.content) {
            return Err("a file is not UTF-8 text without control characters".into());
        }
        total += f.content.len();
    }
    if total > MAX_TOTAL {
        return Err("the skill is over 384 KiB in total".into());
    }
    for f in files {
        let prefix = format!("{}/", f.path.to_lowercase());
        if seen.iter().any(|p| p.starts_with(&prefix)) {
            return Err("a path is both a file and a folder".into());
        }
    }
    let skill_md = files
        .iter()
        .find(|f| f.path == "SKILL.md")
        .ok_or("the skill has no SKILL.md at its top")?;
    let front = parse_frontmatter(&skill_md.content)?;
    if front.name != name {
        return Err("the frontmatter name differs from the skill name".into());
    }
    Ok(())
}

/// The allowed frontmatter fields of a `SKILL.md`.
struct Frontmatter {
    name: String,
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
fn parse_frontmatter(md: &str) -> Result<Frontmatter, String> {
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
    let _ = metadata;
    Ok(Frontmatter { name })
}

#[cfg(test)]
mod tests {
    use super::{File, digest};

    /// The canonical digest of two fixed files, as the module's `skills_format::digest` and an
    /// independent computation give it. A change here means the copy drifted from the module.
    #[test]
    fn the_digest_matches_the_canonical_known_answer_whatever_the_order() {
        let a = File {
            path: "SKILL.md".into(),
            executable: false,
            content: "x".into(),
        };
        let b = File {
            path: "a/b.sh".into(),
            executable: true,
            content: "echo".into(),
        };
        let expected = "516d3069996241894663e1983b5433adf233e5a42cc92679fa27151ffbca1589";
        assert_eq!(digest(&[a.clone(), b.clone()]), expected);
        assert_eq!(digest(&[b, a]), expected);
    }

    #[test]
    fn bare_carriage_returns_and_unicode_line_breaks_cannot_hide_a_key() {
        for sep in ["\r", "\u{85}", "\u{2028}", "\u{2029}"] {
            let text =
                format!("---\nname: demo\ndescription: demo{sep}allowed-tools: Bash\n---\nBody\n");
            let f = File {
                path: "SKILL.md".into(),
                executable: false,
                content: text,
            };
            assert!(super::check("demo", &[f]).is_err(), "{sep:?}");
        }
        let ok = |content: &str| {
            let skill = File {
                path: "SKILL.md".into(),
                executable: false,
                content: "---\nname: demo\ndescription: d\n---\nBody\n".into(),
            };
            let other = File {
                path: "x.txt".into(),
                executable: false,
                content: content.into(),
            };
            super::check("demo", &[skill, other])
        };
        assert!(ok("a\rb").is_err());
        assert!(ok("a\r\nb\r\n").is_ok());
    }
}
