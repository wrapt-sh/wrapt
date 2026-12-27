//! Parsing and precedence (plan D15, E2): aliases, usage errors, and where the server, the token
//! and the format come from. Needs `WRAPT_TEST_DATABASE_URL` for the cases that call a server.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use rstest::rstest;
use support::{TestServer, env_for, run};
use wrapt_cli::cli::{Auth, Cli, Command, Direction, Refs, Tools};
use wrapt_cli::config::{self, DEFAULT_SERVER, Format};
use wrapt_cli::{Env, MemoryStore, Secret, TokenStore};

fn parse(args: &[&str]) -> Cli {
    Cli::try_parse_from(std::iter::once("harness").chain(args.iter().copied())).unwrap()
}

#[test]
fn login_has_two_spellings() {
    assert!(matches!(
        parse(&["auth", "login", "--no-browser"]).command,
        Command::Auth(Auth::Login(a)) if a.no_browser
    ));
    assert!(matches!(
        parse(&["login"]).command,
        Command::Login(a) if !a.no_browser
    ));
    assert!(matches!(
        parse(&["auth", "logout"]).command,
        Command::Auth(Auth::Logout)
    ));
    assert!(matches!(
        parse(&["auth", "status"]).command,
        Command::Auth(Auth::Status)
    ));
}

#[test]
fn refs_resolve_and_get_take_the_same_arguments() {
    let Command::Get(a) = parse(&["get", "T-1", "N-2"]).command else {
        panic!("get");
    };
    assert_eq!(a.refs, ["T-1", "N-2"]);
    let Command::Refs(Refs::Resolve(a)) = parse(&["refs", "resolve", "T-1"]).command else {
        panic!("refs resolve");
    };
    assert_eq!(a.refs, ["T-1"]);
}

#[test]
fn links_tools_and_api_options() {
    let Command::Links(a) = parse(&[
        "links",
        "T-1",
        "--direction",
        "in",
        "--kind",
        "mentions",
        "--limit",
        "5",
        "--cursor",
        "c1",
    ])
    .command
    else {
        panic!("links");
    };
    assert_eq!(a.reference, "T-1");
    assert_eq!(a.direction, Some(Direction::In));
    assert_eq!(a.kind.as_deref(), Some("mentions"));
    assert_eq!(a.limit, Some(5));
    assert_eq!(a.cursor.as_deref(), Some("c1"));

    assert!(matches!(
        parse(&["tools", "list"]).command,
        Command::Tools(Tools::List)
    ));
    let Command::Tools(Tools::Call(a)) =
        parse(&["tools", "call", "wrapt.whoami", "--args", "{}"]).command
    else {
        panic!("tools call");
    };
    assert_eq!(a.name, "wrapt.whoami");
    assert_eq!(a.args.as_deref(), Some("{}"));

    let Command::Api(a) = parse(&[
        "api",
        "POST",
        "/api/v1/x",
        "--data",
        "{}",
        "--header",
        "A:b",
        "--header",
        "C: d",
    ])
    .command
    else {
        panic!("api");
    };
    assert_eq!((a.method.as_str(), a.path.as_str()), ("POST", "/api/v1/x"));
    assert_eq!(a.headers, ["A:b", "C: d"]);
}

#[test]
fn global_flags_work_before_and_after_the_command() {
    let c = parse(&[
        "--server",
        "http://a.example",
        "--format",
        "ndjson",
        "whoami",
    ]);
    assert_eq!(c.server.as_deref(), Some("http://a.example"));
    assert_eq!(c.format, Some(Format::Ndjson));
    let c = parse(&["auth", "login", "--server", "http://b.example"]);
    assert_eq!(c.server.as_deref(), Some("http://b.example"));
}

