//! The `SKILL.md` frontmatter reader: a copy of the reader in
//! `crates/modules/threads/impl/src/skills_format.rs` (ADR-0094), kept in step with it. It
//! parses the YAML subset skills use and refuses anchors, aliases, tags, flow collections and
//! every key outside the allowlist.

use std::collections::BTreeMap;

use crate::content::limits::{ALLOWED_KEYS, MAX_DESCRIPTION, MAX_FRONTMATTER};

/// The allowed frontmatter fields of a `SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frontmatter {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: BTreeMap<String, String>,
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
pub fn parse_frontmatter(md: &str) -> Result<Frontmatter, String> {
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
