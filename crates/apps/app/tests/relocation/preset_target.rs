//! OV4g F2 (plan D3, task 10): a server that a move creates is started from the
//! files `wrapt server up` writes (`setup.env` with the setup code's hash, `pairing.env` with
//! `target_env`), read by the real configuration loader. A source that holds the setup code
//! connects to it (`hello` and `claim`), and the runner link hub starts with the stable address.
//!
//! Plan `2026-12-14-move-key-verifier` T6: a server armed by an earlier source (the SHA-256 of a
//! `wsetup_` code, [`CODE`]) is still moved into with that code; a server armed with a move key's
//! hash is moved into with the key, and the key's text never sets the server up.

use sqlx::query_scalar;
use wrapt_relocation_api::{env_file_text, setup_env, target_env};
use wrapt_runner_pairing::LinkDirection;

use crate::tgt::Target;

/// A fictional setup code an earlier source made; only its SHA-256 reached the server.
const CODE: &str = "wsetup_ZmljdGlvbmFsLWNvZGUtZm9yLXRlc3RzLW9ubHktMTIzNDU";
/// A fictional move key, as a current source makes it for a server it creates.
const MOVE_KEY: &str = "wmovekey_ZmljdGlvbmFsLW1vdmUta2V5LWZvci10ZXN0cy0zMmI";
const PUBLIC: &str = "https://wrapt.example.com";
/// The seat key a generated server's keys provide: base64 of 32 bytes.
fn seat_key() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b"fictional-link-seat-key-32-bytes")
}

fn hash_hex() -> String {
    wrapt_relocation::crypto::hex_encode(&wrapt_relocation::crypto::sha256(CODE.as_bytes()))
}

fn move_key_hash_hex() -> String {
    let key = wrapt_relocation::crypto::SetupCode::parse(MOVE_KEY);
    assert!(key.is_move_key());
    wrapt_relocation::crypto::hex_encode(&key.published_hash())
}

/// The environment of the `server` container of a generated stack: `setup.env` and `pairing.env`
/// as the CLI writes them, parsed the way Compose reads an `env_file`, plus the origin settings
/// the compose file derives from `WRAPT_PUBLIC_URL` and the seat key of the generated keys.
fn generated_settings() -> Vec<(String, String)> {
    generated_settings_with(&hash_hex())
}

fn generated_settings_with(hash: &str) -> Vec<(String, String)> {
    let files = format!(
        "{}{}",
        env_file_text(&setup_env(hash)),
        env_file_text(&target_env(PUBLIC))
    );
    let mut pairs: Vec<(String, String)> = files
        .lines()
        .map(|line| {
            let (k, v) = line.split_once('=').expect("NAME=value");
            (k.to_owned(), v.to_owned())
        })
        .collect();
    pairs.push((
        "WRAPT__IDENTITY__PUBLIC_ORIGIN".to_owned(),
        PUBLIC.to_owned(),
    ));
    pairs.push(("WRAPT__HTTP__APP_ORIGIN".to_owned(), PUBLIC.to_owned()));
    pairs.push(("WRAPT__THREADS__SEAT_KEY".to_owned(), seat_key()));
    pairs
}

async fn preset_target() -> Target {
    preset_target_with(generated_settings()).await
}

async fn preset_target_with(settings: Vec<(String, String)>) -> Target {
    let pairs: Vec<(&str, &str)> = settings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    Target::preset(&pairs).await
}

