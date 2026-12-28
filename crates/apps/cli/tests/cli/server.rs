//! `wrapt server up|status|logs|upgrade|down` (plan OS3d T2, T3) against a fake `docker` shell
//! script that records every call (working directory, arguments, the `.env` it was given) and
//! prints canned output, and a small axum listener that stands in for the instance's readiness
//! and version endpoints. Temp homes only; every value is fictional.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use tempfile::TempDir;
use wrapt_cli::{Env, Io, MemoryStore, run_code};

const SCRIPT: &str = r#"#!/bin/sh
D='@DIR@'
envfile=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--env-file" ]; then envfile="$a"; fi
  prev="$a"
done
{
  echo "=== call"
  echo "cwd=$(pwd)"
  echo "args=$*"
  echo "envver=$WRAPT_VERSION"
  if [ -n "$envfile" ] && [ -f "$envfile" ]; then
    echo "--env"
    cat "$envfile"
    echo "--end"
  fi
} >> "$D/log"
key="$1"
if [ "$1" = compose ]; then
  shift
  while [ $# -gt 0 ]; do
    case "$1" in
      --project-directory|-f|--env-file|--profile|-p) shift 2 ;;
      *) break ;;
    esac
  done
  key="$1"
  if [ "$key" = exec ]; then
    key="exec-$3-$4"
    if [ "$5" = move ]; then key="$key-move"; fi
  fi
  if [ "$key" = version ]; then key="compose-version"; fi
  if [ "$key" = config ] && [ "$2" = --format ]; then key="config-json"; fi
  if [ "$key" = up ]; then case " $* " in *" --wait "*) key="up-wait" ;; esac; fi
fi
if [ -f "$D/canned/$key.out" ]; then cat "$D/canned/$key.out"; fi
if [ -f "$D/canned/$key.err" ]; then cat "$D/canned/$key.err" >&2; fi
if [ -f "$D/canned/$key.echoenv" ] && [ -n "$envfile" ]; then cat "$envfile" >&2; fi
code=0
if [ -f "$D/canned/$key.code" ]; then code=$(cat "$D/canned/$key.code"); fi
exit "$code"
"#;

/// One recorded docker call.
#[derive(Debug, Clone)]
struct Call {
    cwd: String,
    args: String,
    envver: String,
    env: String,
}

impl Call {
    /// The arguments after `compose --project-directory X -f X --env-file X`.
    fn sub(&self) -> String {
        let words: Vec<&str> = self.args.split(' ').collect();
        if words.first() == Some(&"compose") && words.get(1) == Some(&"--project-directory") {
            words[7..].join(" ")
        } else {
            self.args.clone()
        }
    }
}

struct Fx {
    dir: TempDir,
    home: PathBuf,
    docker: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("canned")).unwrap();
        std::fs::write(root.join("canned/config-json.out"), CONFIG_JSON).unwrap();
        let docker = root.join("docker");
        std::fs::write(&docker, SCRIPT.replace("@DIR@", root.to_str().unwrap())).unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            home: root.join("home"),
            docker,
            dir,
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn canned(&self, key: &str, ext: &str, text: &str) {
        std::fs::write(
            self.root().join("canned").join(format!("{key}.{ext}")),
            text,
        )
        .unwrap();
    }

    fn env(&self) -> Env {
        Env::empty()
            .with_var("WRAPT_SERVER_HOME", self.home.to_str().unwrap())
            .with_var("WRAPT_DOCKER", self.docker.to_str().unwrap())
            .with_var("WRAPT_SERVER_POLL_MS", "30")
    }

    async fn wp_env(&self, env: Env, args: &[&str], stdin: &str) -> (u8, String, String) {
        let (io, captured) = Io::capture();
        let io = io.with_stdin(stdin.as_bytes().to_vec());
        let argv = std::iter::once("wrapt").chain(args.iter().copied());
        let code = run_code(argv, env, io, &MemoryStore::new()).await;
        (code, captured.stdout(), captured.stderr())
    }

    async fn wp(&self, args: &[&str]) -> (u8, String, String) {
        self.wp_env(self.env(), args, "").await
    }

    fn calls(&self) -> Vec<Call> {
        let text = std::fs::read_to_string(self.root().join("log")).unwrap_or_default();
        text.split("=== call\n")
            .filter(|chunk| !chunk.is_empty())
            .map(|chunk| {
                let field = |name: &str| {
                    chunk
                        .lines()
                        .find_map(|l| l.strip_prefix(&format!("{name}=")))
                        .unwrap_or_default()
                        .to_owned()
                };
                let env = chunk
                    .split_once("--env\n")
                    .and_then(|(_, rest)| rest.split_once("--end"))
                    .map(|(env, _)| env.to_owned())
                    .unwrap_or_default();
                Call {
                    cwd: field("cwd"),
                    args: field("args"),
                    envver: field("envver"),
                    env,
                }
            })
            .collect()
    }

    fn subs(&self) -> Vec<String> {
        self.calls().iter().map(Call::sub).collect()
    }

    fn clear_log(&self) {
        let _ = std::fs::remove_file(self.root().join("log"));
    }

    fn env_text(&self) -> String {
        std::fs::read_to_string(self.home.join(".env")).unwrap()
    }
}

/// Every feature key `wrapt server` generates, in table order (the first is the Revenue archive key).
const KEYS: [&str; 6] = [
    "WRAPT__REVENUE__ARCHIVE__MASTER_KEY",
    "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
    "WRAPT__THREADS__SEAT_KEY",
    "WRAPT__FILES__MEDIA__GRANT_KEY",
    "WRAPT__ANALYTICS__EMAIL_PEPPER",
    "WRAPT__RELOCATION__SEAL_KEY",
];
const SIGNING_KEY: &str = "WRAPT__IDENTITY__TICKETS__SIGNING_KEY";

/// Every generated feature key including the signing key (a quoted one-line PEM).
fn all_keys() -> Vec<&'static str> {
    let mut keys = KEYS.to_vec();
    keys.push(SIGNING_KEY);
    keys
}

/// What Docker Compose makes of a dotenv value: double quotes removed, `\n` a newline.
fn unquote(raw: &str) -> String {
    match raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(inner) => inner.replace("\\n", "\n"),
        None => raw.to_owned(),
    }
}

/// Whether `raw` (the text after `KEY=` in `.env`) is in the format the app accepts for `key`.
fn accepted(key: &str, raw: &str) -> bool {
    use base64::Engine as _;
    use ed25519_dalek::pkcs8::DecodePrivateKey as _;
    let b64x32 = |v: &str| {
        v.len() == 44
            && v.ends_with('=')
            && base64::engine::general_purpose::STANDARD
                .decode(v)
                .is_ok_and(|b| b.len() == 32)
    };
    match key {
        "WRAPT__REVENUE__ARCHIVE__MASTER_KEY"
        | "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY"
        | "WRAPT__THREADS__SEAT_KEY"
        | "WRAPT__ANALYTICS__EMAIL_PEPPER"
        | "WRAPT__RELOCATION__SEAL_KEY" => b64x32(raw),
        "WRAPT__FILES__MEDIA__GRANT_KEY" => {
            raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit())
        }
        SIGNING_KEY => {
            raw.starts_with("\"-----BEGIN PRIVATE KEY-----\\n") // gitleaks:allow
                && raw.ends_with("\\n-----END PRIVATE KEY-----\\n\"")
                && !raw.contains('\n')
                && ed25519_dalek::SigningKey::from_pkcs8_pem(&unquote(raw)).is_ok()
        }
        _ => false,
    }
}

/// A valid value an operator might set by hand (never equal to a generated one).
fn hand_set(key: &str, seed: u8) -> String {
    use base64::Engine as _;
    use ed25519_dalek::pkcs8::EncodePrivateKey as _;
    match key {
        SIGNING_KEY => {
            let pem = ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
                .to_pkcs8_pem(Default::default())
                .unwrap();
            format!("\"{}\"", pem.replace('\n', "\\n"))
        }
        "WRAPT__FILES__MEDIA__GRANT_KEY" => format!("{seed:02x}").repeat(32),
        _ => base64::engine::general_purpose::STANDARD.encode([seed; 32]),
    }
}

/// Every text of a key's value that must never reach the output: the raw `.env` text, the
/// unquoted text and, for the PEM, its base64 body line.
fn leaks(raw: &str) -> Vec<String> {
    let plain = unquote(raw);
    let mut all = vec![raw.to_owned(), plain.clone()];
    all.extend(
        plain
            .lines()
            .filter(|l| !l.starts_with("-----") && !l.is_empty())
            .map(str::to_owned),
    );
    all
}

fn assert_no_leak(env_text: &str, text: &str) {
    for key in all_keys() {
        for secret in leaks(&value(env_text, key)) {
            assert!(!text.contains(&secret), "{key} leaked: {text}");
        }
    }
}

/// `text` without the lines of the feature keys.
fn without_keys(text: &str) -> String {
    text.lines()
        .filter(|l| !all_keys().iter().any(|k| l.starts_with(&format!("{k}="))))
        .map(|l| format!("{l}\n"))
        .collect()
}

fn value(env_text: &str, key: &str) -> String {
    env_text
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")))
        .unwrap_or_default()
        .to_owned()
}

/// The stand-in for the instance: readiness (switchable) and version.
struct Instance {
    port: u16,
    ready: Arc<AtomicBool>,
    /// What `/auth/options` says about instance setup: `pending` (default) or `complete`.
    setup: Arc<std::sync::Mutex<&'static str>>,
}

async fn instance() -> Instance {
    let ready = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&ready);
    let setup = Arc::new(std::sync::Mutex::new("pending"));
    let setup_state = Arc::clone(&setup);
    let app = Router::new()
        .route(
            "/auth/options",
            get(move || {
                let state = *setup_state.lock().unwrap();
                async move { axum::Json(serde_json::json!({"setup": state})) }
            }),
        )
        .route(
            "/api/health/ready",
            get(move || {
                let flag = Arc::clone(&flag);
                async move {
                    if flag.load(Ordering::SeqCst) {
                        StatusCode::OK
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                }
            }),
        )
        .route(
            "/api/v1/version",
            get(|| async { axum::Json(serde_json::json!({"server_version": "9.9.9"})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Instance { port, ready, setup }
}

/// A port nothing listens on.
fn dead_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    addr.port()
}

fn link(port: u16) -> String {
    format!("http://localhost:{port}/setup#token=tok-fictional-1")
}

/// What `docker compose config --format json` prints: the parts the upgrade reads. The image of the
/// web app is mounted as a volume, and `docker compose pull` leaves those out.
const CONFIG_JSON: &str = r#"{
  "name": "workplace",
  "services": {
    "postgres": { "image": "postgres:17.11", "volumes": [
      { "type": "volume", "source": "postgres-data", "target": "/var/lib/postgresql/data" } ] },
    "server": { "image": "registry.example/wrapt:new", "volumes": [
      { "type": "volume", "source": "files-data", "target": "/var/lib/wrapt/files" } ] },
    "volumes-init": { "image": "registry.example/wrapt:new", "volumes": [
      { "type": "image", "source": "registry.example/wrapt-web:new", "target": "/web", "read_only": true } ] }
  }
}"#;

/// A fixture with a ready instance and a first `up` already done at `version`.
async fn running(version: &str) -> (Fx, Instance) {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned("ps", "out", "postgres\nserver\n");
    fx.canned(
        "exec-server-wrapt-server",
        "out",
        &format!("setup link: {}\n", link(inst.port)),
    );
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--port", &port, "--version", version])
        .await;
    assert_eq!(code, 0, "{err}");
    fx.clear_log();
    (fx, inst)
}

// -------------------------------------------------------------------------------------------
// up
// -------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_first_up_writes_the_files_and_calls_docker_in_order() {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned(
        "exec-server-wrapt-server",
        "out",
        &format!("noise\nsetup link: {}\nbye\n", link(inst.port)),
    );
    // Run from a directory that has nothing to do with the home.
    let elsewhere = tempfile::tempdir().unwrap();
    let before = std::env::current_dir().unwrap();
    std::env::set_current_dir(elsewhere.path()).unwrap();
    let port = inst.port.to_string();
    let (code, out, err) = fx.wp(&["server", "up", "--port", &port]).await;
    std::env::set_current_dir(before).unwrap();
    assert_eq!(code, 0, "{err}");

    // The files and their modes.
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&fx.home), 0o700);
    assert_eq!(mode(&fx.home.join(".env")), 0o600);
    assert!(fx.home.join("extra.env").is_file());
    assert_eq!(
        std::fs::read_to_string(fx.home.join("extra.env"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    assert_eq!(
        std::fs::read(fx.home.join("compose.selfhost.yaml")).unwrap(),
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../compose.selfhost.yaml"
        ))
        .unwrap(),
        "the embedded Compose file is the repository file"
    );

    // Three distinct generated secrets, and the version, port and URL.
    let env = fx.env_text();
    let pg = value(&env, "WRAPT_PG_PASSWORD");
    let pepper = value(&env, "WRAPT__PRIVACY__PEPPER");
    let key = value(&env, "WRAPT__IDENTITY__PROVIDER_SECRET_KEY");
    assert_eq!(pg.len(), 48);
    assert!(pepper.len() >= 43 && key.len() >= 43);
    assert!(pg != pepper && pepper != key && pg != key);
    // Every feature key: in the format the app accepts, distinct from each other and the rest.
    let mut seen = vec![pg.clone(), pepper.clone(), key.clone()];
    for k in all_keys() {
        let raw = value(&env, k);
        assert!(accepted(k, &raw), "{k}={raw}");
        assert!(!seen.contains(&raw), "{k} repeats another secret");
        seen.push(raw);
    }
    assert_eq!(value(&env, "WRAPT_VERSION"), wrapt_cli::VERSION);
    assert_eq!(value(&env, "WRAPT_PORT"), port);
    assert_eq!(
        value(&env, "WRAPT_PUBLIC_URL"),
        format!("http://localhost:{port}")
    );

    // The calls: cwd, absolute paths, order.
    let calls = fx.calls();
    let home = fx.home.to_str().unwrap();
    for call in &calls {
        assert_eq!(
            Path::new(&call.cwd).canonicalize().unwrap(),
            fx.home.canonicalize().unwrap(),
            "{}",
            call.args
        );
    }
    let compose: Vec<&Call> = calls
        .iter()
        .filter(|c| c.args.starts_with("compose --project-directory"))
        .collect();
    for call in &compose {
        assert!(
            call.args.starts_with(&format!(
                "compose --project-directory {home} -f {home}/compose.selfhost.yaml --env-file {home}/.env "
            )),
            "{}",
            call.args
        );
    }
    let subs: Vec<String> = compose.iter().map(|c| c.sub()).collect();
    assert_eq!(
        subs,
        [
            "config --quiet",
            "up -d --wait --wait-timeout 120 postgres",
            "exec -T postgres wrapt-pg-roles provision",
            "exec -T postgres wrapt-pg-roles verify",
            "up -d",
            "exec -T server wrapt-server setup-token"
        ]
    );

    // The output: URL and link, no secret.
    assert!(out.contains(&format!("http://localhost:{port}")), "{out}");
    assert!(
        out.contains(&format!("setup link: {}", link(inst.port))),
        "{out}"
    );
    // The code under the link is the link's token (OV1b D3).
    assert!(
        out.contains(&format!(
            "setup link: {}\nsetup code: tok-fictional-1\n",
            link(inst.port)
        )),
        "{out}"
    );
    for secret in [&pg, &pepper, &key] {
        assert!(!out.contains(secret.as_str()) && !err.contains(secret.as_str()));
    }
    assert_no_leak(&env, &out);
    assert_no_leak(&env, &err);
}

#[tokio::test]
async fn a_second_up_changes_nothing_and_generates_nothing() {
    let (fx, inst) = running("1.0.0").await;
    let first = fx.env_text();
    let compose_before = std::fs::read(fx.home.join("compose.selfhost.yaml")).unwrap();
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--port", &port, "--version", "1.0.0"])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(fx.env_text(), first);
    assert_eq!(
        std::fs::read(fx.home.join("compose.selfhost.yaml")).unwrap(),
        compose_before
    );
    // Without flags the existing values stand too, even the version.
    let (code, _, _) = fx.wp(&["server", "up"]).await;
    assert_eq!(code, 0);
    assert_eq!(fx.env_text(), first);
}

#[tokio::test]
async fn an_old_env_keeps_its_values_and_gains_a_missing_key() {
    let fx = Fx::new();
    let inst = instance().await;
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(
        fx.home.join(".env"),
        "WRAPT_PG_PASSWORD=keep-this-one\nWRAPT__PRIVACY__PEPPER=old-pepper\n",
    )
    .unwrap();
    let port = inst.port.to_string();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    assert_eq!(value(&env, "WRAPT_PG_PASSWORD"), "keep-this-one");
    assert_eq!(value(&env, "WRAPT__PRIVACY__PEPPER"), "old-pepper");
    assert!(value(&env, "WRAPT__IDENTITY__PROVIDER_SECRET_KEY").len() >= 43);
    for k in all_keys() {
        assert!(accepted(k, &value(&env, k)), "{k} in {env}");
    }
}