#[rstest]
#[case(&[])]
#[case(&["get"])]
#[case(&["links"])]
#[case(&["frobnicate"])]
#[case(&["whoami", "--format", "yaml"])]
#[case(&["tools", "call", "x", "--args", "{}", "--args-file", "f.json"])]
#[case(&["api", "POST", "/x", "--data", "{}", "--data-file", "f.json"])]
#[tokio::test]
async fn usage_errors_exit_2_with_clap_on_stderr(#[case] args: &[&str]) {
    let out = run(args, Env::empty(), &MemoryStore::new()).await;
    assert_eq!(out.code, 2, "{args:?}: {out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        out.stderr.contains("Usage") || out.stderr.contains("error"),
        "{out:?}"
    );
}

#[tokio::test]
async fn help_and_version_exit_0_on_stdout() {
    let out = run(&["--help"], Env::empty(), &MemoryStore::new()).await;
    assert_eq!(out.code, 0);
    assert!(
        out.stdout.contains("whoami") && out.stdout.contains("api"),
        "{out:?}"
    );
    let out = run(&["--version"], Env::empty(), &MemoryStore::new()).await;
    assert_eq!(out.code, 0);
    assert!(out.stdout.starts_with("wrapt "), "{out:?}");
}

#[tokio::test]
async fn bad_arguments_clap_cannot_judge_exit_2() {
    let store = MemoryStore::new();
    let cases: &[&[&str]] = &[
        &["--server", "not a url", "auth", "status"],
        &["--server", "ftp://host.example", "auth", "status"],
        &["tools", "call", "x", "--args", "{nope"],
        &["tools", "call", "x", "--args", "[1]"],
        &[
            "tools",
            "call",
            "x",
            "--args-file",
            "/nonexistent/args.json",
        ],
        &["api", "TRACE", "/x"],
        &["api", "GET", "no-slash"],
        &["api", "GET", "/x", "--header", "novalue"],
        &["api", "POST", "/x", "--data", "{nope"],
    ];
    for args in cases {
        let out = run(args, Env::empty(), &store).await;
        assert_eq!(out.code, 2, "{args:?}: {out:?}");
        assert_eq!(out.error()["code"], "malformed_request", "{args:?}");
    }
    let out = run(
        &["auth", "status"],
        Env::empty().with_var("WRAPT_FORMAT", "yaml"),
        &store,
    )
    .await;
    assert_eq!(out.code, 2, "{out:?}");
}

// ---- precedence ----

#[test]
fn the_server_comes_from_the_flag_then_the_environment_then_the_default() {
    let env = Env::empty();
    assert_eq!(
        config::resolve_server(None, &env).unwrap().origin,
        DEFAULT_SERVER
    );
    let env = Env::empty().with_var("WRAPT_URL", "https://wrapt.example/some/path");
    assert_eq!(
        config::resolve_server(None, &env).unwrap().origin,
        "https://wrapt.example"
    );
    assert_eq!(
        config::resolve_server(Some("http://127.0.0.1:9"), &env)
            .unwrap()
            .origin,
        "http://127.0.0.1:9"
    );
}

#[test]
fn the_format_comes_from_the_flag_then_the_environment_then_the_terminal() {
    let plain = Env::empty();
    assert_eq!(config::resolve_format(None, &plain).unwrap(), Format::Json);
    assert_eq!(
        config::resolve_format(None, &plain.clone().with_tty(true)).unwrap(),
        Format::Table
    );
    let env = plain.with_tty(true).with_var("WRAPT_FORMAT", "ndjson");
    assert_eq!(config::resolve_format(None, &env).unwrap(), Format::Ndjson);
    assert_eq!(
        config::resolve_format(Some(Format::Json), &env).unwrap(),
        Format::Json
    );
}

#[test]
fn the_token_comes_from_the_environment_then_the_store_then_nothing() {
    let server = config::resolve_server(Some("http://127.0.0.1:9"), &Env::empty()).unwrap();
    let store = MemoryStore::new();
    assert!(
        config::resolve_token(&Env::empty(), &store, &server)
            .unwrap()
            .is_none()
    );
    store
        .set(&server.origin, &Secret::new("from-store"))
        .unwrap();
    let got = config::resolve_token(&Env::empty(), &store, &server)
        .unwrap()
        .unwrap();
    assert_eq!(got.expose(), "from-store");
    let env = Env::empty().with_var("WRAPT_TOKEN", "from-env");
    let got = config::resolve_token(&env, &store, &server)
        .unwrap()
        .unwrap();
    assert_eq!(got.expose(), "from-env");
    // An entry for another origin is not used.
    let other = config::resolve_server(Some("http://127.0.0.1:10"), &Env::empty()).unwrap();
    assert!(
        config::resolve_token(&Env::empty(), &store, &other)
            .unwrap()
            .is_none()
    );
}