async fn live_tokens(t: &Target) -> i64 {
    query_scalar("SELECT count(*) FROM identity.setup_token WHERE used_at IS NULL")
        .fetch_one(t.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_source_holding_the_code_connects_to_a_target_started_from_the_generated_files() {
    let t = preset_target().await;
    // The start armed exactly one setup token: the preset hash, and no random link.
    let hashes =
        t.t.app
            .platform
            .identity
            .instance()
            .live_token_hashes()
            .await
            .unwrap();
    assert_eq!(hashes.len(), 1);
    let stored: String = hashes[0].1.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(stored, hash_hex());
    // `hello` then `claim` with the code: the source builds its keys from the code alone.
    let connected = wrapt_relocation::client::connect(&t.wire, CODE, &t.params())
        .await
        .expect("hello and claim");
    assert_eq!(t.receive_state().await, "claimed");
    let _ = connected;
    // The claim burned the token: nothing is left to set up from the page.
    assert_eq!(live_tokens(&t).await, 0);
}

#[tokio::test]
async fn a_source_holding_the_move_key_connects_and_the_keys_text_never_sets_the_server_up() {
    let t = preset_target_with(generated_settings_with(&move_key_hash_hex())).await;
    let hashes =
        t.t.app
            .platform
            .identity
            .instance()
            .live_token_hashes()
            .await
            .unwrap();
    assert_eq!(hashes.len(), 1);
    let stored: String = hashes[0].1.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(stored, move_key_hash_hex());
    // The setup page hashes text: neither the key's text nor anything else known matches.
    for text in [MOVE_KEY, &move_key_hash_hex()] {
        assert!(
            t.t.app
                .platform
                .identity
                .instance()
                .exchange(text)
                .await
                .is_err(),
            "{text} is not a setup code"
        );
    }
    // The source that holds the key signs the handshake and claims.
    wrapt_relocation::client::connect(&t.wire, MOVE_KEY, &t.params())
        .await
        .expect("hello and claim with the move key");
    assert_eq!(t.receive_state().await, "claimed");
    assert_eq!(live_tokens(&t).await, 0);
}

#[tokio::test]
async fn another_code_is_refused_and_a_restart_never_arms_the_hash_again() {
    let t = preset_target().await;
    let wrong = "wsetup_QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU";
    let err = wrapt_relocation::client::connect(&t.wire, wrong, &t.params())
        .await
        .expect_err("an unknown code is refused");
    assert!(err.to_string().contains("unknown_code"), "{err}");
    wrapt_relocation::client::connect(&t.wire, CODE, &t.params())
        .await
        .unwrap();
    // The target process restarts (and arms what it arms at start): the claimed code is not live.
    let t = t.restart().await;
    wrapt_app::cli::setup_notice(&t.t.app).await.unwrap();
    let live =
        t.t.app
            .platform
            .identity
            .instance()
            .live_token_hashes()
            .await
            .unwrap();
    assert!(
        live.iter()
            .all(|(_, h)| h.iter().map(|b| format!("{b:02x}")).collect::<String>() != hash_hex()),
        "the preset hash is never re-armed"
    );
}

#[tokio::test]
async fn the_link_hub_starts_with_the_stable_address_and_the_sandbox_listener() {
    let t = preset_target().await;
    let platform = &t.t.app.platform;
    // `pairing.env`: the sandbox listener on the port threads use for the core.
    assert_eq!(
        platform.server.sandbox_listen,
        Some("127.0.0.1:8081".parse().unwrap())
    );
    // The hub binds where the listener is (an ephemeral loopback port stands in for 8081, which
    // other tests of this machine may hold) and starts: the link key is sealed under the seat key.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sandbox = listener.local_addr().unwrap();
    let hub = wrapt_app::modules::threads::start_link_hub(
        &t.t.app,
        sandbox,
        wrapt_threads::runner::link::LinkOptions::default(),
    )
    .await
    .expect("the link hub starts");
    // `core_url` is the public address, so a new code pairing is `runner_dials`.
    let runtime = platform
        .threads
        .pairing_runtime
        .get()
        .expect("the pairing runtime exists once the hub started");
    assert_eq!(runtime.settings().core_url.as_deref(), Some(PUBLIC));
    assert_eq!(
        runtime.settings().code_direction(),
        LinkDirection::RunnerDials
    );
    hub.stop().await;
}

#[tokio::test]
async fn the_server_assets_are_public_on_the_full_app() {
    let t = preset_target().await;
    for (path, kind) in [
        ("/move/install-server.sh", "text/x-shellscript"),
        ("/move/aws-wrapt.yaml", "application/yaml"),
        ("/move/wrapt-chart.tgz", "application/gzip"),
    ] {
        let request = axum::http::Request::builder()
            .uri(path)
            .body(axum::body::Body::empty())
            .unwrap();
        let app = t.wire.0.lock().unwrap().clone();
        let response = crate::support::send(&app, request, Some("203.0.113.9")).await;
        assert_eq!(response.status(), 200, "{path}");
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with(kind),
            "{path}"
        );
    }
}