#[tokio::test]
async fn an_old_env_gains_only_the_feature_keys_and_a_second_up_keeps_them() {
    let (fx, inst) = running("1.0.0").await;
    let with_keys = fx.env_text();
    // An `.env` written before the keys existed: every other line, comments included, stays.
    let old = without_keys(&with_keys) + "# my own note\nMY_SETTING=kept\n";
    std::fs::write(fx.home.join(".env"), &old).unwrap();
    let port = inst.port.to_string();
    let args = ["server", "up", "--port", &port, "--version", "1.0.0"];
    let (code, out, err) = fx.wp(&args).await;
    assert_eq!(code, 0, "{err}");
    let after = fx.env_text();
    for k in all_keys() {
        let new = value(&after, k);
        assert!(accepted(k, &new), "{k} in {after}");
        assert_ne!(
            new,
            value(&with_keys, k),
            "{k}: a fresh key, the old one was gone"
        );
    }
    assert_eq!(without_keys(&after), old, "no other line changed");
    assert_no_leak(&after, &out);
    assert_no_leak(&after, &err);
    // Never overwritten once set.
    assert_eq!(fx.wp(&args).await.0, 0);
    assert_eq!(fx.env_text(), after);
}

#[tokio::test]
async fn feature_keys_set_in_extra_env_are_adopted_not_replaced() {
    let fx = Fx::new();
    let inst = instance().await;
    // An operator who set the keys by hand in `extra.env` (the only place an older stack read them).
    let mut extra = String::from("# mine\n");
    for (i, k) in all_keys().into_iter().enumerate() {
        extra.push_str(&format!(
            "{k}={}\n",
            hand_set(k, 40 + u8::try_from(i).unwrap())
        ));
    }
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(fx.home.join("extra.env"), &extra).unwrap();
    let port = inst.port.to_string();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    for (i, k) in all_keys().into_iter().enumerate() {
        assert_eq!(
            value(&env, k),
            hand_set(k, 40 + u8::try_from(i).unwrap()),
            "{k}: the same key reaches the server"
        );
    }
    assert_eq!(
        std::fs::read_to_string(fx.home.join("extra.env")).unwrap(),
        extra
    );
}

#[tokio::test]
async fn a_multi_line_pem_in_extra_env_is_adopted_as_one_valid_env_line() {
    let fx = Fx::new();
    let inst = instance().await;
    // The signing key written the usual way: a double-quoted value that spans lines.
    let pem = unquote(&hand_set(SIGNING_KEY, 41));
    let extra = format!("# mine\n{SIGNING_KEY}=\"{pem}\"\nOTHER=1\n");
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(fx.home.join("extra.env"), &extra).unwrap();
    let port = inst.port.to_string();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    let raw = value(&fx.env_text(), SIGNING_KEY);
    assert!(accepted(SIGNING_KEY, &raw), "one quoted line: {raw}");
    assert_eq!(unquote(&raw), pem, "the same PEM reaches the server");
    assert_eq!(
        std::fs::read_to_string(fx.home.join("extra.env")).unwrap(),
        extra
    );
}

#[tokio::test]
async fn dotenv_spellings_in_extra_env_are_adopted_not_replaced() {
    let fx = Fx::new();
    let inst = instance().await;
    let seat = hand_set("WRAPT__THREADS__SEAT_KEY", 42);
    let grant = hand_set("WRAPT__FILES__MEDIA__GRANT_KEY", 43);
    let master = hand_set("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", 44);
    let pepper = hand_set("WRAPT__ANALYTICS__EMAIL_PEPPER", 45);
    let seal = hand_set("WRAPT__RELOCATION__SEAL_KEY", 46);
    let extra = format!(
        "WRAPT__THREADS__SEAT_KEY = {seat}\nexport WRAPT__FILES__MEDIA__GRANT_KEY={grant}\n\
WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY='{master}'\nWRAPT__ANALYTICS__EMAIL_PEPPER={pepper} # mine\n\
WRAPT__RELOCATION__SEAL_KEY=\"{seal}\"\n"
    );
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(fx.home.join("extra.env"), &extra).unwrap();
    let port = inst.port.to_string();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    assert_eq!(value(&env, "WRAPT__THREADS__SEAT_KEY"), seat);
    assert_eq!(value(&env, "WRAPT__FILES__MEDIA__GRANT_KEY"), grant);
    assert_eq!(value(&env, "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY"), master);
    assert_eq!(value(&env, "WRAPT__ANALYTICS__EMAIL_PEPPER"), pepper);
    assert_eq!(value(&env, "WRAPT__RELOCATION__SEAL_KEY"), seal);
    assert_eq!(
        std::fs::read_to_string(fx.home.join("extra.env")).unwrap(),
        extra
    );
}

#[tokio::test]
async fn an_adopted_single_quoted_or_commented_value_is_scrubbed_from_a_failed_restart() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    std::fs::write(fx.home.join(".env"), without_keys(&fx.env_text())).unwrap();
    let seat = hand_set("WRAPT__THREADS__SEAT_KEY", 46);
    let grant = hand_set("WRAPT__FILES__MEDIA__GRANT_KEY", 47);
    let extra = format!(
        "WRAPT__THREADS__SEAT_KEY='{seat}'\nWRAPT__FILES__MEDIA__GRANT_KEY={grant} # note\n"
    );
    std::fs::write(fx.home.join("extra.env"), &extra).unwrap();
    // The failing restart prints the values unquoted, in its last lines.
    fx.canned(
        "up",
        "err",
        &format!(
            "first safe line\nsecond safe line\nthird safe line\nseat is {seat}\ngrant is {grant}\n"
        ),
    );
    fx.canned("up", "code", "1");
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains("third safe line"),
        "the echo reached the scrubber: {err}"
    );
    for secret in [&seat, &grant] {
        assert!(
            !out.contains(secret.as_str()) && !err.contains(secret.as_str()),
            "{err}"
        );
    }
}

#[tokio::test]
async fn a_stack_with_an_older_compose_file_gets_the_keys_through_extra_env() {
    let (fx, inst) = running("1.0.0").await;
    let port = inst.port.to_string();
    // The Compose file of a release from before the keys: it never forwards the variables.
    let old: String = std::fs::read_to_string(fx.home.join("compose.selfhost.yaml"))
        .unwrap()
        .lines()
        .filter(|l| !all_keys().iter().any(|k| l.contains(k)))
        .map(|l| format!("{l}\n"))
        .collect();
    for k in all_keys() {
        assert!(!old.contains(k));
    }
    std::fs::write(fx.home.join("compose.selfhost.yaml"), &old).unwrap();
    std::fs::write(fx.home.join(".env"), without_keys(&fx.env_text())).unwrap();
    let extra_before = std::fs::read_to_string(fx.home.join("extra.env")).unwrap();

    let args = ["server", "up", "--port", &port, "--version", "1.0.0"];
    assert_eq!(fx.wp(&args).await.0, 0);
    let env = fx.env_text();
    let lines: String = all_keys()
        .iter()
        .map(|k| format!("{k}={}\n", value(&env, k)))
        .collect();
    for k in all_keys() {
        assert!(accepted(k, &value(&env, k)), "{k}");
    }
    let extra = std::fs::read_to_string(fx.home.join("extra.env")).unwrap();
    assert_eq!(extra, format!("{extra_before}{lines}"));
    assert_eq!(
        std::fs::metadata(fx.home.join("extra.env"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    // Once is enough.
    assert_eq!(fx.wp(&args).await.0, 0);
    assert_eq!(
        std::fs::read_to_string(fx.home.join("extra.env")).unwrap(),
        extra
    );
    // A current Compose file forwards them from `.env`: nothing is added to `extra.env`.
}

#[tokio::test]
async fn an_old_compose_file_is_untouched_by_up_and_adopted_by_upgrade() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    let compose_path = fx.home.join("compose.selfhost.yaml");
    let old: String = std::fs::read_to_string(&compose_path)
        .unwrap()
        .lines()
        .filter(|l| !l.contains("wrapt-db-roles"))
        .map(|l| format!("{l}\n"))
        .collect();
    let strip = |text: &str| -> String {
        text.lines()
            .filter(|l| {
                !l.starts_with("WRAPT_PG_APP_PASSWORD=")
                    && !l.starts_with("WRAPT_PG_MIGRATOR_PASSWORD=")
            })
            .map(|l| format!("{l}\n"))
            .collect()
    };
    std::fs::write(&compose_path, &old).unwrap();
    std::fs::write(fx.home.join(".env"), strip(&fx.env_text())).unwrap();

    // `up` adds neither keys nor provisioning calls, and keeps the file.
    let (code, _, err) = fx.wp(&["server", "up", "--version", "1.0.0"]).await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    for k in ["WRAPT_PG_APP_PASSWORD", "WRAPT_PG_MIGRATOR_PASSWORD"] {
        assert!(!env.contains(k), "{k} was added by up");
    }
    assert!(
        fx.subs()
            .iter()
            .all(|s| !s.contains("wrapt-pg-roles") && !s.contains("--wait"))
    );
    assert_eq!(std::fs::read_to_string(&compose_path).unwrap(), old);
    fx.clear_log();

    // `upgrade` saves the old file, writes the new one and the keys, and provisions.
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("compose.selfhost.yaml.before-roles"), "{err}");
    assert_eq!(
        std::fs::read_to_string(fx.home.join("compose.selfhost.yaml.before-roles")).unwrap(),
        old
    );
    assert!(
        std::fs::read_to_string(&compose_path)
            .unwrap()
            .contains("# wrapt-db-roles: 1")
    );
    let env = fx.env_text();
    let app = value(&env, "WRAPT_PG_APP_PASSWORD");
    let migrator = value(&env, "WRAPT_PG_MIGRATOR_PASSWORD");
    assert_eq!((app.len(), migrator.len()), (48, 48));
    assert_ne!(app, migrator);
    assert!(
        fx.subs()
            .iter()
            .any(|s| s.ends_with("wrapt-pg-roles verify"))
    );
    assert!(
        fx.calls()
            .iter()
            .all(|c| !c.args.contains(&app) && !c.args.contains(&migrator))
    );
}

#[tokio::test]
async fn upgrade_never_echoes_the_new_feature_keys_when_the_restart_fails() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    std::fs::write(fx.home.join(".env"), without_keys(&fx.env_text())).unwrap();
    // The failing `up -d` prints the whole `.env` it was given on stderr.
    fx.canned("up", "echoenv", "");
    fx.canned("up", "code", "1");
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 1, "{err}");
    let env = fx.env_text();
    for k in all_keys() {
        assert!(
            accepted(k, &value(&env, k)),
            "{k}: written before the restart"
        );
    }
    assert!(err.contains("docker compose up -d` failed"), "{err}");
    assert_no_leak(&env, &out);
    assert_no_leak(&env, &err);
}

#[tokio::test]
async fn empty_feature_keys_are_filled() {
    let (fx, inst) = running("1.0.0").await;
    let port = inst.port.to_string();
    let mut set = fx.env_text();
    for k in all_keys() {
        set = set.replace(&format!("{k}={}", value(&set, k)), &format!("{k}="));
    }
    std::fs::write(fx.home.join(".env"), &set).unwrap();
    let (code, _, err) = fx
        .wp(&["server", "up", "--port", &port, "--version", "1.0.0"])
        .await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    for k in all_keys() {
        assert!(accepted(k, &value(&env, k)), "{k}");
    }
}

#[tokio::test]
async fn the_port_flag_sets_the_url_and_the_link_port() {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned(
        "exec-server-wrapt-server",
        "out",
        &format!("setup link: {}\n", link(inst.port)),
    );
    let port = inst.port.to_string();
    let (code, out, _) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0);
    assert!(out.contains(&format!("url: http://localhost:{port}")));
    assert!(out.contains(&format!("localhost:{port}/setup#token=")));
    assert_eq!(value(&fx.env_text(), "WRAPT_PORT"), port);
}

#[tokio::test]
async fn a_readiness_timeout_is_exit_1_with_the_hint() {
    let fx = Fx::new();
    let port = dead_port().to_string();
    let (code, out, err) = fx
        .wp(&["server", "up", "--port", &port, "--timeout", "1"])
        .await;
    assert_eq!(code, 1);
    assert!(err.contains("not ready after 1 s"), "{err}");
    assert!(err.contains("wrapt server logs"), "{err}");
    assert!(!out.contains("setup link"));
    assert!(!fx.subs().iter().any(|s| s.contains("setup-token")));
}

#[tokio::test]
async fn a_failing_setup_command_prints_the_url_only() {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned("exec-server-wrapt-server", "code", "1");
    fx.canned("exec-server-wrapt-server", "err", "no such command\n");
    let port = inst.port.to_string();
    let (code, out, _) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0);
    assert!(
        out.contains(&format!("url: http://localhost:{port}")),
        "{out}"
    );
    assert!(!out.contains("/setup#token="), "{out}");
    assert!(out.contains("Sign in there"));
}

#[tokio::test]
async fn output_without_a_link_prints_the_url_only() {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned(
        "exec-server-wrapt-server",
        "out",
        "setup is already complete\n",
    );
    let port = inst.port.to_string();
    let (code, out, _) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0);
    assert!(!out.contains("setup link"));
}

#[tokio::test]
async fn a_bad_url_is_exit_2_and_writes_nothing() {
    let fx = Fx::new();
    let (code, _, err) = fx
        .wp(&["server", "up", "--url", "http://example.invalid"])
        .await;
    assert_eq!(code, 2);
    assert!(err.contains("--url"), "{err}");
    assert!(!fx.home.exists());
    assert!(fx.calls().is_empty());
}

#[tokio::test]
async fn an_https_url_is_accepted_and_stored() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, out, err) = fx
        .wp(&[
            "server",
            "up",
            "--port",
            &port,
            "--url",
            "https://wp.example/",
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&fx.env_text(), "WRAPT_PUBLIC_URL"),
        "https://wp.example"
    );
    assert!(out.contains("url: https://wp.example"));
}

#[tokio::test]
async fn a_later_port_keeps_a_custom_public_url_and_follows_a_local_one() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&[
            "server",
            "up",
            "--port",
            &port,
            "--url",
            "https://wp.example",
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&fx.env_text(), "WRAPT_PUBLIC_URL"),
        "https://wp.example",
        "a custom URL is not rewritten by --port"
    );
    // A localhost URL follows the published port.
    let env = fx.env_text().replace(
        "WRAPT_PUBLIC_URL=https://wp.example",
        "WRAPT_PUBLIC_URL=http://127.0.0.1:1",
    );
    std::fs::write(fx.home.join(".env"), env).unwrap();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&fx.env_text(), "WRAPT_PUBLIC_URL"),
        format!("http://localhost:{port}")
    );
}

#[tokio::test]
async fn a_missing_docker_program_is_exit_1_with_the_hint() {
    let fx = Fx::new();
    let env = fx
        .env()
        .with_var("WRAPT_DOCKER", "/nonexistent/docker-for-wp-tests");
    let (code, _, err) = fx
        .wp_env(env, &["server", "up", "--port", "18080"], "")
        .await;
    assert_eq!(code, 1);
    assert!(err.contains("install Docker or set WRAPT_DOCKER"), "{err}");
}

#[tokio::test]
async fn a_compose_config_failure_names_the_requirements() {
    let fx = Fx::new();
    fx.canned("config", "code", "1");
    fx.canned("config", "err", "unknown field image volume\n");
    let (code, _, err) = fx.wp(&["server", "up", "--port", "18080"]).await;
    assert_eq!(code, 1);
    assert!(err.contains("Docker Engine 28"), "{err}");
    assert!(err.contains("containerd"), "{err}");
    assert!(err.contains("Compose 2.35"), "{err}");
    assert!(!fx.subs().iter().any(|s| s == "up -d"));
}

#[tokio::test]
async fn an_old_engine_or_compose_is_only_a_warning() {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned("info", "out", "Storage Driver: overlay2\n");
    fx.canned("compose-version", "out", "2.34.0\n");
    let port = inst.port.to_string();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("containerd"), "{err}");
    assert!(err.contains("2.35"), "{err}");

    let fx = Fx::new();
    fx.canned("info", "out", "driver-type: io.containerd.snapshotter.v1\n");
    fx.canned("compose-version", "out", "2.36.0\n");
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("warning"), "{err}");
}

#[tokio::test]
async fn a_failing_up_never_echoes_a_secret_from_docker_stderr() {
    let fx = Fx::new();
    // The first run creates .env, the fake then repeats the real password on its stderr.
    let inst = instance().await;
    let port = inst.port.to_string();
    assert_eq!(fx.wp(&["server", "up", "--port", &port]).await.0, 0);
    let pg = value(&fx.env_text(), "WRAPT_PG_PASSWORD");
    fx.canned("up", "code", "1");
    fx.canned(
        "up",
        "err",
        &format!("postgres://wrapt:{pg}@postgres failed\nport is already allocated\n"),
    );
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 1);
    assert!(err.contains("docker compose up -d"), "{err}");
    assert!(err.contains("port is already allocated"), "{err}");
    assert!(!err.contains(&pg), "{err}");
}

