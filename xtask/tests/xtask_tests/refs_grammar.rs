//! `xtask refs-grammar` (KR4 plan D11, T12): the exported vectors, determinism, and the drift check.

#![allow(clippy::expect_used)]

use clap::Parser;
use serde_json::Value;
use xtask::refs_grammar::{self, PATH};
use xtask::{Cli, Command};

fn doc() -> Value {
    serde_json::from_str(&refs_grammar::render()).expect("valid JSON")
}

fn section<'a>(doc: &'a Value, name: &str) -> &'a Vec<Value> {
    doc[name].as_array().expect("array")
}

fn find<'a>(items: &'a [Value], key: &str, value: &str) -> &'a Value {
    items
        .iter()
        .find(|v| v[key] == value)
        .unwrap_or_else(|| panic!("no vector with {key} = {value:?}"))
}

#[test]
fn arguments() {
    let Command::RefsGrammar {
        check,
        manifest_path,
    } = Cli::try_parse_from(["xtask", "refs-grammar"])
        .expect("parses")
        .command
    else {
        panic!("not refs-grammar");
    };
    assert!(!check);
    assert_eq!(manifest_path, None);
    let Command::RefsGrammar { check, .. } =
        Cli::try_parse_from(["xtask", "refs-grammar", "--check"])
            .expect("parses")
            .command
    else {
        panic!("not refs-grammar");
    };
    assert!(check);
}

#[test]
fn the_document_has_the_d11_shape() {
    let d = doc();
    assert_eq!(d["version"], 1);
    for name in ["ref", "key_ref", "external_ref", "text_ref"] {
        assert!(
            d["regex"][name]
                .as_str()
                .is_some_and(|s| s.starts_with('^')),
            "{name}"
        );
    }
    assert_eq!(d["regex"]["ref"], wrapt_core::refs::grammar::REF);
    assert_eq!(d["regex"]["text_ref"], wrapt_core::refs::grammar::TEXT_REF);
    for name in ["parse", "text", "extract"] {
        assert!(section(&d, name).len() > 20, "{name}");
    }
    for v in section(&d, "parse") {
        assert!(v["input"].is_string());
        if v["ok"] == true {
            assert!(v["canonical"].is_string() && v["parts"].is_object(), "{v}");
            assert!(v.get("error").is_none(), "{v}");
        } else {
            assert!(v["error"].is_string(), "{v}");
            assert!(
                v.get("canonical").is_none() && v.get("parts").is_none(),
                "{v}"
            );
        }
    }
    for v in section(&d, "extract") {
        assert!(v["text"].is_string() && v["autodetect"].is_array(), "{v}");
        for f in v["found"].as_array().expect("found") {
            assert!(f["source"].is_string() && f["ref"].is_string(), "{f}");
            assert!(
                f.get("label").is_some() && f["explicit"].is_boolean(),
                "{f}"
            );
        }
    }
}

#[test]
fn parse_vectors_carry_canonical_forms_parts_and_error_names() {
    let d = doc();
    let parse = section(&d, "parse");
    let v = find(parse, "input", "l-3/RUN-42@100s");
    assert_eq!(v["canonical"], "L-3/run-42@01:40");
    assert_eq!(v["parts"]["prefix"], "L");
    assert_eq!(v["parts"]["number"], 3);
    assert_eq!(v["parts"]["child"]["kind"], "run");
    assert_eq!(v["parts"]["child"]["number"], 42);
    assert_eq!(v["parts"]["anchor"]["time"], 100);
    let v = find(parse, "input", "N-4#b7f3");
    assert_eq!(v["parts"]["anchor"]["fragment"], "b7f3");
    let v = find(parse, "input", "STRIPE:Quince:CUS_123");
    assert_eq!(v["canonical"], "stripe:Quince:CUS_123");
    assert_eq!(v["parts"]["external"]["namespace"], "stripe");
    assert_eq!(v["parts"]["external"]["id"], "Quince:CUS_123");
    for (input, error) in [
        ("", "Empty"),
        ("T-", "Number"),
        ("T-0123", "Number"),
        ("TOOLONG-1", "Prefix"),
        ("T-1/run-", "Child"),
        ("T-1@1:61:00", "Time"),
        ("M-41@4294967296s", "Time"),
        ("T-1#", "Fragment"),
        ("stripe:", "ExternalId"),
        ("1abc:def", "Namespace"),
        ("T-1 ", "Trailing"),
        ("nope", "Syntax"),
    ] {
        let v = find(parse, "input", input);
        assert_eq!(
            (&v["ok"], &v["error"]),
            (&Value::Bool(false), &Value::from(error)),
            "{input:?}"
        );
    }
}

#[test]
fn every_adr_and_kr1_boundary_example_is_a_parse_vector() {
    let d = doc();
    let parse = section(&d, "parse");
    for input in [
        "T-205",
        "L-3/run-42",
        "M-41@01:40",
        "M-41@100s",
        "N-4#b7f3",
        "M-41#u-311",
        "stripe:acme:cus_123",
        "t-205",
        "T-0",
        "T-0123",
        "T-1234567890123",
        "TOOLONG-1",
        "T-",
        "-1",
        "T-1@1:61:00",
        "T-1@61",
        "T-1#",
        "M-41@99:59:59",
        "M-41@100:00:00",
        "M-41@360000s",
        "M-41@4294967295s",
        "M-41@4294967296s",
        "T-999999999999",
        "stripe:a/b",
        "stripe:a#frag",
    ] {
        find(parse, "input", input);
    }
    let d360 = find(parse, "input", "M-41@360000s");
    assert_eq!(d360["canonical"], "M-41@100:00:00");
    assert!(
        parse
            .iter()
            .any(|v| v["input"] == format!("T-1#{}", "a".repeat(64)) && v["ok"] == true)
    );
    assert!(
        parse
            .iter()
            .any(|v| v["input"] == format!("T-1#{}", "a".repeat(65)) && v["ok"] == false)
    );
}

