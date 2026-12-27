//! The demo dataset stays neutral (OS6f, ADR-0120 section 7, ADR-0121): the fixtures of every
//! module's `demo.rs` name no company, product or customer of ours or of the development seed, and
//! every address and domain in them ends in `.example`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

/// Names that must never appear in a demo fixture: the company and its products, and the
/// invented customers and people of the development seed (which are fiction of the dev seed, not
/// of the demo).
const DENY: &[&str] = &[
    "quince",
    "toucan",
    "harbor",
    "cedar",
    "kestrel",
    "tessellate",
    "driftwood",
    "brightline",
    "mosaic",
    "halcyon",
    "larkspur",
    "northwind",
    "quillstack",
    "fernhill",
    "pinecrest",
    "orbital freight",
    "maya",
    "tom becker",
    "sofia reyes",
    "priya nair",
    "elena varga",
    "marcus dale",
];

fn modules_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules")
}

/// `(module, text)` of every module's `impl/src/demo.rs`.
fn demo_files() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(modules_dir()).unwrap() {
        let path = entry.unwrap().path().join("impl/src/demo.rs");
        if path.is_file() {
            let module = path
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                .unwrap()
                .to_string_lossy()
                .into_owned();
            out.push((module, std::fs::read_to_string(&path).unwrap()));
        }
    }
    out.sort();
    out
}

/// Every name the development seed gives a company, read from the CRM seed so a new seed name is
/// denied without editing this test.
fn seed_company_names() -> Vec<String> {
    let text = std::fs::read_to_string(modules_dir().join("crm/impl/src/seed.rs")).unwrap();
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("name: \""))
        .filter_map(|l| l.split('"').next())
        .map(str::to_lowercase)
        .collect()
}

#[test]
fn every_module_has_a_demo_file() {
    let modules: Vec<String> = demo_files().into_iter().map(|(m, _)| m).collect();
    for expected in ["boards", "crm", "loops", "meetings", "notes", "tasks"] {
        assert!(
            modules.iter().any(|m| m == expected),
            "{expected}: {modules:?}"
        );
    }
}

#[test]
fn no_demo_fixture_names_a_company_product_or_customer() {
    let mut deny: Vec<String> = DENY.iter().map(|d| (*d).to_owned()).collect();
    deny.extend(seed_company_names());
    assert!(deny.len() > DENY.len(), "the CRM seed names were read");
    for (module, text) in demo_files() {
        let lower = text.to_lowercase();
        for name in &deny {
            // `maya` and the like must not hide inside a longer word by chance: match whole words.
            let found = lower.match_indices(name.as_str()).any(|(at, _)| {
                let before = lower[..at].chars().next_back();
                let after = lower[at + name.len()..].chars().next();
                !before.is_some_and(char::is_alphanumeric)
                    && !after.is_some_and(char::is_alphanumeric)
            });
            assert!(!found, "{module}/demo.rs names `{name}`");
        }
    }
}

/// The host of every `user@host` address and every `http(s)://host/...` URL in `text`.
fn hosts(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let domain = |s: &str| -> String {
        s.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
            .collect::<String>()
            .trim_end_matches('.')
            .to_owned()
    };
    for (at, _) in text.match_indices('@') {
        out.push(domain(&text[at + 1..]));
    }
    for scheme in ["http://", "https://"] {
        for (at, _) in text.match_indices(scheme) {
            out.push(domain(&text[at + scheme.len()..]));
        }
    }
    out
}

#[test]
fn every_address_and_domain_in_a_demo_fixture_ends_in_example() {
    let mut seen = 0;
    for (module, text) in demo_files() {
        for host in hosts(&text) {
            seen += 1;
            assert!(
                host.ends_with(".example"),
                "{module}/demo.rs has the host `{host}`"
            );
        }
    }
    assert!(seen > 0, "the check found the Meetings addresses");
}