// -------------------------------------------------------------------------------------------
// status, logs
// -------------------------------------------------------------------------------------------

#[tokio::test]
async fn status_ready_prints_the_version() {
    let (fx, _inst) = running("1.0.0").await;
    let (code, out, err) = fx.wp(&["server", "status"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("ready: yes"), "{out}");
    assert!(out.contains("version: 9.9.9"), "{out}");
    assert_eq!(fx.subs(), ["ps"]);
}

#[tokio::test]
async fn status_not_ready_is_exit_1() {
    let (fx, inst) = running("1.0.0").await;
    inst.ready.store(false, Ordering::SeqCst);
    let (code, out, _) = fx.wp(&["server", "status"]).await;
    assert_eq!(code, 1);
    assert!(out.contains("ready: no"), "{out}");
    assert!(!out.contains("version:"));
}

#[tokio::test]
async fn status_without_a_stack_is_exit_1() {
    let fx = Fx::new();
    let (code, _, err) = fx.wp(&["server", "status"]).await;
    assert_eq!(code, 1);
    assert!(err.contains("wrapt server up"), "{err}");
}

#[tokio::test]
async fn logs_forward_the_service_follow_and_tail() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("logs", "out", "line one\nline two\n");
    let (code, out, err) = fx
        .wp(&["server", "logs", "server", "--follow", "--tail", "5"])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "line one\nline two\n");
    assert_eq!(fx.subs(), ["logs --follow --tail 5 server"]);
    fx.clear_log();
    assert_eq!(fx.wp(&["server", "logs"]).await.0, 0);
    assert_eq!(fx.subs(), ["logs"]);
}

#[tokio::test]
async fn logs_never_print_a_line_holding_a_secret() {
    let (fx, _inst) = running("1.0.0").await;
    let pg = value(&fx.env_text(), "WRAPT_PG_PASSWORD");
    fx.canned("logs", "out", &format!("ok\nconnecting with {pg}\nfine\n"));
    let (_, out, _) = fx.wp(&["server", "logs"]).await;
    assert_eq!(out, "ok\nfine\n");
}

// -------------------------------------------------------------------------------------------
// upgrade
// -------------------------------------------------------------------------------------------

fn backups(fx: &Fx) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(fx.home.join("backups"))
        .map(|d| {
            d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[tokio::test]
async fn upgrade_backs_up_first_then_pulls_writes_the_version_and_restarts() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        fx.subs(),
        [
            "ps --status running --services",
            "exec -T postgres pg_dump -U workplace -d workplace --format=custom",
            "exec -T postgres pg_dumpall -U workplace --globals-only",
            "pull",
            "config --format json",
            "pull registry.example/wrapt-web:new",
            "up -d --wait --wait-timeout 120 postgres",
            "exec -T postgres wrapt-pg-roles provision",
            "exec -T postgres wrapt-pg-roles verify",
            "up -d",
        ]
    );
    let calls = fx.calls();
    for call in &calls[3..5] {
        assert_eq!(call.envver, "1.1.0", "pull sees the target version");
        assert_eq!(
            value(&call.env, "WRAPT_VERSION"),
            "1.0.0",
            ".env is unchanged during the pull"
        );
    }
    assert_eq!(
        value(&calls[9].env, "WRAPT_VERSION"),
        "1.1.0",
        ".env is written before up"
    );
    assert_eq!(value(&fx.env_text(), "WRAPT_VERSION"), "1.1.0");
    // The password is never on a command line.
    let pg = value(&fx.env_text(), "WRAPT_PG_PASSWORD");
    assert!(calls.iter().all(|c| !c.args.contains(&pg)));

    // The dump.
    let names = backups(&fx);
    assert_eq!(names.len(), 2, "{names:?}");
    let globals = names.iter().find(|n| n.ends_with(".globals.sql")).unwrap();
    let gpath = fx.home.join("backups").join(globals);
    assert_eq!(
        std::fs::read_to_string(&gpath).unwrap(),
        "CREATE ROLE fictional_role;\n"
    );
    assert_eq!(
        std::fs::metadata(&gpath).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let name = names.iter().find(|n| n.ends_with(".dump")).unwrap();
    assert_eq!(
        globals,
        &format!("{}.globals.sql", name.trim_end_matches(".dump"))
    );
    assert!(
        name.starts_with("wrapt-") && name.ends_with("-v1.0.0.dump"),
        "{name}"
    );
    let stamp = &name["wrapt-".len()..name.len() - "-v1.0.0.dump".len()];
    assert_eq!(stamp.len(), 16, "{stamp}");
    assert!(stamp.ends_with('Z') && stamp.as_bytes()[8] == b'T');
    let path = fx.home.join("backups").join(name);
    assert_eq!(std::fs::read(&path).unwrap(), b"PGDMP-fictional-dump-bytes");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(fx.home.join("backups"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(out.contains("1.0.0") && out.contains("1.1.0"), "{out}");
}

#[tokio::test]
async fn upgrade_adds_missing_feature_keys_before_it_restarts() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    let before = without_keys(&fx.env_text());
    std::fs::write(fx.home.join(".env"), &before).unwrap();
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    let calls = fx.calls();
    let up = calls.last().unwrap();
    let after = fx.env_text();
    for k in all_keys() {
        assert!(accepted(k, &value(&up.env, k)), "{k}: up sees the key");
        assert_eq!(value(&after, k), value(&up.env, k));
    }
    let others: String = without_keys(&after)
        .lines()
        .filter(|l| !l.starts_with("WRAPT_VERSION="))
        .map(|l| format!("{l}\n"))
        .collect();
    let expected: String = before
        .lines()
        .filter(|l| !l.starts_with("WRAPT_VERSION="))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_eq!(others, expected, "no other line changed");
}

#[tokio::test]
async fn upgrade_adopts_a_feature_key_from_extra_env() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    std::fs::write(fx.home.join(".env"), without_keys(&fx.env_text())).unwrap();
    let extra = format!("{SIGNING_KEY}={}\n", hand_set(SIGNING_KEY, 77));
    std::fs::write(fx.home.join("extra.env"), &extra).unwrap();
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&fx.env_text(), SIGNING_KEY),
        hand_set(SIGNING_KEY, 77)
    );
    assert_eq!(
        std::fs::read_to_string(fx.home.join("extra.env")).unwrap(),
        extra
    );
}

#[tokio::test]
async fn a_failing_pg_dump_stops_before_the_pull() {
    let (fx, _inst) = running("1.0.0").await;
    let env_before = fx.env_text();
    fx.canned("exec-postgres-pg_dump", "out", "partial bytes");
    fx.canned("exec-postgres-pg_dump", "code", "1");
    fx.canned(
        "exec-postgres-pg_dump",
        "err",
        "pg_dump: connection failed\n",
    );
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 1);
    assert!(err.contains("pg_dump"), "{err}");
    assert!(!fx.subs().iter().any(|s| s == "pull" || s == "up -d"));
    assert_eq!(fx.env_text(), env_before);
    assert!(backups(&fx).is_empty(), "{:?}", backups(&fx));
}

#[tokio::test]
async fn failing_or_empty_globals_stop_before_the_pull_and_leave_no_files() {
    for failure in ["code", "empty"] {
        let (fx, _inst) = running("1.0.0").await;
        let env_before = fx.env_text();
        fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
        if failure == "code" {
            fx.canned("exec-postgres-pg_dumpall", "out", "partial");
            fx.canned("exec-postgres-pg_dumpall", "code", "1");
            fx.canned("exec-postgres-pg_dumpall", "err", "pg_dumpall: failed\n");
        }
        let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
        assert_eq!(code, 1, "{failure}");
        assert!(err.contains("pg_dumpall"), "{err}");
        assert!(!fx.subs().iter().any(|s| s == "pull" || s == "up -d"));
        assert_eq!(fx.env_text(), env_before);
        assert!(backups(&fx).is_empty(), "{failure}: {:?}", backups(&fx));
    }
}

#[tokio::test]
async fn an_empty_dump_counts_as_a_failure() {
    let (fx, _inst) = running("1.0.0").await;
    let env_before = fx.env_text();
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 1);
    assert!(err.contains("empty"), "{err}");
    assert!(!fx.subs().iter().any(|s| s == "pull"));
    assert_eq!(fx.env_text(), env_before);
    assert!(backups(&fx).is_empty());
}

#[tokio::test]
async fn a_pull_failure_leaves_env_alone_and_keeps_the_dump() {
    let (fx, _inst) = running("1.0.0").await;
    let env_before = fx.env_text();
    fx.canned("exec-postgres-pg_dump", "out", "dump");
    fx.canned("exec-postgres-pg_dumpall", "out", "CREATE ROLE r;\n");
    fx.canned("pull", "code", "1");
    fx.canned("pull", "err", "manifest unknown\n");
    let (code, _, err) = fx
        .wp(&["server", "upgrade", "--version", "9.9.9-missing"])
        .await;
    assert_eq!(code, 1);
    assert!(err.contains("docker compose pull"), "{err}");
    assert!(
        err.contains("Nothing has changed: 1.0.0 keeps running"),
        "{err}"
    );
    assert_eq!(fx.env_text(), env_before);
    assert!(!fx.subs().iter().any(|s| s == "up -d"));
    assert_eq!(backups(&fx).len(), 2);
}

/// `docker compose pull` does not fetch the web app, which is mounted. Without a pull of its
/// own a missing web image showed only at the restart, after the new version was written down.
#[tokio::test]
async fn a_missing_web_image_stops_the_upgrade_before_anything_changes() {
    let (fx, _inst) = running("1.0.0").await;
    let env_before = fx.env_text();
    fx.canned("exec-postgres-pg_dump", "out", "dump");
    fx.canned("exec-postgres-pg_dumpall", "out", "CREATE ROLE r;\n");
    // `docker pull <image>`, not `docker compose pull`: the fake keys it by its first word too, so
    // only the call for the web image may fail.
    std::fs::write(
        &fx.docker,
        SCRIPT.replace("@DIR@", fx.root().to_str().unwrap()).replace(
            "exit \"$code\"",
            "if [ \"$1 $2\" = \"pull registry.example/wrapt-web:new\" ]; then echo 'denied' >&2; exit 1; fi\nexit \"$code\"",
        ),
    )
    .unwrap();
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 1);
    assert!(
        err.contains("registry.example/wrapt-web:new") && err.contains("denied"),
        "{err}"
    );
    assert!(
        err.contains("Nothing has changed: 1.0.0 keeps running"),
        "{err}"
    );
    assert_eq!(fx.env_text(), env_before);
    assert!(
        !fx.subs().iter().any(|s| s.starts_with("up")),
        "{:?}",
        fx.subs()
    );
}

/// The logins are created before the restart, so when that fails the old server still runs on
/// unchanged data. Telling the person to drop the database would be the wrong advice.
#[tokio::test]
async fn a_failure_before_the_restart_does_not_ask_for_a_restore() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "dump");
    fx.canned("exec-postgres-pg_dumpall", "out", "CREATE ROLE r;\n");
    fx.canned("exec-postgres-wrapt-pg-roles", "code", "1");
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 1);
    assert!(
        err.contains("1.0.0 keeps running") && err.contains("wrapt server upgrade"),
        "{err}"
    );
    assert!(!err.contains("dropdb"), "{err}");
    assert!(!fx.subs().iter().any(|s| s == "up -d"));

    // The version that runs is still the one written down, so a second try knows it: when that one
    // does not come up, its steps lead back to 1.0.0. The new passwords stay.
    let env = fx.env_text();
    assert_eq!(value(&env, "WRAPT_VERSION"), "1.0.0");
    let password = value(&env, "WRAPT_PG_APP_PASSWORD");
    assert!(!password.is_empty());
    std::fs::remove_file(fx.root().join("canned/exec-postgres-wrapt-pg-roles.code")).unwrap();
    fx.canned("up", "code", "1");
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 1);
    assert!(err.contains("from 1.0.0 to 1.1.0"), "{err}");
    assert!(err.contains("Set WRAPT_VERSION back to 1.0.0"), "{err}");
    assert_eq!(value(&fx.env_text(), "WRAPT_PG_APP_PASSWORD"), password);
}

/// An older server refuses a newer database, so going back is a restore and never an upgrade. It is
/// what a person gets who runs `wrapt server upgrade` with an old `wrapt`.
#[tokio::test]
async fn an_older_version_is_refused_before_anything_happens() {
    let (fx, _inst) = running("1.10.0").await;
    for older in ["1.9.0", "1.10.0-rc.1"] {
        let (code, _, err) = fx.wp(&["server", "upgrade", "--version", older]).await;
        assert_eq!(code, 2, "{older}: {err}");
        assert!(
            err.contains(older) && err.contains("1.10.0") && err.contains("newest `wrapt`"),
            "{err}"
        );
        assert!(fx.calls().is_empty(), "{:?}", fx.subs());
    }
}

/// Running the upgrade to the same version again is allowed (it repairs), but it says that there
/// was nothing newer, and why.
#[tokio::test]
async fn the_same_version_says_that_a_newer_one_needs_a_newer_wrapt() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "dump");
    fx.canned("exec-postgres-pg_dumpall", "out", "CREATE ROLE r;\n");
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.0.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains("upgraded:"), "{out}");
    assert!(
        out.contains("version: 1.0.0 (as before)") && out.contains("newer `wrapt`"),
        "{out}"
    );
}

#[tokio::test]
async fn a_readiness_failure_keeps_the_dump_and_prints_the_restore_steps() {
    let (fx, inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "dump");
    fx.canned("exec-postgres-pg_dumpall", "out", "CREATE ROLE r;\n");
    inst.ready.store(false, Ordering::SeqCst);
    let (code, _, err) = fx
        .wp(&["server", "upgrade", "--version", "1.1.0", "--timeout", "1"])
        .await;
    assert_eq!(code, 1);
    assert_eq!(
        value(&fx.env_text(), "WRAPT_VERSION"),
        "1.1.0",
        ".env stays at the new version"
    );
    let names = backups(&fx);
    assert_eq!(names.len(), 2);
    let dump_name = names.iter().find(|n| n.ends_with(".dump")).unwrap();
    let dump = fx.home.join("backups").join(dump_name);
    let globals = fx
        .home
        .join("backups")
        .join(names.iter().find(|n| n.ends_with(".globals.sql")).unwrap());
    assert!(
        err.contains(dump.to_str().unwrap()),
        "names the dump: {err}"
    );
    let at = |needle: &str| {
        err.find(needle)
            .unwrap_or_else(|| panic!("{needle} missing in {err}"))
    };
    assert!(
        err.contains(globals.to_str().unwrap()),
        "names the globals: {err}"
    );
    assert!(!err.contains("--clean"), "{err}");
    assert!(at("stop server") < at("up -d postgres"));
    assert!(at("up -d postgres") < at("dropdb"));
    assert!(at("dropdb") < at("createdb"));
    assert!(at("createdb") < at("psql"));
    assert!(at("psql") < at("pg_restore"));
    assert!(at("pg_restore") < at("--exit-on-error"));
    assert!(at("--exit-on-error") < at("WRAPT_VERSION back to 1.0.0"));
    assert!(at("WRAPT_VERSION back to 1.0.0") < at("wrapt-server migrate"));
    assert!(at("wrapt-server migrate") < at("privacy restore-tombstones"));
    assert!(at("privacy restore-tombstones") < at("wrapt server up"));
    let pg = value(&fx.env_text(), "WRAPT_PG_PASSWORD");
    assert!(!err.contains(&pg));
    // No automatic rollback: nothing ran after `up -d`.
    assert_eq!(fx.subs().last().map(String::as_str), Some("up -d"));
}

#[tokio::test]
async fn upgrade_needs_a_running_postgres() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("ps", "out", "server\n");
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 1);
    assert!(err.contains("wrapt server up"), "{err}");
    assert_eq!(fx.subs(), ["ps --status running --services"]);
}

#[tokio::test]
async fn upgrade_needs_an_env_file() {
    let fx = Fx::new();
    let (code, _, err) = fx.wp(&["server", "upgrade"]).await;
    assert_eq!(code, 1);
    assert!(err.contains(".env"), "{err}");
    assert!(fx.calls().is_empty());
}

// -------------------------------------------------------------------------------------------
// down
// -------------------------------------------------------------------------------------------