#[test]
fn text_vectors_cover_labels() {
    let d = doc();
    let text = section(&d, "text");
    let v = find(text, "input", "[[T-205|the PR comment task]]");
    assert_eq!(
        (&v["ref"], &v["label"]),
        (&Value::from("T-205"), &Value::from("the PR comment task"))
    );
    let v = find(text, "input", "[[t-205|  padded  ]]");
    assert_eq!(v["label"], "padded");
    let v = find(text, "input", "[[T-1|a|b]]");
    assert_eq!(v["label"], "a|b");
    let v = find(text, "input", "[[T-205]]");
    assert!(v.get("label").is_none(), "{v}");
    for bad in [
        "[[T-205|]]",
        "[[T-205|a]]b]]",
        "[[T-205|line\nbreak]]",
        "[[ T-1 ]]",
        "[[]]",
        "T-205",
    ] {
        let v = find(text, "input", bad);
        assert_eq!(v["ok"], false, "{bad:?}");
        assert!(v["error"].is_string(), "{bad:?}");
    }
    assert_eq!(find(text, "input", "[[T-205|]]")["error"], "Text");
}

#[test]
fn extract_vectors_cover_every_d10_rule() {
    let d = doc();
    let ex = section(&d, "extract");
    let found = |text: &str, auto: &[&str]| -> Vec<String> {
        let v = ex
            .iter()
            .find(|v| {
                v["text"] == text
                    && v["autodetect"]
                        .as_array()
                        .expect("array")
                        .iter()
                        .map(|a| a.as_str().expect("str"))
                        .eq(auto.iter().copied())
            })
            .unwrap_or_else(|| panic!("no extract vector for {text:?} with {auto:?}"));
        v["found"]
            .as_array()
            .expect("found")
            .iter()
            .map(|f| f["source"].as_str().expect("source").to_string())
            .collect()
    };
    let auto = ["T", "M", "N", "AB", "TH", "L"];
    // rule 4: found and not found
    for s in ["M-41@01:40.", "N-4#b7f3,", "L-3/run-42."] {
        assert_eq!(found(s, &auto), [s.trim_end_matches(['.', ','])], "{s}");
    }
    for s in [
        "T-5.1",
        "M-41@01:40x",
        "T-5@noon",
        "T-5/run-",
        "T-5/",
        "T-0123",
        "t-205",
        "P-1",
    ] {
        assert_eq!(found(s, &auto), Vec::<String>::new(), "{s}");
    }
    // rule 1 and 2
    assert_eq!(found("`T-5`", &auto), Vec::<String>::new());
    assert_eq!(found("```\nT-5\n```\nT-6", &auto), ["T-6"]);
    assert_eq!(found("https://x.example/T-5", &auto), Vec::<String>::new());
    assert_eq!(found("[a](https://x.example/T-6) T-7", &auto), ["T-7"]);
    // rule 3
    assert_eq!(found("[[t-205]]", &auto), ["[[t-205]]"]);
    assert_eq!(found("\\[[T-1]]", &auto), Vec::<String>::new());
    assert_eq!(found("[[T-1|a|b]]", &auto), ["[[T-1|a|b]]"]);
    // [[ T-1 ]] with and without T auto-detected
    assert_eq!(found("[[ T-1 ]]", &auto), ["T-1"]);
    assert_eq!(found("[[ T-1 ]]", &["M"]), Vec::<String>::new());
    assert_eq!(found("P-1", &["P"]), ["P-1"]);
}

#[test]
fn the_output_is_deterministic_pretty_and_ends_with_a_newline() {
    let a = refs_grammar::render();
    assert_eq!(a, refs_grammar::render());
    assert!(a.ends_with("}\n") && !a.ends_with("\n\n"));
    assert!(
        a.starts_with("{\n  \"version\": 1,\n  \"regex\": {\n"),
        "{}",
        &a[..40]
    );
    // the key order of the plan's shape, not alphabetical
    let at = |s: &str| a.find(s).unwrap_or_else(|| panic!("{s}"));
    assert!(
        at("\"regex\"") < at("\"parse\"")
            && at("\"parse\"") < at("\"text\"")
            && at("\"text\"") < at("\"extract\"")
    );
    assert_eq!(serde_json::from_str::<Value>(&a).expect("json"), doc());
}

#[test]
fn write_then_check_passes_and_a_one_byte_edit_fails_with_a_hint() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let root = dir.path();
    let missing = refs_grammar::check(root).expect_err("no file yet");
    assert!(missing.contains("cargo xtask refs-grammar"), "{missing}");
    refs_grammar::write(root).expect("writes");
    let file = root.join(PATH);
    assert_eq!(
        std::fs::read_to_string(&file).expect("read"),
        refs_grammar::render()
    );
    refs_grammar::check(root).expect("fresh");
    let mut bytes = std::fs::read(&file).expect("read");
    let i = bytes.iter().position(|b| *b == b'T').expect("a T");
    bytes[i] = b'U';
    std::fs::write(&file, bytes).expect("edit");
    let stale = refs_grammar::check(root).expect_err("stale");
    assert!(
        stale.contains("cargo xtask refs-grammar") && stale.contains(PATH),
        "{stale}"
    );
    refs_grammar::write(root).expect("rewrites");
    refs_grammar::check(root).expect("fresh again");
}

#[test]
fn the_committed_file_is_fresh() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    refs_grammar::check(&root).expect("run `cargo xtask refs-grammar`");
}
