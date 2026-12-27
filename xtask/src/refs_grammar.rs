//! `xtask refs-grammar`: export the reference grammar and its test vectors (KR4 plan D11).
//!
//! The file `crates/platform/core/testdata/refs-grammar.json` holds the anchored regular
//! expressions of `wrapt_core::refs::grammar` and, for a curated list of inputs, what
//! `wrapt_core::refs` makes of them. Inputs are written here; every output comes from the
//! parser, never from a hand edit. The SPA's `parseRef` (ADR-0026) must pass the same vectors, and
//! a core test re-checks them against the parser. `--check` fails when the committed file is stale.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use wrapt_core::refs::{
    Anchor, Extracted, Prefix, Ref, RefParseError, TextRef, extract,
    grammar::{EXTERNAL_REF, KEY_REF, REF, TEXT_REF},
};

use crate::metadata;

/// The exported file, relative to the workspace root.
pub const PATH: &str = "crates/platform/core/testdata/refs-grammar.json";

/// The prefixes auto-detected by most extract vectors (ADR-0008: `T`, `M`, `N`, `AB`, `TH`, `L`).
const AUTO: &[&str] = &["T", "M", "N", "AB", "TH", "L"];

/// A JSON value with insertion-ordered objects, so the key order is the one documented here
/// whatever features `serde_json` is built with.
enum Json {
    Bool(bool),
    Num(u64),
    Null,
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(&'static str, Json)>),
}

impl Json {
    fn str(s: impl Into<String>) -> Self {
        Self::Str(s.into())
    }