#[tokio::test]
async fn down_never_passes_volumes_and_keeps_the_files() {
    let (fx, _inst) = running("1.0.0").await;
    std::fs::create_dir_all(fx.home.join("backups")).unwrap();
    std::fs::write(fx.home.join("backups/keep.dump"), "x").unwrap();
    let (code, _, err) = fx.wp(&["server", "down"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(fx.subs(), ["down"]);
    assert!(fx.home.join("backups/keep.dump").is_file());
    assert!(fx.home.join(".env").is_file());
}

#[tokio::test]
async fn delete_data_without_confirmation_is_exit_2_and_calls_nothing() {
    let (fx, _inst) = running("1.0.0").await;
    for stdin in ["", "yes\n", "Wrapt please\n"] {
        let (code, _, err) = fx
            .wp_env(fx.env(), &["server", "down", "--delete-data"], stdin)
            .await;
        assert_eq!(code, 2, "{err}");
    }
    assert!(fx.calls().is_empty());
}

#[tokio::test]
async fn delete_data_with_yes_or_the_typed_word_passes_volumes() {
    let (fx, _inst) = running("1.0.0").await;
    std::fs::create_dir_all(fx.home.join("backups")).unwrap();
    std::fs::write(fx.home.join("backups/keep.dump"), "x").unwrap();
    let (code, _, err) = fx.wp(&["server", "down", "--delete-data", "--yes"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(fx.subs(), ["down --volumes"]);
    fx.clear_log();
    let (code, _, err) = fx
        .wp_env(fx.env(), &["server", "down", "--delete-data"], "wrapt\n")
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(fx.subs(), ["down --volumes"]);
    assert!(fx.home.join("backups/keep.dump").is_file());
    assert!(fx.home.join(".env").is_file());
    assert!(fx.home.join("compose.selfhost.yaml").is_file());
}

#[tokio::test]
async fn yes_alone_is_a_usage_error() {
    let fx = Fx::new();
    let (code, _, _) = fx.wp(&["server", "down", "--yes"]).await;
    assert_eq!(code, 2);
    assert!(fx.calls().is_empty());
}

#[tokio::test]
async fn the_help_lists_the_server_commands() {
    let fx = Fx::new();
    let (code, out, _) = fx.wp(&["server", "--help"]).await;
    assert_eq!(code, 0);
    for word in ["up", "status", "logs", "upgrade", "down"] {
        assert!(out.contains(word), "{word}: {out}");
    }
    let (code, out, _) = fx.wp(&["server", "up", "--help"]).await;
    assert_eq!(code, 0);
    assert!(out.contains("--with-garage"), "{out}");
    assert!(out.contains("--with-clickhouse"), "{out}");
    assert!(out.contains("--with-analytics"), "{out}");
}

// -------------------------------------------------------------------------------------------
// up --with-garage (OS3d-3, plan D2 and D4)
// -------------------------------------------------------------------------------------------

const GARAGE_SECRET_KEYS: [&str; 4] = [
    "WRAPT_GARAGE_RPC_SECRET",
    "WRAPT_GARAGE_ADMIN_TOKEN",
    "WRAPT_GARAGE_ACCESS_KEY",
    "WRAPT_GARAGE_SECRET_KEY",
];

fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A fixture with a ready instance and the first `up --with-garage` done.
async fn garage_stack() -> (Fx, Instance) {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned("ps", "out", "postgres\nserver\ngarage\n");
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--with-garage", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
    fx.clear_log();
    (fx, inst)
}

fn garage_env(fx: &Fx) -> String {
    std::fs::read_to_string(fx.home.join("garage.env")).unwrap()
}

#[tokio::test]
async fn with_garage_generates_the_keys_and_writes_the_settings_and_garage_env() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, out, err) = fx
        .wp(&["server", "up", "--with-garage", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();

    let access = value(&env, "WRAPT_GARAGE_ACCESS_KEY");
    let secret = value(&env, "WRAPT_GARAGE_SECRET_KEY");
    let rpc = value(&env, "WRAPT_GARAGE_RPC_SECRET");
    let admin = value(&env, "WRAPT_GARAGE_ADMIN_TOKEN");
    assert!(access.starts_with("GK") && access.len() == 26, "{access}");
    assert!(access[2..].chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(secret.len(), 64);
    assert_eq!(rpc.len(), 64);
    assert!(
        secret
            .chars()
            .chain(rpc.chars())
            .all(|c| c.is_ascii_hexdigit())
    );
    assert_ne!(secret, rpc);
    assert_eq!(admin.len(), 44, "base64 of 32 bytes: {admin}");
    assert_eq!(value(&env, "WRAPT_FILES_BACKEND"), "s3");
    assert_eq!(value(&env, "COMPOSE_PROFILES"), "garage");
    assert_eq!(value(&env, "WRAPT_FILES_UPSTREAM"), "garage:3900");

    // garage.env: private, the seven settings, no interpolation, the same key pair as `.env`.
    let path = fx.home.join("garage.env");
    assert_eq!(mode_of(&path), 0o600);
    let text = garage_env(&fx);
    assert!(!text.contains("${"), "{text}");
    assert_eq!(
        value(&text, "WRAPT__FILES__S3__ENDPOINT"),
        "http://garage:3900"
    );
    assert_eq!(
        value(&text, "WRAPT__FILES__S3__PUBLIC_ENDPOINT"),
        "http://localhost:3900"
    );
    assert_eq!(value(&text, "WRAPT__FILES__S3__REGION"), "garage");
    assert_eq!(value(&text, "WRAPT__FILES__S3__FORCE_PATH_STYLE"), "true");
    assert_eq!(value(&text, "WRAPT__FILES__S3__ACCESS_KEY_ID"), access);
    assert_eq!(value(&text, "WRAPT__FILES__S3__SECRET_ACCESS_KEY"), secret);
    assert_eq!(value(&text, "WRAPT__FILES__CREATE_BUCKETS"), "true");
    assert_eq!(
        text.lines().filter(|l| l.contains('=')).count(),
        7,
        "{text}"
    );

    // The other settings stay as they are, and nothing secret is printed.
    assert_eq!(value(&env, "WRAPT_GARAGE_URL"), "http://localhost:3900");
    assert_eq!(
        value(&env, "WRAPT_PUBLIC_URL"),
        format!("http://localhost:{port}"),
        "the garage URL is independent of --port"
    );
    for secret in [&access, &secret, &rpc, &admin] {
        assert!(!out.contains(secret.as_str()) && !err.contains(secret.as_str()));
    }
}

#[tokio::test]
async fn a_repeat_with_garage_keeps_the_keys_and_rewrites_garage_env_after_a_url_change() {
    let (fx, inst) = garage_stack().await;
    let first = fx.env_text();
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--with-garage", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        fx.env_text(),
        first,
        "the repeat generates and changes nothing"
    );

    // The person edits the garage URL in .env; the next up (with or without the flag) follows it.
    std::fs::write(
        fx.home.join(".env"),
        first.replace(
            "WRAPT_GARAGE_URL=http://localhost:3900",
            "WRAPT_GARAGE_URL=https://files.example",
        ),
    )
    .unwrap();
    std::fs::write(fx.home.join("garage.env"), "stale\n").unwrap();
    let (code, _, err) = fx.wp(&["server", "up"]).await;
    assert_eq!(code, 0, "{err}");
    let text = garage_env(&fx);
    assert_eq!(
        value(&text, "WRAPT__FILES__S3__PUBLIC_ENDPOINT"),
        "https://files.example"
    );
    assert!(!text.contains("stale"));
    assert_eq!(mode_of(&fx.home.join("garage.env")), 0o600);
    for key in GARAGE_SECRET_KEYS {
        assert_eq!(value(&fx.env_text(), key), value(&first, key), "{key}");
    }
}

#[tokio::test]
async fn a_repeat_run_keeps_other_profiles_and_does_not_duplicate_garage() {
    let (fx, _inst) = garage_stack().await;
    let env = fx.env_text();
    std::fs::write(
        fx.home.join(".env"),
        env.replace(
            "COMPOSE_PROFILES=garage",
            "COMPOSE_PROFILES=caddy, garage ,clickhouse",
        ),
    )
    .unwrap();
    let (code, _, err) = fx.wp(&["server", "up", "--with-garage"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&fx.env_text(), "COMPOSE_PROFILES"),
        "caddy, garage ,clickhouse",
        "an existing list with garage in it is left alone"
    );
}

#[tokio::test]
async fn without_the_flag_nothing_of_garage_is_written() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    assert!(!fx.home.join("garage.env").exists());
    assert_eq!(value(&env, "WRAPT_FILES_BACKEND"), "local");
    assert_eq!(value(&env, "COMPOSE_PROFILES"), "");
    assert_eq!(value(&env, "WRAPT_FILES_UPSTREAM"), "server:8090");
    for key in GARAGE_SECRET_KEYS {
        assert_eq!(value(&env, key), "", "{key}");
    }
}

/// Everything under the home, as a sorted list of relative paths.
fn tree(home: &Path) -> Vec<String> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            out.push(path.strip_prefix(base).unwrap().display().to_string());
            if path.is_dir() {
                walk(&path, base, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(home, home, &mut out);
    out.sort();
    out
}

#[tokio::test]
async fn an_existing_local_instance_is_refused_before_any_write() {
    let (fx, _inst) = running("1.0.0").await;
    let env = fx.env_text();
    let before = tree(&fx.home);
    let (code, _, err) = fx.wp(&["server", "up", "--with-garage"]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--with-garage"), "{err}");
    assert!(err.contains("new stack"), "{err}");
    assert_eq!(fx.env_text(), env);
    assert_eq!(tree(&fx.home), before);
    assert!(fx.calls().is_empty(), "docker is not called");
}

#[tokio::test]
async fn an_old_saved_compose_file_without_garage_is_refused_and_nothing_is_created() {
    let fx = Fx::new();
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(
        fx.home.join("compose.selfhost.yaml"),
        "name: wrapt\nservices:\n  server:\n    image: x:1\n",
    )
    .unwrap();
    let before = tree(&fx.home);
    let (code, _, err) = fx.wp(&["server", "up", "--with-garage"]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("compose.selfhost.yaml"), "{err}");
    assert!(err.contains("move"), "{err}");
    assert_eq!(tree(&fx.home), before);
    assert!(fx.calls().is_empty());
}

#[tokio::test]
async fn external_s3_in_extra_env_is_refused_and_nothing_is_created() {
    let fx = Fx::new();
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(
        fx.home.join("extra.env"),
        "# s3\nWRAPT__FILES__S3__ENDPOINT=https://s3.example\n",
    )
    .unwrap();
    let before = tree(&fx.home);
    let (code, _, err) = fx.wp(&["server", "up", "--with-garage"]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("extra.env"), "{err}");
    assert!(err.contains("S3"), "{err}");
    assert_eq!(tree(&fx.home), before);
    assert!(fx.calls().is_empty());

    // A commented line does not count.
    std::fs::write(
        fx.home.join("extra.env"),
        "# WRAPT__FILES__S3__ENDPOINT=https://s3.example\n",
    )
    .unwrap();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--with-garage", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
}

#[tokio::test]
async fn an_s3_backend_without_garage_keys_is_refused_before_any_write() {
    let fx = Fx::new();
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(
        fx.home.join(".env"),
        "WRAPT_FILES_BACKEND=s3\nWRAPT_PG_PASSWORD=keep-this-one\n",
    )
    .unwrap();
    let before = tree(&fx.home);
    let (code, _, err) = fx.wp(&["server", "up", "--with-garage"]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("s3"), "{err}");
    assert_eq!(tree(&fx.home), before);
    assert_eq!(
        std::fs::read_to_string(fx.home.join(".env")).unwrap(),
        "WRAPT_FILES_BACKEND=s3\nWRAPT_PG_PASSWORD=keep-this-one\n"
    );
    assert!(fx.calls().is_empty());
}

#[tokio::test]
async fn a_failing_up_never_echoes_a_garage_secret() {
    let (fx, inst) = garage_stack().await;
    let env = fx.env_text();
    let secret = value(&env, "WRAPT_GARAGE_SECRET_KEY");
    let rpc = value(&env, "WRAPT_GARAGE_RPC_SECRET");
    fx.canned("up", "code", "1");
    fx.canned(
        "up",
        "err",
        &format!("garage {secret} rejected\nrpc {rpc}\nport is already allocated\n"),
    );
    let port = inst.port.to_string();
    let (code, out, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 1);
    assert!(err.contains("port is already allocated"), "{err}");
    for secret in [&secret, &rpc] {
        assert!(
            !err.contains(secret.as_str()) && !out.contains(secret.as_str()),
            "{err}"
        );
    }
}

#[tokio::test]
async fn down_on_a_garage_stack_needs_no_flag_and_the_profile_is_in_env() {
    let (fx, _inst) = garage_stack().await;
    let (code, _, err) = fx.wp(&["server", "down", "--delete-data", "--yes"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(fx.subs(), ["down --volumes"]);
    // Compose reads COMPOSE_PROFILES from the `--env-file` it is given, so the call sees garage.
    let call = &fx.calls()[0];
    assert!(
        call.env.lines().any(|l| l == "COMPOSE_PROFILES=garage"),
        "{}",
        call.env
    );
    assert!(
        fx.home.join("garage.env").is_file(),
        "down keeps the settings"
    );
}

// -------------------------------------------------------------------------------------------
// up --with-clickhouse
// -------------------------------------------------------------------------------------------

fn clickhouse_env(fx: &Fx) -> String {
    std::fs::read_to_string(fx.home.join("clickhouse.env")).unwrap()
}

/// A fixture with a ready instance and the first `up --with-clickhouse` done.
async fn clickhouse_stack() -> (Fx, Instance) {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned("ps", "out", "postgres\nserver\nclickhouse\n");
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--with-clickhouse", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
    fx.clear_log();
    (fx, inst)
}

#[tokio::test]
async fn with_clickhouse_generates_the_password_turns_the_profile_on_and_writes_clickhouse_env() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, out, err) = fx
        .wp(&["server", "up", "--with-clickhouse", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    let password = value(&env, "WRAPT_CH_PASSWORD");
    assert_eq!(password.len(), 48, "24 random bytes as hex: {password}");
    assert!(password.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(password, value(&env, "WRAPT_PG_PASSWORD"));
    assert_eq!(value(&env, "COMPOSE_PROFILES"), "clickhouse");

    let path = fx.home.join("clickhouse.env");
    assert_eq!(mode_of(&path), 0o600);
    let text = clickhouse_env(&fx);
    assert!(!text.contains("${"), "{text}");
    assert_eq!(
        value(&text, "WRAPT__CLICKHOUSE__URL"),
        "http://clickhouse:8123"
    );
    assert_eq!(
        value(&text, "WRAPT__CLICKHOUSE__USER"),
        value(&env, "WRAPT_CH_USER"),
        "the user the clickhouse service creates"
    );
    assert_eq!(value(&text, "WRAPT__CLICKHOUSE__PASSWORD"), password);
    assert_eq!(
        text.lines().filter(|l| l.contains('=')).count(),
        3,
        "{text}"
    );
    assert!(!out.contains(&password) && !err.contains(&password));
}

#[tokio::test]
async fn a_repeat_with_clickhouse_keeps_the_password_and_rewrites_clickhouse_env() {
    let (fx, inst) = clickhouse_stack().await;
    let password = value(&fx.env_text(), "WRAPT_CH_PASSWORD");
    std::fs::write(fx.home.join("clickhouse.env"), "stale\n").unwrap();
    let port = inst.port.to_string();
    // With or without the flag: the profile is on.
    for args in [
        vec!["server", "up", "--with-clickhouse", "--port", &port],
        vec!["server", "up", "--port", &port],
    ] {
        std::fs::write(fx.home.join("clickhouse.env"), "stale\n").unwrap();
        let (code, _, err) = fx.wp(&args).await;
        assert_eq!(code, 0, "{err}");
        let env = fx.env_text();
        assert_eq!(value(&env, "WRAPT_CH_PASSWORD"), password);
        assert_eq!(value(&env, "COMPOSE_PROFILES"), "clickhouse");
        let text = clickhouse_env(&fx);
        assert_eq!(value(&text, "WRAPT__CLICKHOUSE__PASSWORD"), password);
        assert_eq!(mode_of(&fx.home.join("clickhouse.env")), 0o600);
    }
    // A changed user in `.env` is followed.
    let env = fx
        .env_text()
        .replace("WRAPT_CH_USER=workplace", "WRAPT_CH_USER=analytics");
    std::fs::write(fx.home.join(".env"), env).unwrap();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&clickhouse_env(&fx), "WRAPT__CLICKHOUSE__USER"),
        "analytics"
    );
}

#[tokio::test]
async fn with_clickhouse_keeps_other_profiles_and_works_next_to_garage() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&[
            "server",
            "up",
            "--with-garage",
            "--with-clickhouse",
            "--port",
            &port,
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&fx.env_text(), "COMPOSE_PROFILES"),
        "garage,clickhouse"
    );
    assert!(fx.home.join("garage.env").is_file());
    assert!(fx.home.join("clickhouse.env").is_file());
    // A list the person wrote keeps its order and its spelling.
    let env = fx.env_text().replace(
        "COMPOSE_PROFILES=garage,clickhouse",
        "COMPOSE_PROFILES=caddy, clickhouse ,garage",
    );
    std::fs::write(fx.home.join(".env"), env).unwrap();
    let (code, _, err) = fx.wp(&["server", "up", "--with-clickhouse"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&fx.env_text(), "COMPOSE_PROFILES"),
        "caddy, clickhouse ,garage"
    );
}

#[tokio::test]
async fn without_the_flag_nothing_of_clickhouse_is_written() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    assert!(!fx.home.join("clickhouse.env").exists());
    assert_eq!(value(&env, "WRAPT_CH_PASSWORD"), "");
    assert_eq!(value(&env, "COMPOSE_PROFILES"), "");
}

#[tokio::test]
async fn an_existing_password_is_kept_under_the_new_and_the_older_name() {
    for (line, name) in [
        ("WRAPT_CH_PASSWORD=hand-set-password", "new"),
        ("WORKPLACE_CH_PASSWORD=hand-set-password", "older"),
    ] {
        let fx = Fx::new();
        let inst = instance().await;
        std::fs::create_dir_all(&fx.home).unwrap();
        std::fs::write(fx.home.join(".env"), format!("{line}\n")).unwrap();
        let port = inst.port.to_string();
        let (code, out, err) = fx
            .wp(&["server", "up", "--with-clickhouse", "--port", &port])
            .await;
        assert_eq!(code, 0, "{name}: {err}");
        assert_eq!(
            value(&fx.env_text(), "WRAPT_CH_PASSWORD"),
            "hand-set-password",
            "{name}"
        );
        assert_eq!(
            value(&clickhouse_env(&fx), "WRAPT__CLICKHOUSE__PASSWORD"),
            "hand-set-password",
            "{name}"
        );
        assert!(!out.contains("hand-set-password") && !err.contains("hand-set-password"));
    }
}

#[tokio::test]
async fn a_hand_set_clickhouse_profile_without_the_flag_gets_no_file_and_no_new_password() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    let env = format!(
        "{}COMPOSE_PROFILES=clickhouse\n",
        fx.env_text()
            .replace("WRAPT_CH_PASSWORD=", "WRAPT_CH_PASSWORD=by-hand")
    );
    std::fs::write(fx.home.join(".env"), &env).unwrap();
    std::fs::write(
        fx.home.join("extra.env"),
        "WRAPT__CLICKHOUSE__URL=http://clickhouse:8123\nWRAPT__CLICKHOUSE__USER=workplace\n\
         WRAPT__CLICKHOUSE__PASSWORD=by-hand\n",
    )
    .unwrap();
    let (code, _, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    assert!(!fx.home.join("clickhouse.env").exists());
    assert_eq!(value(&fx.env_text(), "WRAPT_CH_PASSWORD"), "by-hand");
    assert_eq!(value(&fx.env_text(), "COMPOSE_PROFILES"), "clickhouse");
    assert!(
        std::fs::read_to_string(fx.home.join("extra.env"))
            .unwrap()
            .contains("WRAPT__CLICKHOUSE__PASSWORD=by-hand")
    );
}

#[tokio::test]
async fn with_clickhouse_leaves_extra_env_alone_and_clickhouse_env_is_loaded_after_it() {
    let fx = Fx::new();
    let inst = instance().await;
    let extra = "WRAPT__CLICKHOUSE__URL=http://elsewhere.example:8123\n";
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(fx.home.join("extra.env"), extra).unwrap();
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--with-clickhouse", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(fx.home.join("extra.env")).unwrap(),
        extra
    );
    assert_eq!(
        value(&clickhouse_env(&fx), "WRAPT__CLICKHOUSE__URL"),
        "http://clickhouse:8123"
    );
}

#[tokio::test]
async fn upgrade_keeps_the_clickhouse_profile_the_password_and_the_file() {
    let (fx, _inst) = clickhouse_stack().await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    let before = fx.env_text();
    let file = clickhouse_env(&fx);
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    let after = fx.env_text();
    assert_eq!(
        value(&after, "WRAPT_CH_PASSWORD"),
        value(&before, "WRAPT_CH_PASSWORD")
    );
    assert_eq!(value(&after, "COMPOSE_PROFILES"), "clickhouse");
    assert_eq!(clickhouse_env(&fx), file);
    let up = fx.calls().into_iter().last().unwrap();
    assert!(
        up.env.lines().any(|l| l == "COMPOSE_PROFILES=clickhouse"),
        "{}",
        up.env
    );
}

// -------------------------------------------------------------------------------------------
// up --with-analytics (ADR-0133)
// -------------------------------------------------------------------------------------------

fn analytics_env(fx: &Fx) -> String {
    std::fs::read_to_string(fx.home.join("analytics.env")).unwrap()
}

/// A fixture with a ready instance and the first `up --with-analytics` done.
async fn analytics_stack() -> (Fx, Instance) {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned("ps", "out", "postgres\nserver\nclickhouse\nrevenue-dbt\n");
    let port = inst.port.to_string();
    let (code, out, err) = fx
        .wp(&["server", "up", "--with-analytics", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_no_analytics_leak(&fx, &[&out, &err]);
    fx.clear_log();
    (fx, inst)
}

/// The two secrets `--with-analytics` makes are there, and in none of `texts`.
fn assert_no_analytics_leak(fx: &Fx, texts: &[&str]) {
    let env = fx.env_text();
    for key in ["WRAPT_DBT_TOKEN", "WRAPT_COLLECT_POLICY_KEY"] {
        let secret = value(&env, key);
        assert!(!secret.is_empty(), "{key} is missing");
        assert!(!all_text(texts).contains(&secret), "{key} leaked");
    }
}

/// The stack as the release before the collector left it: `analytics.env` holds the three revenue
/// settings, `.env` no signing key.
fn before_the_collector(fx: &Fx) {
    let without = |path: PathBuf, drop: &str| {
        let text: String = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter(|l| !l.contains(drop))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&path, text).unwrap();
    };
    without(fx.home.join(".env"), "WRAPT_COLLECT_POLICY_KEY=");
    without(
        fx.home.join("analytics.env"),
        "WRAPT__ANALYTICS__COLLECTOR__",
    );
}

/// `analytics.env` turns the collector on with the signing key of `.env`.
fn assert_collects(fx: &Fx) {
    use base64::Engine as _;
    let key = value(&fx.env_text(), "WRAPT_COLLECT_POLICY_KEY");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&key)
            .map(|b| b.len()),
        Ok(32),
        "32 random bytes as standard base64"
    );
    let text = analytics_env(fx);
    assert_eq!(value(&text, "WRAPT__ANALYTICS__COLLECTOR__ENABLED"), "true");
    assert_eq!(
        value(&text, "WRAPT__ANALYTICS__COLLECTOR__POLICY_SIGNING_KEY"),
        key
    );
    assert_eq!(mode_of(&fx.home.join("analytics.env")), 0o600);
}

#[tokio::test]
async fn with_analytics_brings_clickhouse_the_collector_and_where_revenue_is_calculated() {
    let (fx, _inst) = analytics_stack().await;
    assert_collects(&fx);
    let env = fx.env_text();
    assert_eq!(value(&env, "COMPOSE_PROFILES"), "clickhouse,analytics");
    let token = value(&env, "WRAPT_DBT_TOKEN");
    assert_eq!(token.len(), 64, "32 random bytes as hex");
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        value(&clickhouse_env(&fx), "WRAPT__CLICKHOUSE__PASSWORD"),
        value(&env, "WRAPT_CH_PASSWORD"),
        "ClickHouse comes with it"
    );
    assert_eq!(mode_of(&fx.home.join("analytics.env")), 0o600);
    let text = analytics_env(&fx);
    assert_eq!(value(&text, "WRAPT__REVENUE__DBT__RUNNER"), "service");
    assert_eq!(
        value(&text, "WRAPT__REVENUE__DBT__URL"),
        "http://revenue-dbt:8700"
    );
    assert_eq!(value(&text, "WRAPT__REVENUE__DBT__TOKEN"), token);
    assert_eq!(
        text.lines().filter(|l| l.contains('=')).count(),
        5,
        "{text}"
    );
}

