//! The committed `testdata/refs-grammar.json` (written by `cargo xtask refs-grammar`) against
//! `wrapt_core::refs`: every parse, text and extract vector is re-checked, and the grammar's
//! regular expressions must match whatever the parser accepts. A hand edit of the file fails here.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use regex::Regex;
use serde_json::{Value, json};
use wrapt_core::refs::{Anchor, Prefix, Ref, RefParseError, TextRef, extract, grammar};

fn doc() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/refs-grammar.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("read vectors")).expect("JSON")
}

fn section<'a>(doc: &'a Value, name: &str) -> &'a [Value] {
    doc[name].as_array().expect("array")
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_else(|| panic!("{key} in {v}"))
}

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

fn parts(r: &Ref) -> Value {
    match r {
        Ref::External(e) => json!({"external": {"namespace": e.namespace(), "id": e.id()}}),
        Ref::Key(k) => {
            let mut p = json!({"prefix": k.key.prefix().as_str(), "number": k.key.number()});
            if let Some(c) = &k.child {
                p["child"] = json!({"kind": c.kind(), "number": c.number()});
            }
            match &k.anchor {
                Some(Anchor::Time(t)) => p["anchor"] = json!({"time": t}),
                Some(Anchor::Fragment(f)) => p["anchor"] = json!({"fragment": f.as_str()}),
                None => {}
            }
            p
        }
    }
}

fn re(doc: &Value, name: &str) -> Regex {
    Regex::new(s(&doc["regex"], name)).expect("regex compiles")
}

#[test]
fn the_regexes_are_the_grammar_constants() {
    let d = doc();
    assert_eq!(d["version"], 1);
    assert_eq!(s(&d["regex"], "ref"), grammar::REF);
    assert_eq!(s(&d["regex"], "key_ref"), grammar::KEY_REF);
    assert_eq!(s(&d["regex"], "external_ref"), grammar::EXTERNAL_REF);
    assert_eq!(s(&d["regex"], "text_ref"), grammar::TEXT_REF);
}

#[test]
fn parse_vectors_match_the_parser() {
    let d = doc();
    let (any, key, external) = (re(&d, "ref"), re(&d, "key_ref"), re(&d, "external_ref"));
    let vectors = section(&d, "parse");
    assert!(!vectors.is_empty());
    for v in vectors {
        let input = s(v, "input");
        match input.parse::<Ref>() {
            Ok(r) => {
                assert_eq!(v["ok"], true, "{input:?}");
                assert_eq!(s(v, "canonical"), r.to_string(), "{input:?}");
                assert_eq!(v["parts"], parts(&r), "{input:?}");
                assert!(v.get("error").is_none(), "{input:?}");
                // the regexes match whatever the parser accepts
                assert!(any.is_match(input), "ref {input:?}");
                let is_key = matches!(r, Ref::Key(_));
                assert_eq!(key.is_match(input), is_key, "key_ref {input:?}");
                assert_eq!(external.is_match(input), !is_key, "external_ref {input:?}");
                // the canonical form is a fixed point
                assert_eq!(s(v, "canonical").parse::<Ref>().unwrap(), r, "{input:?}");
            }
            Err(e) => {
                assert_eq!(v["ok"], false, "{input:?}");
                assert_eq!(s(v, "error"), error_name(&e), "{input:?}");
                assert!(
                    v.get("canonical").is_none() && v.get("parts").is_none(),
                    "{input:?}"
                );
            }
        }
    }
}

#[test]
fn text_vectors_match_the_parser() {
    let d = doc();
    let text_ref = re(&d, "text_ref");
    let vectors = section(&d, "text");
    assert!(!vectors.is_empty());
    for v in vectors {
        let input = s(v, "input");
        match input.parse::<TextRef>() {
            Ok(t) => {
                assert_eq!(v["ok"], true, "{input:?}");
                assert_eq!(s(v, "ref"), t.reference.to_string(), "{input:?}");
                assert_eq!(
                    v.get("label").and_then(Value::as_str),
                    t.label.as_deref(),
                    "{input:?}"
                );
                assert!(text_ref.is_match(input), "text_ref {input:?}");
                assert_eq!(
                    s(v, "ref").parse::<Ref>().unwrap(),
                    t.reference,
                    "{input:?}"
                );
            }
            Err(e) => {
                assert_eq!(v["ok"], false, "{input:?}");
                assert_eq!(s(v, "error"), error_name(&e), "{input:?}");
                assert!(
                    v.get("ref").is_none() && v.get("label").is_none(),
                    "{input:?}"
                );
            }
        }
    }
}

#[test]
fn extract_vectors_match_the_extractor() {
    let d = doc();
    let vectors = section(&d, "extract");
    assert!(!vectors.is_empty());
    for v in vectors {
        let text = s(v, "text");
        let auto: Vec<&str> = v["autodetect"]
            .as_array()
            .expect("autodetect")
            .iter()
            .map(|p| p.as_str().expect("prefix"))
            .collect();
        for p in &auto {
            Prefix::try_new(p).expect("a valid prefix");
        }
        let got: Vec<Value> = extract(text, |p| auto.contains(&p.as_str()))
            .iter()
            .map(|e| {
                json!({
                    "source": &text[e.span.clone()],
                    "ref": e.reference.to_string(),
                    "label": e.label,
                    "explicit": e.explicit,
                })
            })
            .collect();
        assert_eq!(v["found"], Value::Array(got), "{text:?} with {auto:?}");
    }
}
