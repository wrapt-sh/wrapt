#![allow(clippy::unwrap_used)]

use wrapt_egress_api::host::{Host, HostPattern};
use wrapt_egress_api::lists::{GlobalLists, parse_list};

/// ADR-0055 section 4, verbatim, minus the open items.
const ADR_HOSTS: &[&str] = &[
    "registry.npmjs.org",
    "registry.yarnpkg.com",
    "pypi.org",
    "files.pythonhosted.org",
    "proxy.golang.org",
    "sum.golang.org",
    "index.crates.io",
    "static.crates.io",
    "static.rust-lang.org",
    "repo.packagist.org",
    "repo.maven.apache.org",
    "archive.ubuntu.com",
    "security.ubuntu.com",
    "ghcr.io",
    "pkg-containers.githubusercontent.com",
    "quay.io",
    "public.ecr.aws",
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
    "raw.githubusercontent.com",
    "update.code.visualstudio.com",
];

#[test]
fn builtin_parses_and_holds_every_adr_host() {
    let lists = GlobalLists::builtin();
    for h in ADR_HOSTS {
        let host = Host::parse(h).unwrap();
        assert!(lists.allow.iter().any(|p| p.matches(&host)), "{h}");
    }
    assert!(
        lists
            .allow
            .contains(&HostPattern::parse("*.vscode-cdn.net").unwrap())
    );
    assert!(
        lists
            .allow
            .iter()
            .any(|p| p.matches(&Host::parse("a.vscode-cdn.net").unwrap()))
    );
    assert_eq!(lists.allow.len(), ADR_HOSTS.len() + 1);
}

#[test]
fn builtin_has_no_docker_hub_model_apis_or_open_items() {
    let lists = GlobalLists::builtin();
    for bad in [
        "docker.io",
        "registry-1.docker.io",
        "auth.docker.io",
        "production.cloudflare.docker.com",
        "api.anthropic.com",
        "api.openai.com",
        "chatgpt.com",
        "auth.openai.com",
        "cursor.com",
        "api2.cursor.sh",
    ] {
        let host = Host::parse(bad).unwrap();
        assert!(!lists.allow.iter().any(|p| p.matches(&host)), "{bad}");
    }
}

#[test]
fn deny_list_is_empty_and_docs_list_is_curated() {
    let lists = GlobalLists::builtin();
    assert!(lists.deny.is_empty());
    for d in [
        "doc.rust-lang.org",
        "docs.rs",
        "developer.mozilla.org",
        "nodejs.org",
        "react.dev",
        "www.postgresql.org",
        "docs.python.org",
        "go.dev",
        "docs.github.com",
        "docs.docker.com",
    ] {
        let host = Host::parse(d).unwrap();
        assert!(lists.docs.iter().any(|p| p.matches(&host)), "{d}");
    }
}

#[test]
fn comments_blank_lines_and_duplicates() {
    let got = parse_list(
        "allow",
        "# head\n\n  a.example.com  # trailing\n\t\na.example.com\n*.b.example.com\n",
    )
    .unwrap();
    assert_eq!(got.len(), 2);
}

#[test]
fn a_malformed_line_names_the_list_and_line() {
    let err = parse_list("docs", "ok.example.com\n\n*.com\n").unwrap_err();
    assert_eq!((err.list, err.line), ("docs", 3));
    assert!(err.to_string().contains("docs list, line 3"));
    assert!(GlobalLists::parse("127.0.0.1", "", "").is_err());
}