#[tokio::test]
async fn analytics_can_be_added_to_a_running_stack_and_stays_on() {
    let (fx, inst) = clickhouse_stack().await;
    let password = value(&fx.env_text(), "WRAPT_CH_PASSWORD");
    let port = inst.port.to_string();
    let (code, _, err) = fx.wp(&["server", "up", "--with-analytics"]).await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    assert_eq!(value(&env, "WRAPT_CH_PASSWORD"), password);
    assert_eq!(value(&env, "COMPOSE_PROFILES"), "clickhouse,analytics");
    let token = value(&env, "WRAPT_DBT_TOKEN");
    let policy_key = value(&env, "WRAPT_COLLECT_POLICY_KEY");
    // Later runs, with or without the flag, keep both secrets and write the file again.
    for args in [
        vec!["server", "up", "--with-analytics", "--port", &port],
        vec!["server", "up", "--port", &port],
        vec!["server", "up", "--with-clickhouse", "--port", &port],
    ] {
        std::fs::write(fx.home.join("analytics.env"), "stale\n").unwrap();
        let (code, _, err) = fx.wp(&args).await;
        assert_eq!(code, 0, "{err}");
        let env = fx.env_text();
        assert_eq!(value(&env, "WRAPT_DBT_TOKEN"), token);
        assert_eq!(value(&env, "WRAPT_COLLECT_POLICY_KEY"), policy_key);
        assert_eq!(value(&env, "COMPOSE_PROFILES"), "clickhouse,analytics");
        assert_eq!(
            value(&analytics_env(&fx), "WRAPT__REVENUE__DBT__TOKEN"),
            token
        );
        assert_collects(&fx);
    }
}

#[tokio::test]
async fn a_stack_from_before_the_collector_gets_it_on_the_next_up() {
    let (fx, inst) = analytics_stack().await;
    before_the_collector(&fx);
    let token = value(&fx.env_text(), "WRAPT_DBT_TOKEN");
    let port = inst.port.to_string();
    let (code, out, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 0, "{err}");
    assert_collects(&fx);
    assert_eq!(value(&fx.env_text(), "WRAPT_DBT_TOKEN"), token);
    assert_no_analytics_leak(&fx, &[&out, &err]);
}

#[tokio::test]
async fn a_stack_from_before_the_collector_gets_it_on_upgrade() {
    let (fx, _inst) = analytics_stack().await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    before_the_collector(&fx);
    let token = value(&fx.env_text(), "WRAPT_DBT_TOKEN");
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert_collects(&fx);
    assert_eq!(value(&fx.env_text(), "WRAPT_DBT_TOKEN"), token);
    assert_no_analytics_leak(&fx, &[&out, &err]);
    // The key is made once: the next upgrade keeps it.
    let key = value(&fx.env_text(), "WRAPT_COLLECT_POLICY_KEY");
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.2.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(value(&fx.env_text(), "WRAPT_COLLECT_POLICY_KEY"), key);
    assert_collects(&fx);

    // A restart that fails prints what Compose saw, without the new key.
    before_the_collector(&fx);
    fx.canned("up", "code", "1");
    fx.canned("up", "echoenv", "");
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.3.0"]).await;
    assert_eq!(code, 1, "{err}");
    assert_no_analytics_leak(&fx, &[&out, &err]);
}

/// The profile alone, set by hand, is the operator's own: `upgrade` connects nothing to it.
#[tokio::test]
async fn upgrade_leaves_an_analytics_profile_set_by_hand_alone() {
    let (fx, _inst) = analytics_stack().await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    before_the_collector(&fx);
    std::fs::remove_file(fx.home.join("analytics.env")).unwrap();
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(!fx.home.join("analytics.env").exists());
    assert_eq!(value(&fx.env_text(), "WRAPT_COLLECT_POLICY_KEY"), "");
}

const VISITS_ROUTE: &str = "reverse_proxy /_hx/* server:8080 {";

/// An analytics stack with Caddy whose saved Compose file is from before the rule for `/_hx/*`:
/// Caddy would hide which site a visit is for. Returns that file too.
async fn analytics_behind_an_older_caddyfile() -> (Fx, Instance, String) {
    let (fx, inst) = analytics_stack().await;
    let env = fx.env_text();
    std::fs::write(
        fx.home.join(".env"),
        format!(
            "{env}COMPOSE_PROFILES=clickhouse,analytics,caddy\n\
             WRAPT_PUBLIC_URL=https://wrapt.example.test\n"
        ),
    )
    .unwrap();
    let path = fx.home.join("compose.selfhost.yaml");
    let current = std::fs::read_to_string(&path).unwrap();
    assert!(current.contains(VISITS_ROUTE), "this release has the rule");
    let older = current.replace(VISITS_ROUTE, "reverse_proxy /something-else server:8080 {");
    std::fs::write(&path, &older).unwrap();
    (fx, inst, older)
}

#[tokio::test]
async fn with_analytics_behind_an_older_caddyfile_is_refused_before_anything_is_written() {
    let (fx, _inst, older) = analytics_behind_an_older_caddyfile().await;
    let before = fx.env_text();
    let (code, _, err) = fx.wp(&["server", "up", "--with-analytics"]).await;
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("--with-analytics") && err.contains("/_hx/") && err.contains("move it aside"),
        "{err}"
    );
    assert_eq!(fx.env_text(), before);
    assert!(fx.calls().is_empty(), "docker is not called");

    // Without Caddy the same file is enough.
    let without: String = before
        .lines()
        .filter(|l| *l != "COMPOSE_PROFILES=clickhouse,analytics,caddy")
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(fx.home.join(".env"), without).unwrap();
    let (code, _, err) = fx.wp(&["server", "up", "--with-analytics"]).await;
    assert_ne!(code, 2, "{err}");
    // `--domain` turns Caddy on in the same run.
    let (code, _, err) = fx
        .wp(&[
            "server",
            "up",
            "--with-analytics",
            "--domain",
            "wrapt.example.test",
        ])
        .await;
    assert_eq!(code, 2, "{err}");
    assert_eq!(
        std::fs::read_to_string(fx.home.join("compose.selfhost.yaml")).unwrap(),
        older
    );
}

/// `up` keeps the collector on for a stack that has the analytics parts, so it needs the rule too.
#[tokio::test]
async fn up_of_an_analytics_stack_behind_an_older_caddyfile_is_refused_before_anything_is_written()
{
    let (fx, _inst, older) = analytics_behind_an_older_caddyfile().await;
    before_the_collector(&fx);
    let compose = fx.home.join("compose.selfhost.yaml");
    let (env, analytics) = (fx.env_text(), analytics_env(&fx));
    let (code, _, err) = fx.wp(&["server", "up", "--version", "1.1.0"]).await;
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("/_hx/")
            && err.contains("move it aside")
            && err.contains("wrapt server upgrade"),
        "{err}"
    );
    assert!(!err.contains("--with-analytics"), "not given: {err}");
    assert_eq!(fx.env_text(), env);
    assert_eq!(analytics_env(&fx), analytics);
    assert_eq!(std::fs::read_to_string(&compose).unwrap(), older);
    assert!(fx.calls().is_empty(), "docker is not called");

    // As the message says: with the file out of the way, this release's file comes in.
    std::fs::rename(&compose, fx.home.join("aside.yaml")).unwrap();
    let (code, _, err) = fx.wp(&["server", "up", "--version", "1.1.0"]).await;
    assert_ne!(code, 2, "{err}");
    let now = std::fs::read_to_string(&compose).unwrap();
    assert!(now.contains(VISITS_ROUTE));
    assert_collects(&fx);
}

/// `--domain` turns Caddy on in the same run, for a stack that has the analytics parts.
#[tokio::test]
async fn a_domain_for_an_analytics_stack_with_an_older_caddyfile_is_refused() {
    let (fx, _inst, older) = analytics_behind_an_older_caddyfile().await;
    let without_caddy = format!("{}COMPOSE_PROFILES=clickhouse,analytics\n", fx.env_text());
    std::fs::write(fx.home.join(".env"), &without_caddy).unwrap();
    let domain = ["server", "up", "--domain", "wrapt.example.test"];
    let (code, _, err) = fx.wp(&domain).await;
    assert_eq!(code, 2, "{err}");
    assert_eq!(fx.env_text(), without_caddy);
    let compose = std::fs::read_to_string(fx.home.join("compose.selfhost.yaml")).unwrap();
    assert_eq!(compose, older);
}

/// The rule is only for visits: a stack that takes none keeps its older file, as before.
#[tokio::test]
async fn up_keeps_an_older_caddyfile_while_the_stack_takes_no_visits() {
    let (fx, inst, older) = analytics_behind_an_older_caddyfile().await;
    let port = inst.port.to_string();
    let up = ["server", "up", "--version", "1.1.0", "--port", &port];
    let compose = fx.home.join("compose.selfhost.yaml");
    let env = fx.env_text();
    let accepted = async |what: &str| {
        let (code, _, err) = fx.wp(&up).await;
        assert_eq!(code, 0, "{what}: {err}");
        assert_eq!(std::fs::read_to_string(&compose).unwrap(), older, "{what}");
    };
    // The parts without Caddy.
    std::fs::write(
        fx.home.join(".env"),
        format!("{env}COMPOSE_PROFILES=clickhouse,analytics\n"),
    )
    .unwrap();
    accepted("without Caddy").await;
    // The profile set by hand: nothing connects the server to it.
    std::fs::remove_file(fx.home.join("analytics.env")).unwrap();
    std::fs::write(fx.home.join(".env"), &env).unwrap();
    accepted("set by hand").await;
    assert!(!fx.home.join("analytics.env").exists());
    // Caddy without the parts.
    std::fs::write(
        fx.home.join(".env"),
        format!("{env}COMPOSE_PROFILES=caddy\n"),
    )
    .unwrap();
    accepted("without the parts").await;
}