    fn write(&self, out: &mut String, indent: usize) {
        match self {
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Num(n) => out.push_str(&n.to_string()),
            Self::Null => out.push_str("null"),
            Self::Str(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
            Self::Arr(items) if items.is_empty() => out.push_str("[]"),
            // arrays of scalars stay on one line
            Self::Arr(items) if items.iter().all(|i| matches!(i, Self::Str(_))) => {
                out.push('[');
                for (n, item) in items.iter().enumerate() {
                    if n > 0 {
                        out.push_str(", ");
                    }
                    item.write(out, indent);
                }
                out.push(']');
            }
            Self::Arr(items) => {
                out.push_str("[\n");
                for (n, item) in items.iter().enumerate() {
                    out.push_str(&"  ".repeat(indent + 1));
                    item.write(out, indent + 1);
                    out.push_str(if n + 1 < items.len() { ",\n" } else { "\n" });
                }
                out.push_str(&"  ".repeat(indent));
                out.push(']');
            }
            Self::Obj(fields) => {
                out.push_str("{\n");
                for (n, (key, value)) in fields.iter().enumerate() {
                    out.push_str(&"  ".repeat(indent + 1));
                    out.push_str(&serde_json::to_string(key).unwrap_or_default());
                    out.push_str(": ");
                    value.write(out, indent + 1);
                    out.push_str(if n + 1 < fields.len() { ",\n" } else { "\n" });
                }
                out.push_str(&"  ".repeat(indent));
                out.push('}');
            }
        }
    }
}

/// The stable name of a parse error (the variant name).
fn error_name(e: &RefParseError) -> &'static str {
    match e {
        RefParseError::Empty => "Empty",
        RefParseError::Syntax => "Syntax",
        RefParseError::Prefix => "Prefix",
        RefParseError::Number => "Number",
        RefParseError::Child => "Child",
        RefParseError::Time => "Time",
        RefParseError::Fragment => "Fragment",
        RefParseError::Namespace => "Namespace",
        RefParseError::ExternalId => "ExternalId",
        RefParseError::Trailing(_) => "Trailing",
        RefParseError::Text(_) => "Text",
    }
}

/// The structure of a parsed reference.
fn parts(r: &Ref) -> Json {
    match r {
        Ref::External(e) => Json::Obj(vec![(
            "external",
            Json::Obj(vec![
                ("namespace", Json::str(e.namespace())),
                ("id", Json::str(e.id())),
            ]),
        )]),
        Ref::Key(k) => {
            let mut fields = vec![
                ("prefix", Json::str(k.key.prefix().as_str())),
                ("number", Json::Num(k.key.number())),
            ];
            if let Some(c) = &k.child {
                fields.push((
                    "child",
                    Json::Obj(vec![
                        ("kind", Json::str(c.kind())),
                        ("number", Json::Num(c.number())),
                    ]),
                ));
            }
            match &k.anchor {
                Some(Anchor::Time(secs)) => fields.push((
                    "anchor",
                    Json::Obj(vec![("time", Json::Num(u64::from(*secs)))]),
                )),
                Some(Anchor::Fragment(f)) => fields.push((
                    "anchor",
                    Json::Obj(vec![("fragment", Json::str(f.as_str()))]),
                )),
                None => {}
            }
            Json::Obj(fields)
        }
    }
}

fn parse_vector(input: &str) -> Json {
    let mut fields = vec![("input", Json::str(input))];
    match input.parse::<Ref>() {
        Ok(r) => {
            fields.push(("ok", Json::Bool(true)));
            fields.push(("canonical", Json::str(r.to_string())));
            fields.push(("parts", parts(&r)));
        }
        Err(e) => {
            fields.push(("ok", Json::Bool(false)));
            fields.push(("error", Json::str(error_name(&e))));
        }
    }
    Json::Obj(fields)
}

fn text_vector(input: &str) -> Json {
    let mut fields = vec![("input", Json::str(input))];
    match input.parse::<TextRef>() {
        Ok(t) => {
            fields.push(("ok", Json::Bool(true)));
            fields.push(("ref", Json::str(t.reference.to_string())));
            if let Some(label) = &t.label {
                fields.push(("label", Json::str(label)));
            }
        }
        Err(e) => {
            fields.push(("ok", Json::Bool(false)));
            fields.push(("error", Json::str(error_name(&e))));
        }
    }
    Json::Obj(fields)
}

fn found(text: &str, e: &Extracted) -> Json {
    Json::Obj(vec![
        ("source", Json::str(&text[e.span.clone()])),
        ("ref", Json::str(e.reference.to_string())),
        ("label", e.label.as_deref().map_or(Json::Null, Json::str)),
        ("explicit", Json::Bool(e.explicit)),
    ])
}

fn extract_vector(text: &str, autodetect: &[&str]) -> Json {
    let on = |p: Prefix| autodetect.contains(&p.as_str());
    let items = extract(text, on).iter().map(|e| found(text, e)).collect();
    Json::Obj(vec![
        ("text", Json::str(text)),
        (
            "autodetect",
            Json::Arr(autodetect.iter().map(|p| Json::str(*p)).collect()),
        ),
        ("found", Json::Arr(items)),
    ])
}

/// Inputs of the `parse` section: every ADR-0008 example, the KR1 boundary cases and the
/// rejections of the grammar tests.
fn parse_inputs() -> Vec<String> {
    let mut v: Vec<String> = [
        // ADR-0008 examples
        "T-205",
        "t-205",
        "TH-1",
        "L-3/run-42",
        "l-3/RUN-42",
        "l-3/RUN-42@100s",
        "M-41@01:40",
        "M-41@100s",
        "M-41@100S",
        "N-4#b7f3",
        "M-41#u-311",
        "stripe:acme:cus_123",
        "STRIPE:Quince:CUS_123",
        // numbers
        "A-1",
        "ABCD-1",
        "T-999999999999",
        "T-0",
        "T-0123",
        "T-1000000000000",
        "T-1234567890123",
        // prefixes
        "TOOLONG-1",
        "ABCDE-1",
        "T1-1",
        "-1",
        "T",
        "T-",
        "",
        // time anchors
        "M-41@1:40",
        "M-41@0s",
        "M-41@59:59",
        "M-41@75:00",
        "M-41@3600s",
        "M-41@1:00:00",
        "M-41@99:59:59",
        "M-41@100:00:00",
        "M-41@360000s",
        "M-41@4294967295s",
        "M-41@4294967296s",
        "M-41@1193046:28:15",
        "M-41@1193046:28:16",
        "L-3/run-42@00:05",
        "T-1@",
        "T-1@s",
        "T-1@-5s",
        "T-1@61",
        "T-1@1:5",
        "T-1@1:005",
        "T-1@00:60",
        "T-1@1:61:00",
        "T-1@1:00:61",
        "T-1@99999999999999999999999999s",
        "T-1@99999999999999999999:00:00",
        // fragments
        "T-1#",
        "T-1#a b",
        "T-1@01:40#abc",
        "T-1#abc@01:40",
        "T-1#a-b_C9",
        // children
        "T-1/a-1",
        "T-1/",
        "T-1/run",
        "T-1/run-",
        "T-1/run-0",
        "T-1/1-2",
        "T-1/run-1/x-2",
        // external references
        "x:a.b-c_d:e",
        "stripe:",
        "stripe:a/b",
        "stripe:a@01:40",
        "stripe:a#frag",
        "stripe:a b",
        "stripe:acme:cus_1/run-1",
        ":abc",
        "1abc:def",
        "T-\u{e9}",
        // whitespace and wrappers
        "nope",
        "T-1 ",
        " T-1",
        "[[T-1]]",
        "T-5.1",
        "T-5x",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    v.push(format!("T-1#{}", "a".repeat(64)));
    v.push(format!("T-1#{}", "a".repeat(65)));
    v.push(format!("T-1/a{}-1", "b".repeat(31)));
    v.push(format!("T-1/a{}-1", "b".repeat(32)));
    v.push(format!("stripe:{}", "a".repeat(200)));
    v.push(format!("stripe:{}", "a".repeat(201)));
    v
}

/// Inputs of the `text` section.
fn text_inputs() -> Vec<String> {
    let mut v: Vec<String> = [
        "[[T-205|the PR comment task]]",
        "[[T-205]]",
        "[[t-205]]",
        "[[L-3/run-42]]",
        "[[M-41@01:40]]",
        "[[M-41@100s|moment]]",
        "[[N-4#b7f3]]",
        "[[stripe:acme:cus_123]]",
        "[[t-205|  padded  ]]",
        "[[T-1|a|b]]",
        "[[T-1|x]]]",
        "[[T-1|\u{e9}\u{e8} label]]",
        "[[T-205|]]",
        "[[T-205|   ]]",
        "[[T-205|a]]b]]",
        "[[T-205|line\nbreak]]",
        "[[T-205|line\rbreak]]",
        "[[nope|x]]",
        "[[nope]]",
        "T-205",
        "[[T-205",
        "[[]]",
        "[[ T-1 ]]",
        "[[T-1 |x]]",
        "[[T-0]]",
        "[[T-1@1:61:00]]",
        "[[T-1@4294967296s]]",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    v.push(format!("[[T-1|{}]]", "x".repeat(200)));
    v.push(format!("[[T-1|{}]]", "x".repeat(201)));
    v
}

/// Texts extracted with the default auto-detected prefixes ([`AUTO`]).
fn extract_texts() -> Vec<String> {
    let mut v: Vec<String> = [
        // rule 3: explicit references
        "[[T-205]]",
        "[[t-205]]",
        "[[T-205|the PR comment task]]",
        "[[L-3/run-42]]",
        "[[M-41@01:40]]",
        "[[N-4#b7f3]]",
        "[[stripe:acme:cus_123]]",
        "[[T-1|a|b]]",
        "[[T-1|x]]]",
        "[[[T-1]]]",
        "[[[[T-1]]",
        "[[QQ-9]]",
        "[[P-1]]",
        "[[ T-1 ]]",
        "[[T-0]]",
        "\\[[T-1]]",
        "\\\\[[T-1]]",
        "a\\\\T-5",
        "\\`T-5\\`",
        "\\<ab:T-5>",
        "\\<ab:(T-5)>",
        "\\](T-5)",
        "[[T-1",
        "[[T-1\n]]",
        "[[T-1|a\nb]]",
        "[[nope]]",
        "[[T-1 |x]]",
        "[[T-1|]]",
        "[[]]",
        "`[[T-1]]`",
        "[[T-1]] T-2 [[T-3|x]]",
        // rule 4: bare tokens found
        "T-205",
        "see T-205 now",
        "T-205.",
        "(T-205)",
        "T-205,",
        "T-205:",
        "T-205;",
        "T-205\nT-206",
        "M-41@01:40.",
        "M-41@100s",
        "M-41@100S",
        "M-41@1:02:03",
        "M-41@01:40:",
        "N-4#b7f3,",
        "L-3/run-42.",
        "L-3/Run-42@00:05",
        "**T-5**",
        "\"T-5\"",
        "`T-5",
        "\u{e9} T-5",
        "+T-5",
        "AB-5 and TH-6",
        "T-1, M-2 and N-3.",
        "[see T-5](https://x.example)",
        // rule 4: bare tokens not found
        "P-1",
        "C-3",
        "[T-5]",
        "t-205",
        "T-5.1",
        "T-5:x",
        "AT-5",
        "x-T-5",
        "/T-5",
        ".T-5",
        "@T-5",
        "#T-5",
        ":T-5",
        "_T-5",
        "-T-5",
        "1T-5",
        "\u{e9}T-5",
        "T-5x",
        "T-5_",
        "T-5-",
        "T-5@noon",
        "T-5/",
        "T-5/run-",
        "T-5/run",
        "T-5/1-2",
        "T-5@",
        "T-5#",
        "M-41@01:40x",
        "M-41@01:61",
        "M-41@01:40:50:60",
        "M-41@1:5",
        "N-4#b7f3\u{e9}",
        "T-0",
        "T-0123",
        "T-1234567890123",
        "ABCDE-5",
        "TOOLONG-5",
        "T-",
        "stripe:acme:cus_123",
        // rule 1: code is skipped
        "`T-5`",
        "a `T-5` b",
        "``a `T-5` b``",
        "```\nT-5\n```",
        "~~~\nT-5\n~~~",
        "```\nT-5\n`````",
        "~~~~\nT-5\n~~~~~~",
        "```\nT-5",
        "```rust\nT-5\n```\n",
        "  ```\nT-5\n  ```",
        "   ~~~\nT-5\n~~~",
        "text\n```\nT-5\n```",
        "```\nT-5\n``` trailing text does not close the fence\nT-6",
        "```\nT-5\n```\nT-6",
        "~~~\nT-5\n~~~\n\nT-6 x",
        "```\nT-5\n````\nT-6",
        "`a` T-6",
        "`` ` `` T-6",
        "`a``b` T-6",
        "    ```\nT-6",
        "a ```\nT-6",
        "```\nT-5\n~~~\nT-5\n```\nT-6",
        "~~~\nT-5\n```\nT-5\n~~~\nT-6",
        // rule 2: URLs are skipped
        "<https://x.example/T-5>",
        "<mailto:T-5@x.example>",
        "https://x.example/T-5",
        "HTTPS://x.example/T-5",
        "see https://x.example/a?b=T-5&c=1 now",
        "www.x.example/T-5",
        "[text](https://x.example/T-5)",
        "![T-5](https://x.example/T-5)",
        "[text](https://x.example/a_(T-5)_b)",
        "[text](/relative/T-5 \"title T-6\")",
        "[a](https://x.example/T-6) T-7",
        "<not an autolink> T-6",
        "<a b:c> T-6",
        "[x](unclosed T-6",
        "a/b T-6",
        "http:/x T-6",
        "wwwx.example T-6",
        // no fallback to a shorter candidate
        "M-41@01:61",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    v.push(format!("N-4#{}", "a".repeat(64)));
    v.push(format!("N-4#{}", "a".repeat(65)));
    v.push(format!("T-5/a{}-1", "b".repeat(31)));
    v.push(format!("T-5/a{}-1", "b".repeat(32)));
    v
}

/// Texts extracted with a specific auto-detect list.
fn extract_special() -> Vec<(&'static str, &'static [&'static str])> {
    vec![
        // `[[ T-1 ]]` is not explicit; whether the bare T-1 inside is found depends on T
        ("[[ T-1 ]]", &["M"]),
        ("[[ T-1 ]]", &[]),
        // a prefix without auto-detect is found only when it is switched on
        ("P-1", &["P"]),
        ("see P-1 and T-2", &["P"]),
        ("see P-1 and T-2", &[]),
        ("T-205 [[T-206]]", &[]),
        ("[[P-1|label]]", &[]),
    ]
}

fn array(items: Vec<Json>) -> Json {
    Json::Arr(items)
}

/// The whole document, as the text of the committed file.
#[must_use]
pub fn render() -> String {
    let regex = Json::Obj(vec![
        ("ref", Json::str(REF)),
        ("key_ref", Json::str(KEY_REF)),
        ("external_ref", Json::str(EXTERNAL_REF)),
        ("text_ref", Json::str(TEXT_REF)),
    ]);
    let mut extracts: Vec<Json> = extract_texts()
        .iter()
        .map(|t| extract_vector(t, AUTO))
        .collect();
    extracts.extend(
        extract_special()
            .iter()
            .map(|(t, auto)| extract_vector(t, auto)),
    );
    let doc = Json::Obj(vec![
        ("version", Json::Num(1)),
        ("regex", regex),
        (
            "parse",
            array(parse_inputs().iter().map(|i| parse_vector(i)).collect()),
        ),
        (
            "text",
            array(text_inputs().iter().map(|i| text_vector(i)).collect()),
        ),
        ("extract", array(extracts)),
    ]);
    let mut out = String::new();
    doc.write(&mut out, 0);
    out.push('\n');
    out
}

/// Write the file under the workspace `root`.
///
/// # Errors
/// Fails when the file cannot be written.
pub fn write(root: &Path) -> Result<()> {
    let path = root.join(PATH);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    fs::write(&path, render()).with_context(|| format!("writing {}", path.display()))
}

/// Compare the committed file with a fresh render.
///
/// # Errors
/// The message to show when the file is missing or stale.
pub fn check(root: &Path) -> std::result::Result<(), String> {
    let path = root.join(PATH);
    let fresh = render();
    match fs::read_to_string(&path) {
        Ok(current) if current == fresh => Ok(()),
        Ok(current) => {
            let line = current
                .lines()
                .zip(fresh.lines())
                .position(|(a, b)| a != b)
                .map_or_else(
                    || current.lines().count().min(fresh.lines().count()) + 1,
                    |n| n + 1,
                );
            Err(format!(
                "{PATH} is stale (first difference at line {line}); run `cargo xtask refs-grammar` \
                 and commit the result"
            ))
        }
        Err(e) => Err(format!(
            "{PATH} cannot be read ({e}); run `cargo xtask refs-grammar` and commit the result"
        )),
    }
}

/// Run `refs-grammar` in the workspace of `manifest_path`.
///
/// # Errors
/// Fails when the workspace cannot be loaded or the file cannot be written.
pub fn run(manifest_path: Option<&Path>, check_only: bool) -> Result<i32> {
    let ws = metadata::load(manifest_path)?;
    if check_only {
        return Ok(match check(&ws.root) {
            Ok(()) => {
                println!("refs-grammar: {PATH} is up to date");
                0
            }
            Err(msg) => {
                eprintln!("error: {msg}");
                1
            }
        });
    }
    write(&ws.root)?;
    println!("wrote {PATH}");
    Ok(0)
}