#[test]
fn debug_output_never_shows_a_token() {
    let env = Env::empty().with_var("WRAPT_TOKEN", "hrn_pat_secret-value");
    assert!(!format!("{env:?}").contains("secret-value"));
    assert!(!format!("{:?}", Secret::new("secret-value")).contains("secret-value"));
}

#[tokio::test]
async fn auth_status_reports_the_resolved_server_and_never_the_token() {
    let store = MemoryStore::new();
    let out = run(
        &["--format", "json", "auth", "status"],
        Env::empty(),
        &store,
    )
    .await;
    assert_eq!(out.code, 0);
    assert_eq!(
        out.json(),
        serde_json::json!({"server": DEFAULT_SERVER, "signed_in": false, "source": null})
    );

    store
        .set("http://127.0.0.1:9", &Secret::new("hrn_pat_do-not-print"))
        .unwrap();
    let args = [
        "--server",
        "http://127.0.0.1:9",
        "--format",
        "json",
        "auth",
        "status",
    ];
    let out = run(&args, Env::empty(), &store).await;
    assert_eq!(out.json()["signed_in"], true);
    assert_eq!(out.json()["source"], "keychain");
    assert!(!out.stdout.contains("do-not-print") && !out.stderr.contains("do-not-print"));

    let env = Env::empty().with_var("WRAPT_TOKEN", "hrn_pat_do-not-print");
    let out = run(&args, env, &MemoryStore::new()).await;
    assert_eq!(out.json()["source"], "environment");
    assert!(!out.stdout.contains("do-not-print"));

    // The table form is a sentence.
    let out = run(
        &[
            "--server",
            "http://127.0.0.1:9",
            "--format",
            "table",
            "auth",
            "status",
        ],
        Env::empty(),
        &store,
    )
    .await;
    assert_eq!(
        out.stdout,
        "http://127.0.0.1:9: signed in (token from keychain)\n"
    );
}

#[tokio::test]
async fn the_token_in_the_environment_beats_the_stored_one_against_a_real_server() {
    let server = TestServer::start().await;
    let good = server.pat(None).await;
    let store = MemoryStore::new();
    store
        .set(&server.url(), &Secret::new(good.token.clone()))
        .unwrap();

    // The store alone works.
    let out = run(&["whoami"], env_for(&server, None), &store).await;
    assert_eq!(out.code, 0, "{out:?}");
    // A bad token in the environment wins over the good stored one.
    let out = run(
        &["whoami"],
        env_for(&server, Some("hrn_pat_not-a-token")),
        &store,
    )
    .await;
    assert_eq!(out.code, 3, "{out:?}");
    // The stored token of another origin is not sent.
    let other = MemoryStore::new();
    other
        .set("http://127.0.0.1:1", &Secret::new(good.token))
        .unwrap();
    let out = run(&["whoami"], env_for(&server, None), &other).await;
    assert_eq!(out.code, 3, "{out:?}");
    server.shutdown().await;
}

#[tokio::test]
async fn the_server_flag_beats_the_environment_against_a_real_server() {
    let server = TestServer::start().await;
    let pat = server.pat(None).await;
    // WRAPT_URL points nowhere; --server points at the server.
    let env = Env::empty()
        .with_var("WRAPT_URL", "http://127.0.0.1:1")
        .with_var("WRAPT_TOKEN", &pat.token);
    let out = run(
        &["--server", &server.url(), "whoami"],
        env.clone(),
        &MemoryStore::new(),
    )
    .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = run(&["whoami"], env, &MemoryStore::new()).await;
    assert_eq!(out.code, 1, "a refused connection: {out:?}");
    server.shutdown().await;
}