#[tokio::test]
async fn upgrade_puts_the_rule_for_visits_into_an_older_caddyfile() {
    let (fx, _inst, older) = analytics_behind_an_older_caddyfile().await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    let path = fx.home.join("compose.selfhost.yaml");
    let kept = fx.home.join("compose.selfhost.yaml.before-visits");
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains(VISITS_ROUTE)
    );
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), older);
    assert!(err.contains("compose.selfhost.yaml.before-visits"), "{err}");

    // Without Caddy or without analytics the saved file stays.
    for profiles in ["clickhouse,analytics", "caddy"] {
        std::fs::remove_file(&kept).ok();
        std::fs::write(&path, &older).unwrap();
        let env = fx.env_text();
        std::fs::write(
            fx.home.join(".env"),
            format!("{env}COMPOSE_PROFILES={profiles}\n"),
        )
        .unwrap();
        let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
        assert_eq!(code, 0, "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), older, "{profiles}");
        assert!(!kept.exists(), "{profiles}");
    }
}

#[tokio::test]
async fn upgrade_keeps_analytics_on() {
    let (fx, _inst) = analytics_stack().await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    let before = fx.env_text();
    let file = analytics_env(&fx);
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    let after = fx.env_text();
    for key in [
        "WRAPT_DBT_TOKEN",
        "WRAPT_COLLECT_POLICY_KEY",
        "COMPOSE_PROFILES",
    ] {
        assert_eq!(value(&after, key), value(&before, key), "{key}");
    }
    assert_eq!(analytics_env(&fx), file);
}

#[tokio::test]
async fn without_the_flag_nothing_of_analytics_is_written() {
    let (fx, _inst) = clickhouse_stack().await;
    assert!(!fx.home.join("analytics.env").exists());
    for key in ["WRAPT_DBT_TOKEN", "WRAPT_COLLECT_POLICY_KEY"] {
        assert_eq!(value(&fx.env_text(), key), "", "{key}");
    }
}

/// A Compose file kept from an older release would start nothing that calculates, and the server
/// would never learn of it.
#[tokio::test]
async fn an_older_compose_file_is_refused_before_anything_is_written() {
    let (fx, _inst) = clickhouse_stack().await;
    let path = fx.home.join("compose.selfhost.yaml");
    let older = std::fs::read_to_string(&path)
        .unwrap()
        .replace("- path: analytics.env", "- path: something-else.env");
    std::fs::write(&path, older).unwrap();
    let before = fx.env_text();
    let (code, _, err) = fx.wp(&["server", "up", "--with-analytics"]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--with-analytics") && err.contains("analytics.env"));
    assert_eq!(fx.env_text(), before);
    assert!(!fx.home.join("analytics.env").exists());
}

#[tokio::test]
async fn a_failing_up_never_echoes_the_secrets_of_the_analytics_parts() {
    let (fx, _inst) = analytics_stack().await;
    let env = fx.env_text();
    fx.canned("up", "code", "1");
    fx.canned(
        "up",
        "err",
        &format!(
            "revenue-dbt {} rejected\nserver {} rejected\nport is already allocated\n",
            value(&env, "WRAPT_DBT_TOKEN"),
            value(&env, "WRAPT_COLLECT_POLICY_KEY")
        ),
    );
    let (code, out, err) = fx.wp(&["server", "up"]).await;
    assert_eq!(code, 1);
    assert!(err.contains("port is already allocated"), "{err}");
    assert_no_analytics_leak(&fx, &[&out, &err]);
}

#[tokio::test]
async fn a_failing_up_and_a_failing_upgrade_never_echo_the_clickhouse_password() {
    let (fx, inst) = clickhouse_stack().await;
    let password = value(&fx.env_text(), "WRAPT_CH_PASSWORD");
    fx.canned("up", "code", "1");
    fx.canned(
        "up",
        "err",
        &format!("clickhouse {password} rejected\nport is already allocated\n"),
    );
    let port = inst.port.to_string();
    let (code, out, err) = fx.wp(&["server", "up", "--port", &port]).await;
    assert_eq!(code, 1);
    assert!(err.contains("port is already allocated"), "{err}");
    assert!(
        !err.contains(&password) && !out.contains(&password),
        "{err}"
    );

    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    fx.canned("up", "echoenv", "");
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 1, "{err}");
    assert!(
        !err.contains(&password) && !out.contains(&password),
        "{err}"
    );
}

// Of the pull request: M1 to M4.

#[tokio::test]
async fn an_old_saved_compose_file_that_never_reads_clickhouse_env_is_refused_and_nothing_is_written()
 {
    let fx = Fx::new();
    std::fs::create_dir_all(&fx.home).unwrap();
    // The previous release's file: a clickhouse service, no `clickhouse.env`.
    std::fs::write(
        fx.home.join("compose.selfhost.yaml"),
        "name: wrapt\nservices:\n  server:\n    image: x:1\n  clickhouse:\n    image: y:1\n",
    )
    .unwrap();
    let before = tree(&fx.home);
    let (code, _, err) = fx.wp(&["server", "up", "--with-clickhouse"]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--with-clickhouse"), "{err}");
    assert!(err.contains("compose.selfhost.yaml"), "{err}");
    assert!(err.contains("move"), "{err}");
    assert_eq!(tree(&fx.home), before);
    assert!(fx.calls().is_empty());
}

#[tokio::test]
async fn a_quoted_or_commented_profile_list_is_decoded_and_written_back_valid() {
    for (line, want) in [
        (
            "COMPOSE_PROFILES=\"caddy\"",
            "COMPOSE_PROFILES=caddy,clickhouse",
        ),
        (
            "COMPOSE_PROFILES='caddy' # https",
            "COMPOSE_PROFILES=caddy,clickhouse",
        ),
        (
            "COMPOSE_PROFILES=\"clickhouse\"",
            "COMPOSE_PROFILES=\"clickhouse\"",
        ),
    ] {
        let fx = Fx::new();
        let inst = instance().await;
        std::fs::create_dir_all(&fx.home).unwrap();
        std::fs::write(fx.home.join(".env"), format!("{line}\n")).unwrap();
        let port = inst.port.to_string();
        let (code, _, err) = fx
            .wp(&["server", "up", "--with-clickhouse", "--port", &port])
            .await;
        assert_eq!(code, 0, "{line}: {err}");
        let env = fx.env_text();
        let got = env
            .lines()
            .find(|l| l.starts_with("COMPOSE_PROFILES"))
            .unwrap();
        assert_eq!(got, want, "{line}");
        assert_eq!(
            env.lines()
                .filter(|l| l.starts_with("COMPOSE_PROFILES"))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn the_connection_follows_the_value_compose_uses_when_a_name_is_set_twice() {
    let fx = Fx::new();
    let inst = instance().await;
    std::fs::create_dir_all(&fx.home).unwrap();
    // Compose reads the last assignment: the user is `analytics`, the password `real pass`.
    std::fs::write(
        fx.home.join(".env"),
        "WRAPT_CH_USER=workplace\nWRAPT_CH_PASSWORD=\nWRAPT_CH_USER=analytics\n\
         WRAPT_CH_PASSWORD=\"real pass\"\n",
    )
    .unwrap();
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--with-clickhouse", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
    let text = clickhouse_env(&fx);
    assert_eq!(value(&text, "WRAPT__CLICKHOUSE__USER"), "analytics");
    assert_eq!(value(&text, "WRAPT__CLICKHOUSE__PASSWORD"), "'real pass'");
    assert!(
        fx.env_text().contains("WRAPT_CH_PASSWORD=\"real pass\""),
        "kept as it was"
    );
}

#[tokio::test]
async fn a_last_empty_password_is_filled_where_compose_reads_it() {
    let fx = Fx::new();
    let inst = instance().await;
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(
        fx.home.join(".env"),
        "WRAPT_CH_PASSWORD=\nWRAPT_CH_PASSWORD=\n",
    )
    .unwrap();
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--with-clickhouse", "--port", &port])
        .await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    let last = env
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("WRAPT_CH_PASSWORD="))
        .unwrap();
    assert_eq!(last.len(), 48, "{env}");
    assert_eq!(
        value(&clickhouse_env(&fx), "WRAPT__CLICKHOUSE__PASSWORD"),
        last
    );
}

// -------------------------------------------------------------------------------------------
// the image build context
// -------------------------------------------------------------------------------------------

/// `server.rs` embeds two repository-root files with `include_str!`; the thread image builds
/// `wrapt-cli` from a trimmed context, so both must be allowed by its dockerignore and copied
/// into every stage that copies `crates/`.
#[test]
fn the_thread_image_context_carries_the_two_embedded_root_files() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let dockerfile = std::fs::read_to_string(root.join("images/thread/Dockerfile")).unwrap();
    let ignore =
        std::fs::read_to_string(root.join("images/thread/Dockerfile.dockerignore")).unwrap();
    let files = ["compose.selfhost.yaml", ".env.selfhost.example"];
    for file in files {
        assert!(
            ignore.lines().any(|l| l.trim() == format!("!{file}")),
            "the dockerignore must allow {file}"
        );
    }
    let mut stages = 0;
    for stage in dockerfile.split("\nFROM ").skip(1) {
        if !stage.contains("COPY crates/ crates/") {
            continue;
        }
        stages += 1;
        let name = stage.lines().next().unwrap_or_default();
        for file in files {
            assert!(
                stage
                    .lines()
                    .any(|l| l.starts_with("COPY ") && l.split_whitespace().any(|w| w == file)),
                "stage `{name}` copies crates/ but not {file}"
            );
        }
    }
    assert!(stages >= 2, "expected the planner and builder stages");
}

/// An `.env` that turns the `caddy` profile on for `url`, on a stack that is already running.
fn with_caddy(fx: &Fx, url: &str) {
    let env = fx.env_text();
    std::fs::write(
        fx.home.join(".env"),
        format!("{env}COMPOSE_PROFILES=caddy\nWRAPT_PUBLIC_URL={url}\n"),
    )
    .unwrap();
}

fn caddy_env_lines(fx: &Fx) -> Vec<String> {
    std::fs::read_to_string(fx.home.join("caddy.env"))
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn up_with_caddy_writes_caddy_env_and_never_touches_extra_env() {
    let (fx, inst) = running("1.0.0").await;
    let port = inst.port.to_string();
    let before = std::fs::read(fx.home.join("extra.env")).unwrap();
    with_caddy(&fx, "https://wrapt.example.test");
    let args = ["server", "up", "--port", &port, "--version", "1.0.0"];
    assert_eq!(fx.wp(&args).await.0, 0);
    let want = [
        "WRAPT__HTTP__TRUSTED_PROXY_HOPS=1",
        "WRAPT__HTTP__HSTS=true",
    ];
    assert_eq!(caddy_env_lines(&fx), want);
    assert_eq!(mode_of(&fx.home.join("caddy.env")), 0o600);
    assert_eq!(std::fs::read(fx.home.join("extra.env")).unwrap(), before);
    // Rewritten on every run: an edit is lost.
    std::fs::write(fx.home.join("caddy.env"), "stale\n").unwrap();
    assert_eq!(fx.wp(&args).await.0, 0);
    assert_eq!(caddy_env_lines(&fx), want);
    assert_eq!(std::fs::read(fx.home.join("extra.env")).unwrap(), before);
}

#[tokio::test]
async fn up_with_caddy_over_http_writes_only_the_hop() {
    let (fx, inst) = running("1.0.0").await;
    let port = inst.port.to_string();
    with_caddy(&fx, "http://localhost:8080");
    let args = ["server", "up", "--port", &port, "--version", "1.0.0"];
    assert_eq!(fx.wp(&args).await.0, 0);
    assert_eq!(caddy_env_lines(&fx), ["WRAPT__HTTP__TRUSTED_PROXY_HOPS=1"]);
}

#[tokio::test]
async fn up_without_caddy_removes_caddy_env() {
    let (fx, inst) = running("1.0.0").await;
    let port = inst.port.to_string();
    let args = ["server", "up", "--port", &port, "--version", "1.0.0"];
    // An absent file stays absent.
    assert_eq!(fx.wp(&args).await.0, 0);
    assert!(!fx.home.join("caddy.env").exists());
    // The profile goes: the file goes with it.
    std::fs::write(
        fx.home.join("caddy.env"),
        "WRAPT__HTTP__TRUSTED_PROXY_HOPS=1\n",
    )
    .unwrap();
    assert_eq!(fx.wp(&args).await.0, 0);
    assert!(!fx.home.join("caddy.env").exists());
}

#[tokio::test]
async fn upgrade_with_caddy_writes_caddy_env_for_an_old_compose_file_and_keeps_both_files() {
    let (fx, _inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    // A saved Compose file that does not load caddy.env: nothing is refused or rewritten.
    let old: String = std::fs::read_to_string(fx.home.join("compose.selfhost.yaml"))
        .unwrap()
        .lines()
        .filter(|l| !l.contains("caddy.env"))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(fx.home.join("compose.selfhost.yaml"), &old).unwrap();
    let before = std::fs::read(fx.home.join("extra.env")).unwrap();
    with_caddy(&fx, "https://wrapt.example.test");
    let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(fx.home.join("compose.selfhost.yaml")).unwrap(),
        old
    );
    assert_eq!(std::fs::read(fx.home.join("extra.env")).unwrap(), before);
    assert_eq!(
        caddy_env_lines(&fx),
        [
            "WRAPT__HTTP__TRUSTED_PROXY_HOPS=1",
            "WRAPT__HTTP__HSTS=true"
        ]
    );
    assert_eq!(mode_of(&fx.home.join("caddy.env")), 0o600);
}

// -------------------------------------------------------------------------------------------
// OV4g: a server that a move creates (`--domain`, `--home-network`, the preset setup code,
// `--runner-links`)
// -------------------------------------------------------------------------------------------

/// A fictional setup code's SHA-256 (64 lowercase hex digits).
const PRESET_HASH: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

fn all_text(parts: &[&str]) -> String {
    parts.join("\n")
}

/// The calls' arguments and the `.env` files they were given, as one text.
fn call_text(fx: &Fx) -> String {
    fx.calls()
        .iter()
        .map(|c| format!("{} {}", c.args, c.env))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_preset_hash_file_writes_setup_env_and_prints_no_link_and_no_hash() {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned(
        "exec-server-wrapt-server",
        "out",
        &format!("setup link: {}\n", link(inst.port)),
    );
    let file = fx.root().join("hash.txt");
    std::fs::write(&file, format!("{PRESET_HASH}\n")).unwrap();
    let port = inst.port.to_string();
    let (code, out, err) = fx
        .wp(&[
            "server",
            "up",
            "--port",
            &port,
            "--setup-token-sha256-file",
            file.to_str().unwrap(),
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    let path = fx.home.join("setup.env");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("WRAPT__IDENTITY__SETUP_TOKEN_SHA256={PRESET_HASH}\n")
    );
    assert_eq!(mode_of(&path), 0o600);
    assert!(
        out.contains("Wrapt is waiting for the computer that created it"),
        "{out}"
    );
    assert!(
        !out.contains("setup link") && !out.contains("setup code"),
        "{out}"
    );
    let seen = all_text(&[&out, &err, &call_text(&fx), &fx.env_text()]);
    assert!(!seen.contains(PRESET_HASH), "the hash leaked: {seen}");
    assert!(
        !fx.subs().iter().any(|s| s.contains("setup-token")),
        "a random setup token must not be issued: {:?}",
        fx.subs()
    );
}

#[tokio::test]
async fn a_preset_hash_on_the_command_line_does_the_same_and_the_two_forms_conflict() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, out, err) = fx
        .wp(&[
            "server",
            "up",
            "--port",
            &port,
            "--setup-token-sha256",
            PRESET_HASH,
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(fx.home.join("setup.env")).unwrap(),
        format!("WRAPT__IDENTITY__SETUP_TOKEN_SHA256={PRESET_HASH}\n")
    );
    assert!(!all_text(&[&out, &err]).contains(PRESET_HASH));

    let other = Fx::new();
    let file = other.root().join("hash.txt");
    std::fs::write(&file, PRESET_HASH).unwrap();
    let (code, _, err) = other
        .wp(&[
            "server",
            "up",
            "--setup-token-sha256",
            PRESET_HASH,
            "--setup-token-sha256-file",
            file.to_str().unwrap(),
        ])
        .await;
    assert_eq!(code, 2, "{err}");
    assert!(!other.home.exists());
}

#[tokio::test]
async fn a_malformed_preset_hash_is_refused_without_echoing_it_and_writes_nothing() {
    for bad in [
        "abc",
        &PRESET_HASH.to_uppercase(),
        &format!("{PRESET_HASH}0"),
    ] {
        let fx = Fx::new();
        let (code, out, err) = fx.wp(&["server", "up", "--setup-token-sha256", bad]).await;
        assert_eq!(code, 2, "{bad}");
        assert!(err.contains("setup-token-sha256"), "{err}");
        assert!(!all_text(&[&out, &err]).contains(bad), "{err}");
        assert!(!fx.home.exists());
        assert!(fx.calls().is_empty());
    }
    let fx = Fx::new();
    let (code, _, err) = fx
        .wp(&[
            "server",
            "up",
            "--setup-token-sha256-file",
            "/nonexistent/hash.txt",
        ])
        .await;
    assert_eq!(code, 2, "{err}");
    assert!(!fx.home.exists());
}

#[tokio::test]
async fn setup_env_is_removed_on_a_later_up_once_setup_is_complete() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let args = ["server", "up", "--port", &port];
    let mut first = args.to_vec();
    first.extend(["--setup-token-sha256", PRESET_HASH]);
    assert_eq!(fx.wp(&first).await.0, 0);
    // Still pending: a run without the flag keeps the file and still waits.
    let (code, out, _) = fx.wp(&args).await;
    assert_eq!(code, 0);
    assert!(fx.home.join("setup.env").is_file());
    assert!(
        out.contains("waiting for the computer that created it"),
        "{out}"
    );
    // An admin exists now.
    *inst.setup.lock().unwrap() = "complete";
    let (code, out, err) = fx.wp(&args).await;
    assert_eq!(code, 0, "{err}");
    assert!(!fx.home.join("setup.env").exists());
    assert!(!out.contains("waiting for the computer"), "{out}");
    assert!(!all_text(&[&out, &err]).contains(PRESET_HASH));
}

#[tokio::test]
async fn runner_links_write_pairing_env_with_exactly_target_env_of_the_public_url() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, out, err) = fx
        .wp(&[
            "server",
            "up",
            "--port",
            &port,
            "--url",
            "https://wrapt.example.test",
            "--runner-links",
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    // A server stack's sandbox listener binds all addresses inside its container (Caddy reaches it
    // on the Compose network; the port is never published), and the same flag tells Caddy where
    // the runner-link path goes.
    let want = "WRAPT__THREADS__PAIRING__CORE_URL=https://wrapt.example.test\nWRAPT__SERVER__SANDBOX_LISTEN=0.0.0.0:8081\n";
    assert_eq!(
        value(&fx.env_text(), "WRAPT_RUNNER_LINK_UPSTREAM"),
        "server:8081"
    );
    let path = fx.home.join("pairing.env");
    // The proxy key (OV4g-P D6): 64 hex digits in `.env`, its SHA-256 beside the two settings.
    let key = value(&fx.env_text(), "WRAPT_RUNNER_PROXY_KEY");
    assert_eq!(key.len(), 64, "the key is 64 hex digits");
    assert!(key.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    let hash = sha256_hex(&key);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{want}WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256={hash}\n")
    );
    assert_eq!(mode_of(&path), 0o600);
    // The key is in no command output.
    assert!(!all_text(&[&out, &err]).contains(&key), "the key leaked");
    // A second run keeps the key.
    let (code, out2, err2) = fx
        .wp(&[
            "server",
            "up",
            "--port",
            &port,
            "--url",
            "https://wrapt.example.test",
            "--runner-links",
        ])
        .await;
    assert_eq!(code, 0, "{err2}");
    assert_eq!(value(&fx.env_text(), "WRAPT_RUNNER_PROXY_KEY"), key);
    assert!(std::fs::read_to_string(&path).unwrap().contains(&hash));
    assert!(!all_text(&[&out2, &err2]).contains(&key), "the key leaked");
    // Without the flag on a fresh stack nothing is written.
    let other = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    assert_eq!(other.wp(&["server", "up", "--port", &port]).await.0, 0);
    assert!(!other.home.join("pairing.env").exists());
    assert_eq!(value(&other.env_text(), "WRAPT_RUNNER_PROXY_KEY"), "");
    assert!(!other.home.join("setup.env").exists());
    assert_eq!(value(&other.env_text(), "WRAPT_RUNNER_LINK_UPSTREAM"), "");
}

/// `server up --runner-links` over a pre-seeded `.env` line for the proxy key; the decoded key
/// in `.env` (quotes and comment stripped) and the hash in `pairing.env`.
async fn runner_key_after_up(seed: &str) -> (String, String) {
    let fx = Fx::new();
    let inst = instance().await;
    std::fs::create_dir_all(&fx.home).unwrap();
    std::fs::write(fx.home.join(".env"), format!("{seed}\n")).unwrap();
    let port = inst.port.to_string();
    let (code, out, err) = fx
        .wp(&["server", "up", "--port", &port, "--runner-links"])
        .await;
    assert_eq!(code, 0, "{err}");
    let line = fx
        .env_text()
        .lines()
        .rev()
        .find(|l| l.starts_with("WRAPT_RUNNER_PROXY_KEY="))
        .unwrap()
        .to_owned();
    let raw = line.trim_start_matches("WRAPT_RUNNER_PROXY_KEY=");
    let key = raw
        .split(" #")
        .next()
        .unwrap()
        .trim()
        .trim_matches(['"', '\''])
        .to_owned();
    let pairing = std::fs::read_to_string(fx.home.join("pairing.env")).unwrap();
    let hash = pairing
        .lines()
        .find_map(|l| l.strip_prefix("WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256="))
        .unwrap()
        .to_owned();
    assert!(!all_text(&[&out, &err]).contains(&key), "the key leaked");
    (key, hash)
}

#[tokio::test]
async fn a_quoted_proxy_key_is_kept_and_hashed_as_compose_decodes_it() {
    let key = "ab".repeat(32);
    let (kept, hash) = runner_key_after_up(&format!("WRAPT_RUNNER_PROXY_KEY=\"{key}\"")).await;
    assert_eq!(kept, key);
    assert_eq!(hash, sha256_hex(&key));
}

#[tokio::test]
async fn a_proxy_key_with_a_trailing_comment_is_kept_and_hashed_without_it() {
    let key = "ab".repeat(32);
    let (kept, hash) = runner_key_after_up(&format!("WRAPT_RUNNER_PROXY_KEY={key} # a note")).await;
    assert_eq!(kept, key);
    assert_eq!(hash, sha256_hex(&key));
}

#[tokio::test]
async fn a_proxy_key_that_is_not_64_hex_digits_is_replaced() {
    let (key, hash) = runner_key_after_up("WRAPT_RUNNER_PROXY_KEY=not-a-key").await;
    assert_eq!(key.len(), 64, "{key}");
    assert!(key.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    assert_eq!(hash, sha256_hex(&key));
}

// --- `upgrade` adds the proxy key to an older stack (RS2 D8) ----------------------------------

const KEYED_ROUTE: &str = "request_header @wrapt_runner X-Wrapt-Proxy-Key";

/// An older stack: runner links on (`upstream`), no proxy key, a `pairing.env` with only the
/// target env and a Compose file that has the roles marker but not the keyed runner route.
async fn older_runner_stack(upstream: &str) -> (Fx, Instance, String) {
    let (fx, inst) = running("1.0.0").await;
    fx.canned("exec-postgres-pg_dump", "out", "PGDMP-fictional-dump-bytes");
    fx.canned(
        "exec-postgres-pg_dumpall",
        "out",
        "CREATE ROLE fictional_role;\n",
    );
    let env: String = fx
        .env_text()
        .lines()
        .filter(|l| {
            !l.starts_with("WRAPT_RUNNER_LINK_UPSTREAM=")
                && !l.starts_with("WRAPT_RUNNER_PROXY_KEY=")
        })
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(
        fx.home.join(".env"),
        format!("{env}WRAPT_RUNNER_LINK_UPSTREAM={upstream}\n"),
    )
    .unwrap();
    let compose_path = fx.home.join("compose.selfhost.yaml");
    let old: String = std::fs::read_to_string(&compose_path)
        .unwrap()
        .lines()
        .filter(|l| !l.contains(KEYED_ROUTE))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(
        old.contains("# wrapt-db-roles: 1"),
        "the roles marker stays"
    );
    std::fs::write(&compose_path, &old).unwrap();
    let public = value(&fx.env_text(), "WRAPT_PUBLIC_URL");
    let target = format!(
        "WRAPT__THREADS__PAIRING__CORE_URL={public}\nWRAPT__SERVER__SANDBOX_LISTEN=0.0.0.0:8081\n"
    );
    std::fs::write(fx.home.join("pairing.env"), &target).unwrap();
    (fx, inst, old)
}

#[tokio::test]
async fn upgrade_adds_the_proxy_key_the_hash_and_this_releases_compose_file_to_an_older_runner_stack()
 {
    let (fx, _inst, old) = older_runner_stack("server:8081").await;
    let compose_path = fx.home.join("compose.selfhost.yaml");
    let kept = fx.home.join("compose.selfhost.yaml.before-runner-proxy");
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    assert_eq!(
        env.lines()
            .filter(|l| l.starts_with("WRAPT_RUNNER_PROXY_KEY="))
            .count(),
        1,
        "exactly one key line"
    );
    let key = value(&env, "WRAPT_RUNNER_PROXY_KEY");
    assert_eq!(key.len(), 64, "the key is 64 hex digits");
    assert!(key.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    let public = value(&env, "WRAPT_PUBLIC_URL");
    let pairing = fx.home.join("pairing.env");
    assert_eq!(
        std::fs::read_to_string(&pairing).unwrap(),
        format!(
            "WRAPT__THREADS__PAIRING__CORE_URL={public}\nWRAPT__SERVER__SANDBOX_LISTEN=0.0.0.0:8081\nWRAPT__THREADS__PAIRING__PROXY_KEY_SHA256={}\n",
            sha256_hex(&key)
        )
    );
    assert_eq!(mode_of(&pairing), 0o600);
    let new_compose = std::fs::read_to_string(&compose_path).unwrap();
    assert!(new_compose.contains(KEYED_ROUTE), "this release's file");
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), old);
    assert!(
        err.contains("compose.selfhost.yaml.before-runner-proxy"),
        "{err}"
    );
    assert!(!all_text(&[&out, &err]).contains(&key), "the key leaked");
    assert!(
        fx.calls().iter().all(|c| !c.args.contains(&key)),
        "the key is on no command line"
    );

    // A second upgrade changes nothing.
    let before = (
        env.lines()
            .filter(|l| l.starts_with("WRAPT_RUNNER_PROXY_KEY="))
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        std::fs::read_to_string(&pairing).unwrap(),
        new_compose,
        std::fs::read_to_string(&kept).unwrap(),
    );
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.2.0"]).await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    let after = (
        env.lines()
            .filter(|l| l.starts_with("WRAPT_RUNNER_PROXY_KEY="))
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        std::fs::read_to_string(&pairing).unwrap(),
        std::fs::read_to_string(&compose_path).unwrap(),
        std::fs::read_to_string(&kept).unwrap(),
    );
    assert_eq!(before, after);
    assert!(!all_text(&[&out, &err]).contains(&key), "the key leaked");
}

#[tokio::test]
async fn upgrade_keeps_a_valid_proxy_key_of_an_older_runner_stack() {
    let (fx, _inst, _old) = older_runner_stack("server:8081").await;
    let key = "cd".repeat(32);
    let env = fx.env_text();
    std::fs::write(
        fx.home.join(".env"),
        format!("{env}WRAPT_RUNNER_PROXY_KEY={key}\n"),
    )
    .unwrap();
    let (code, out, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(value(&fx.env_text(), "WRAPT_RUNNER_PROXY_KEY"), key);
    let pairing = std::fs::read_to_string(fx.home.join("pairing.env")).unwrap();
    assert!(
        pairing.ends_with(&format!(
            "WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256={}\n",
            sha256_hex(&key)
        )),
        "{pairing}"
    );
    assert!(!all_text(&[&out, &err]).contains(&key), "the key leaked");
}

#[tokio::test]
async fn upgrade_leaves_a_stack_without_runner_links_alone() {
    for upstream in [""] {
        let (fx, _inst, old) = older_runner_stack(upstream).await;
        let pairing = fx.home.join("pairing.env");
        std::fs::remove_file(&pairing).unwrap();
        let (code, _, err) = fx.wp(&["server", "upgrade", "--version", "1.1.0"]).await;
        assert_eq!(code, 0, "{err}");
        assert_eq!(value(&fx.env_text(), "WRAPT_RUNNER_PROXY_KEY"), "");
        assert!(!pairing.exists(), "no pairing.env");
        // The roles adoption alone decides the Compose file; it had the marker, so it stays.
        assert_eq!(
            std::fs::read_to_string(fx.home.join("compose.selfhost.yaml")).unwrap(),
            old
        );
        assert!(
            !fx.home
                .join("compose.selfhost.yaml.before-runner-proxy")
                .exists()
        );
    }
}

#[tokio::test]
async fn domain_writes_the_five_settings_and_the_home_network_the_local_authority() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&[
            "server",
            "up",
            "--port",
            &port,
            "--domain",
            "wrapt.example.test",
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    let env = fx.env_text();
    assert_eq!(value(&env, "WRAPT_APP_DOMAIN"), "wrapt.example.test");
    assert_eq!(
        value(&env, "WRAPT_FILES_DOMAIN"),
        "files.wrapt.example.test"
    );
    assert_eq!(
        value(&env, "WRAPT_PUBLIC_URL"),
        "https://wrapt.example.test"
    );
    assert_eq!(
        value(&env, "WRAPT_FILES_URL"),
        "https://files.wrapt.example.test"
    );
    assert_eq!(value(&env, "COMPOSE_PROFILES"), "caddy");
    assert_eq!(value(&env, "WRAPT_CADDY_TLS"), "");
    assert_eq!(
        caddy_env_lines(&fx),
        [
            "WRAPT__HTTP__TRUSTED_PROXY_HOPS=1",
            "WRAPT__HTTP__HSTS=true"
        ]
    );

    let other = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = other
        .wp(&[
            "server",
            "up",
            "--port",
            &port,
            "--domain",
            "wrapt.home.example",
            "--files-domain",
            "assets.home.example",
            "--home-network",
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    let env = other.env_text();
    assert_eq!(value(&env, "WRAPT_FILES_DOMAIN"), "assets.home.example");
    assert_eq!(
        value(&env, "WRAPT_FILES_URL"),
        "https://assets.home.example"
    );
    assert_eq!(value(&env, "WRAPT_CADDY_TLS"), "internal");

    // A home network's server may answer at an IP address; the files host then needs its own name.
    let ip = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let base = ["server", "up", "--home-network", "--domain", "192.168.1.20"];
    let (code, _, err) = ip.wp(&base).await;
    assert_eq!(code, 2, "{err}");
    assert!(!ip.home.exists());
    let mut with_files = base.to_vec();
    with_files.extend(["--files-domain", "files.lan.example", "--port", &port]);
    let (code, _, err) = ip.wp(&with_files).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&ip.env_text(), "WRAPT_PUBLIC_URL"),
        "https://192.168.1.20"
    );
    // Without the home-network option an IP address is not a domain.
    let plain = Fx::new();
    let (code, _, _) = plain
        .wp(&[
            "server",
            "up",
            "--domain",
            "192.168.1.20",
            "--files-domain",
            "files.lan.example",
        ])
        .await;
    assert_eq!(code, 2);
}

#[tokio::test]
async fn domain_flags_that_conflict_or_are_not_host_names_are_refused_before_anything_is_written() {
    let cases: [&[&str]; 7] = [
        &[
            "--domain",
            "wrapt.example.test",
            "--url",
            "https://other.example",
        ],
        &["--home-network"],
        &["--files-domain", "files.example.test"],
        &["--domain", "bad host.example"],
        &["--domain", "https://wrapt.example.test"],
        &["--domain", "wrapt.example.test/path"],
        &["--domain", "wrapt.example.test", "--files-domain", "-bad-"],
    ];
    for extra in cases {
        let fx = Fx::new();
        let mut args = vec!["server", "up"];
        args.extend_from_slice(extra);
        let (code, _, err) = fx.wp(&args).await;
        assert_eq!(code, 2, "{extra:?}: {err}");
        assert!(!fx.home.exists(), "{extra:?}");
        assert!(fx.calls().is_empty());
    }
}

#[tokio::test]
async fn a_private_https_url_is_still_accepted_and_a_plain_http_public_one_still_refused() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&[
            "server",
            "up",
            "--port",
            &port,
            "--url",
            "https://192.168.1.20",
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        value(&fx.env_text(), "WRAPT_PUBLIC_URL"),
        "https://192.168.1.20"
    );
    assert_eq!(value(&fx.env_text(), "WRAPT_CADDY_TLS"), "");
    let other = Fx::new();
    let (code, _, err) = other
        .wp(&["server", "up", "--url", "http://203.0.113.10"])
        .await;
    assert_eq!(code, 2, "{err}");
    assert!(!other.home.exists());
}

/// The text of one service block of the Compose file: from its `  name:` line up to the next
/// key at the same indent.
fn service_block(compose: &str, name: &str) -> String {
    let header = format!("  {name}:");
    let mut lines = compose.lines().skip_while(|l| *l != header);
    let first = lines.next().unwrap_or_else(|| panic!("no service {name}"));
    let mut out = vec![first];
    for line in lines {
        if line.starts_with("  ") && !line.starts_with("   ") && !line.trim().is_empty() {
            break;
        }
        out.push(line);
    }
    out.join("\n")
}

/// The lowercase hex SHA-256 of `text`.
fn sha256_hex(text: &str) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn the_compose_file_lists_setup_env_and_pairing_env_as_optional_for_server_and_migrate() {
    let compose = include_str!("../../../../../compose.selfhost.yaml");
    for service in ["server", "migrate"] {
        let block = service_block(compose, service);
        for file in ["setup.env", "pairing.env"] {
            let lines: Vec<&str> = block.lines().collect();
            let at = lines
                .iter()
                .position(|l| l.trim() == format!("- path: {file}"))
                .unwrap_or_else(|| panic!("{service} does not list {file}"));
            assert!(
                lines[at + 1].trim() == "required: false",
                "{service}: {file} must be optional"
            );
        }
    }
}

/// The lines of the Compose file's `caddyfile` config as Compose renders them for the two
/// settings (the key guard nests inside the upstream guard; `${VAR:+text}` renders `text` with `${VAR}` replaced, or nothing when `VAR` is empty).
fn rendered_caddyfile(tls: &str, runner_link_upstream: &str, proxy_key: &str) -> Vec<String> {
    let compose = include_str!("../../../../../compose.selfhost.yaml");
    let start = compose.find("  caddyfile:\n    content: |\n").unwrap();
    compose[start..]
        .lines()
        .skip(2)
        .take_while(|l| l.starts_with("      "))
        .map(|l| {
            let mut l = l.to_owned();
            for (name, value) in [
                ("WRAPT_CADDY_TLS", tls),
                ("WRAPT_RUNNER_LINK_UPSTREAM", runner_link_upstream),
                // Nested inside the upstream's guard: the outer guard renders first.
                ("WRAPT_RUNNER_PROXY_KEY", proxy_key),
            ] {
                let guard = format!("${{{name}:+");
                while let Some(at) = l.find(&guard) {
                    // The text up to the matching close of this `${...}`.
                    let mut depth = 0;
                    let mut end = at;
                    for (n, c) in l[at..].char_indices() {
                        match c {
                            '{' => depth += 1,
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    end = at + n;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    let inner = &l[at + guard.len()..end];
                    let text = if value.is_empty() {
                        String::new()
                    } else {
                        inner.replace(&format!("${{{name}}}"), value)
                    };
                    l = format!("{}{}{}", &l[..at], text, &l[end + 1..]);
                }
            }
            l
        })
        .filter(|l| !l.trim().is_empty())
        .collect()
}

#[test]
fn the_caddyfile_renders_as_today_while_the_settings_are_empty() {
    let today = [
        "      {$$WRAPT_APP_DOMAIN} {",
        "        header /_hx/* -Alt-Svc",
        "        request_header /_hx/* -X-Forwarded-Proto",
        "        reverse_proxy /_hx/* server:8080 {",
        "          trusted_proxies 0.0.0.0/0 ::/0",
        "        }",
        "        reverse_proxy server:8080",
        "      }",
        "      {$$WRAPT_FILES_DOMAIN} {",
        "        reverse_proxy {$$WRAPT_FILES_UPSTREAM}",
        "      }",
    ];
    assert_eq!(rendered_caddyfile("", "", ""), today);
    // With the TLS setting, both site blocks carry the tls line.
    let tls = rendered_caddyfile("internal", "", "");
    assert_eq!(tls.iter().filter(|l| l.trim() == "tls internal").count(), 2);
}

const RUNNER_PATHS: [&str; 3] = [
    "/api/internal/runner-link/v1",
    "/api/internal/runner-pairing/v1/claim",
    "/api/internal/runner-pairing/v1/status",
];
const FAKE_PROXY_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn position_of(lines: &[String], text: &str) -> usize {
    lines
        .iter()
        .position(|l| l.trim() == text)
        .unwrap_or_else(|| panic!("no line `{text}` in {lines:#?}"))
}

#[test]
fn the_runner_link_setting_routes_exactly_one_path_to_the_sandbox_listener_before_the_catch_all() {
    // The upstream and the key: three lines, in this order, in the app site before the catch-all.
    let lines = rendered_caddyfile("", "server:8081", FAKE_PROXY_KEY);
    let matcher = format!("@wrapt_runner path {}", RUNNER_PATHS.join(" "));
    let header = format!("request_header @wrapt_runner X-Wrapt-Proxy-Key {FAKE_PROXY_KEY}");
    let at_matcher = position_of(&lines, &matcher);
    let at_connection = position_of(&lines, "request_header @wrapt_runner Connection Upgrade");
    let at_header = position_of(&lines, &header);
    let at_proxy = position_of(&lines, "reverse_proxy @wrapt_runner server:8081");
    let catch_all = position_of(&lines, "reverse_proxy server:8080");
    let files_site = lines
        .iter()
        .position(|l| l.contains("WRAPT_FILES_DOMAIN"))
        .unwrap();
    assert!(
        at_matcher > 0
            && at_matcher + 1 == at_connection
            && at_connection + 1 == at_header
            && at_header + 1 == at_proxy
            && at_proxy < catch_all
            && catch_all < files_site,
        "{lines:#?}"
    );
    // Nothing else changes: the other lines are today's.
    let mut rest = lines.clone();
    rest.drain(at_matcher..=at_proxy);
    assert_eq!(rest, rendered_caddyfile("", "", ""));
    // Only these three exact paths are routed: no wildcard, no prefix.
    assert_eq!(
        lines.iter().filter(|l| l.contains("/api/internal")).count(),
        1
    );
    assert!(!matcher.contains('*'));
}

#[test]
fn the_upstream_without_a_key_routes_the_paths_and_sends_no_header() {
    let lines = rendered_caddyfile("", "server:8081", "");
    let matcher = format!("@wrapt_runner path {}", RUNNER_PATHS.join(" "));
    let at_matcher = position_of(&lines, &matcher);
    let at_connection = position_of(&lines, "request_header @wrapt_runner Connection Upgrade");
    let at_proxy = position_of(&lines, "reverse_proxy @wrapt_runner server:8081");
    assert_eq!(at_matcher + 1, at_connection, "{lines:#?}");
    assert_eq!(at_connection + 1, at_proxy, "{lines:#?}");
    assert!(
        !lines.iter().any(|l| l.contains("X-Wrapt-Proxy-Key")),
        "{lines:#?}"
    );
    let mut rest = lines.clone();
    rest.drain(at_matcher..=at_proxy);
    assert_eq!(rest, rendered_caddyfile("", "", ""));
}

#[test]
fn the_runner_paths_get_connection_upgrade_so_a_client_cannot_name_the_key_as_hop_by_hop() {
    // `reverse_proxy` strips every header the client's `Connection` names, after `request_header`
    // has set the key; replacing `Connection` on the runner paths leaves nothing to name it with.
    let lines = rendered_caddyfile("", "server:8081", FAKE_PROXY_KEY);
    let connection = "request_header @wrapt_runner Connection Upgrade";
    assert_eq!(
        lines.iter().filter(|l| l.trim() == connection).count(),
        1,
        "{lines:#?}"
    );
    let at_connection = position_of(&lines, connection);
    let at_key = lines
        .iter()
        .position(|l| l.contains("X-Wrapt-Proxy-Key"))
        .unwrap();
    let at_proxy = position_of(&lines, "reverse_proxy @wrapt_runner server:8081");
    assert!(
        at_connection < at_key && at_connection < at_proxy,
        "{lines:#?}"
    );
}

#[test]
fn without_the_upstream_a_key_changes_nothing() {
    let today = rendered_caddyfile("", "", "");
    assert_eq!(rendered_caddyfile("", "", FAKE_PROXY_KEY), today);
    assert!(
        !today
            .iter()
            .any(|l| l.contains("/api/internal") || l.contains("wrapt_runner"))
    );
}

#[test]
fn the_caddyfile_names_exactly_three_distinct_internal_paths_and_no_wildcard() {
    let lines = rendered_caddyfile("", "server:8081", FAKE_PROXY_KEY);
    let text = lines.join("\n");
    let mut paths: Vec<&str> = text
        .split_whitespace()
        .filter(|w| w.starts_with("/api/internal"))
        .collect();
    paths.sort_unstable();
    let mut want = RUNNER_PATHS.to_vec();
    want.sort_unstable();
    assert_eq!(paths, want);
    // The one wildcard is the collector's own prefix, on the rule that passes the site through.
    assert!(!text.contains("/api/internal*"), "{text}");
    assert_eq!(text.matches("/*").count(), text.matches(" /_hx/* ").count());
    // The raw Compose text routes no prefix either.
    let compose = include_str!("../../../../../compose.selfhost.yaml");
    assert!(!compose.contains("/api/internal/*"));
}

// -------------------------------------------------------------------------------------------
// OV4g2: `--project` and the paired home's `server up` argv
// -------------------------------------------------------------------------------------------

/// Every Compose call recorded: the ones that begin with `compose`.
fn compose_calls(fx: &Fx) -> Vec<String> {
    fx.calls()
        .into_iter()
        .map(|c| c.args)
        .filter(|a| a.starts_with("compose"))
        .collect()
}

#[tokio::test]
async fn project_reaches_every_compose_call_of_up_status_and_down() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    let (code, _, err) = fx
        .wp(&["server", "up", "--port", &port, "--project", "wrapt-home"])
        .await;
    assert_eq!(code, 0, "{err}");
    let calls = compose_calls(&fx);
    assert!(calls.len() >= 3, "{calls:?}");
    for call in &calls {
        assert!(call.contains(" -p wrapt-home "), "{call}");
    }
    fx.clear_log();
    let (code, _, err) = fx
        .wp(&["server", "status", "--project", "wrapt-home"])
        .await;
    assert_eq!(code, 0, "{err}");
    let calls = compose_calls(&fx);
    assert!(!calls.is_empty());
    for call in &calls {
        assert!(call.contains(" -p wrapt-home "), "{call}");
    }
    for extra in [&[][..], &["--delete-data", "--yes"][..]] {
        fx.clear_log();
        let mut args = vec!["server", "down", "--project", "wrapt-home"];
        args.extend_from_slice(extra);
        let (code, _, err) = fx.wp(&args).await;
        assert_eq!(code, 0, "{err}");
        let calls = compose_calls(&fx);
        assert!(!calls.is_empty());
        for call in &calls {
            assert!(call.contains(" -p wrapt-home "), "{call}");
        }
    }
}

#[tokio::test]
async fn without_project_no_compose_call_names_one() {
    let fx = Fx::new();
    let inst = instance().await;
    let port = inst.port.to_string();
    assert_eq!(fx.wp(&["server", "up", "--port", &port]).await.0, 0);
    assert_eq!(fx.wp(&["server", "status"]).await.0, 0);
    assert_eq!(fx.wp(&["server", "down"]).await.0, 0);
    for call in compose_calls(&fx) {
        assert!(!call.contains(" -p "), "{call}");
    }
}

#[tokio::test]
async fn a_bad_project_name_is_a_usage_error_before_any_call() {
    let long = "a".repeat(64);
    for name in [
        "",
        "Wrapt",
        "-wrapt",
        "_wrapt",
        "wrapt home",
        "wrapt.home",
        "wrapt/home",
        &long,
    ] {
        for command in ["up", "status", "down"] {
            let fx = Fx::new();
            let (code, _, _) = fx.wp(&["server", command, "--project", name]).await;
            assert_eq!(code, 2, "{command} {name:?}");
            assert!(fx.calls().is_empty(), "{command} {name:?}");
            assert!(!fx.home.exists());
        }
    }
    // The longest allowed name has 63 characters.
    let ok = "a".repeat(63);
    let fx = Fx::new();
    let (code, _, _) = fx.wp(&["server", "status", "--project", &ok]).await;
    assert_ne!(code, 2);
}

#[test]
fn the_paired_homes_server_up_argv_parses_with_the_real_definitions() {
    use clap::Parser as _;
    use wrapt_cli::cli::{Cli, Command};
    use wrapt_cli::server::ServerCommand;

    let text = include_str!("../../../../sandbox/sandbox/tests/fixtures/home-server-up.argv");
    let mut argv = vec!["wrapt"];
    argv.extend(text.lines());
    let cli = Cli::try_parse_from(argv).unwrap();
    let Command::Server(ServerCommand::Up(up)) = cli.command else {
        panic!("not `server up`");
    };
    assert_eq!(up.project.as_deref(), Some("wrapt-home"));
    assert_eq!(up.domain.as_deref(), Some("wrapt-home.example"));
    assert_eq!(up.files_domain.as_deref(), Some("files.wrapt-home.example"));
    assert!(up.home_network);
    assert_eq!(
        up.setup_token_sha256_file.as_deref(),
        Some(Path::new("/etc/wrapt/setup-token.sha256"))
    );
    assert!(up.runner_links);
    assert_eq!(up.image_version.as_deref(), Some("wrapt-home-0123456789ab"));
    assert_eq!(up.setup_token_sha256, None);
    assert_eq!(up.url, None);
}

// -------------------------------------------------------------------------------------------
// ADR-0125 R1: a home-network server shows its
// fingerprint where it is installed.
// -------------------------------------------------------------------------------------------

const SHOWN: &str = "MXM3-KVSH-NATK";

async fn up_waiting(fx: &Fx, port: u16, home: bool) -> (u8, String, String) {
    let file = fx.root().join("hash.txt");
    std::fs::write(&file, format!("{PRESET_HASH}\n")).unwrap();
    let port = port.to_string();
    let mut args = vec![
        "server",
        "up",
        "--port",
        &port,
        "--domain",
        "wrapt.local",
        "--setup-token-sha256-file",
        file.to_str().unwrap(),
    ];
    if home {
        args.push("--home-network");
    }
    fx.wp(&args).await
}

fn asked_for_the_fingerprint(fx: &Fx) -> bool {
    fx.subs()
        .iter()
        .any(|s| s.contains("wrapt-server move fingerprint"))
}

#[tokio::test]
async fn a_home_network_server_waiting_for_its_computer_prints_its_fingerprint() {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned(
        "exec-server-wrapt-server-move",
        "out",
        &format!("fingerprint: {SHOWN}\n"),
    );
    let (code, out, err) = up_waiting(&fx, inst.port, true).await;
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("Wrapt is waiting for the computer that created it"),
        "{out}"
    );
    assert!(out.contains(&format!("fingerprint: {SHOWN}\n")), "{out}");
    assert!(
        out.contains("Settings → Move Wrapt asks for this fingerprint"),
        "{out}"
    );
    assert!(asked_for_the_fingerprint(&fx), "{:?}", fx.subs());
    let seen = all_text(&[&out, &err, &call_text(&fx)]);
    assert!(!seen.contains(PRESET_HASH), "the hash leaked: {seen}");

    // `status` shows it again while the server still waits.
    let (code, out, err) = fx.wp(&["server", "status"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(&format!("fingerprint: {SHOWN}")), "{out}");
    // Once an administrator exists the hash file is gone, and so is the fingerprint.
    std::fs::remove_file(fx.home.join("setup.env")).unwrap();
    let (_, out, _) = fx.wp(&["server", "status"]).await;
    assert!(!out.contains("fingerprint"), "{out}");
}

#[tokio::test]
async fn a_server_with_its_own_domain_prints_no_fingerprint() {
    let fx = Fx::new();
    let inst = instance().await;
    fx.canned(
        "exec-server-wrapt-server-move",
        "out",
        &format!("fingerprint: {SHOWN}\n"),
    );
    let (code, out, err) = up_waiting(&fx, inst.port, false).await;
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains("fingerprint"), "{out}");
    assert!(!asked_for_the_fingerprint(&fx), "{:?}", fx.subs());
    let (_, out, _) = fx.wp(&["server", "status"]).await;
    assert!(!out.contains("fingerprint"), "{out}");
}

#[tokio::test]
async fn a_server_that_cannot_show_a_fingerprint_says_so_and_still_succeeds() {
    for (ext, text) in [
        ("out", "fingerprint: not-one\n"),
        ("out", "something else\n"),
        ("code", "1"),
    ] {
        let fx = Fx::new();
        let inst = instance().await;
        fx.canned("exec-server-wrapt-server-move", ext, text);
        let (code, out, err) = up_waiting(&fx, inst.port, true).await;
        assert_eq!(code, 0, "{text}: {err}");
        assert!(
            out.contains("This server cannot show a fingerprint"),
            "{text}: {out}"
        );
        assert!(!out.contains("fingerprint: "), "{text}: {out}");
    }
}
