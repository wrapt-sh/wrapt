use super::*;
use secrecy::ExposeSecret;
use wrapt_threadd::protocol::SandboxCredentials;

#[test]
fn core_credentials_fixture_and_debug_redact_all_tokens() {
    let c: SandboxCredentials = serde_json::from_value(fixture("sandbox_credentials")).unwrap();
    assert_eq!(c.agent.grant_id, "gr_fictional_1");
    let debug = format!("{c:?}");
    for token in ["hrn_agt_fictional-agent-token", "fictional-acme-token"] {
        assert!(!debug.contains(token));
    }
}

#[tokio::test]
async fn adoption_delivery_permissions_rotation_removal_and_scrub() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(credential("fictional-wrapt-token", true)).await;
    barrier(&mut p).await;
    assert_eq!(
        std::fs::read_to_string(&cfg.credentials_file).unwrap(),
        "WRAPT_TOKEN=fictional-wrapt-token\nWRAPT_SANDBOX=th-12\nACME_API_TOKEN=fictional-acme-token\nACME_API_URL=https://acme.example\nACME_BASE_URL=https://acme.example\n"
    );
    assert_mode(&cfg.credentials_file, 0o600);
    let env = s.handle.credentials().environment().await.unwrap();
    assert!(!env.contains_key("WRAPT_TOKEN"));
    assert_eq!(env["ACME_BASE_URL"].expose_secret(), "https://acme.example");
    assert!(!format!("{env:?}").contains("fictional-wrapt-token"));
    p.send(credential("fictional-next-token", false)).await;
    barrier(&mut p).await;
    assert_eq!(
        std::fs::read_to_string(&cfg.credentials_file).unwrap(),
        "WRAPT_TOKEN=fictional-next-token\nWRAPT_SANDBOX=th-12\n"
    );
    assert_eq!(s.handle.credentials().environment().await.unwrap().len(), 0);
    assert!(
        s.handle
            .seats()
            .scrub(Duration::from_secs(1))
            .await
            .error
            .is_none()
    );
    assert!(!cfg.credentials_file.exists());
    assert!(s.handle.credentials().environment().await.is_none());
    // In-flight deliveries cannot restore a scrubbed credential.
    p.send(credential("fictional-late-token", true)).await;
    barrier(&mut p).await;
    assert!(!cfg.credentials_file.exists());
    s.shutdown().await;
}

#[tokio::test]
async fn refresh_after_expiry_revocation_and_new_binding() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    let mut c = credential("fictional-short-token", false);
    let now = wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock).as_jiff();
    c["agent"]["refresh_after"] = now
        .checked_add(Duration::from_millis(80))
        .unwrap()
        .to_string()
        .into();
    c["agent"]["expires_at"] = now
        .checked_add(Duration::from_millis(180))
        .unwrap()
        .to_string()
        .into();
    p.send(c).await;
    barrier(&mut p).await;
    assert!(cfg.credentials_file.exists());
    assert_eq!(p.kind("need_credentials").await["generation"], 3);
    tokio::time::sleep(Duration::from_millis(210)).await;
    assert!(s.handle.credentials().environment().await.is_none());
    assert!(!cfg.credentials_file.exists());
    p.send(credential("fictional-refreshed-token", true)).await;
    barrier(&mut p).await;
    p.send(json!({"t":"credentials_unavailable","reason":"grant_revoked"}))
        .await;
    barrier(&mut p).await;
    assert!(!cfg.credentials_file.exists());
    p.send(credential("fictional-revoked-token", true)).await;
    barrier(&mut p).await;
    assert!(s.handle.credentials().environment().await.is_none());
    bind(&mut p, 4, 4, "codex_auth_json").await;
    p.send(credential("fictional-new-binding-token", false))
        .await;
    barrier(&mut p).await;
    assert!(
        s.handle
            .credentials()
            .ensure(Duration::from_secs(1))
            .await
            .is_ok()
    );
    s.shutdown().await;
}

#[tokio::test]
async fn invalid_delivery_values_are_refused() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    let cases = [
        ("agent", "token", "fictional\nINJECT=yes"),
        ("agent", "token", ""),
        ("acme", "token", "fictional bad token"),
        ("acme", "base_url", "https://user:pass@acme.example"),
        ("acme", "base_url", "file:///tmp/fictional"),
        ("acme", "base_url", "https://acme.example/has space"),
        ("acme", "base_url", "https://@acme.example"),
    ];
    for (section, field, value) in cases {
        let mut c = credential("fictional-valid-token", true);
        match section {
            "acme" => c["credentials"]["acme-harness.acme"][field] = value.into(),
            _ => c[section][field] = value.into(),
        }
        p.send(c).await;
        barrier(&mut p).await;
        assert!(
            !cfg.credentials_file.exists(),
            "accepted invalid {section}.{field}"
        );
    }
    s.shutdown().await;
}

#[tokio::test]
async fn retries_no_answer_unavailable_unknown_and_stale_generation() {
    let dir = temp();
    let cfg = settings(dir.path());
    let config = wrapt_threadd::agent::Config {
        credentials_request_timeout: Duration::from_millis(30),
        credentials_retry_initial: Duration::from_millis(20),
        credentials_retry_max: Duration::from_millis(50),
        ..Default::default()
    };
    let s = Service::start_with_config(cfg.clone(), State::default(), config)
        .await
        .unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    assert_eq!(p.kind("need_credentials").await["generation"], 3); // no answer retries
    for reason in ["unknown", "unavailable"] {
        p.send(json!({"t":"credentials_unavailable","reason":reason}))
            .await;
        assert_eq!(p.kind("need_credentials").await["generation"], 3);
    }
    p.send(json!({"t":"credentials_unavailable","reason":"stale_generation"}))
        .await;
    barrier(&mut p).await;
    no_message(&mut p, "need_credentials", Duration::from_millis(100)).await;
    bind(&mut p, 4, 4, "codex_auth_json").await;
    p.send(credential("fictional-generation-four", false)).await;
    barrier(&mut p).await;
    s.shutdown().await;
}

#[tokio::test]
async fn a_retryable_refusal_keeps_the_current_credentials_and_asks_again() {
    let dir = temp();
    let cfg = settings(dir.path());
    let config = wrapt_threadd::agent::Config {
        credentials_request_timeout: Duration::from_millis(30),
        credentials_retry_initial: Duration::from_millis(20),
        credentials_retry_max: Duration::from_millis(50),
        ..Default::default()
    };
    let s = Service::start_with_config(cfg.clone(), State::default(), config)
        .await
        .unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(credential("fictional-current-token", false)).await;
    barrier(&mut p).await;
    assert!(cfg.credentials_file.exists());
    // The relay maps an owner change mid-call (`scrub_pending`) to `unavailable`.
    p.send(json!({"t":"credentials_unavailable","reason":"unavailable"}))
        .await;
    barrier(&mut p).await;
    assert!(
        cfg.credentials_file.exists(),
        "a retryable refusal must not delete the current credentials"
    );
    assert!(s.handle.credentials().environment().await.is_some());
    assert_eq!(p.kind("need_credentials").await["generation"], 3);
    s.shutdown().await;
}

#[tokio::test]
async fn ensure_requests_credentials_and_concurrent_callers_share_request() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(credential("fictional-current-token", false)).await;
    barrier(&mut p).await;
    let credentials = s.handle.credentials();
    let (a, b) = tokio::join!(
        credentials.ensure(Duration::from_secs(1)),
        credentials.ensure(Duration::from_secs(1))
    );
    assert!(a.is_ok());
    assert!(b.is_ok());
    assert_eq!(p.kind("need_credentials").await["generation"], 3);
    no_message(&mut p, "need_credentials", Duration::from_millis(40)).await;
    s.shutdown().await;
}

#[tokio::test]
async fn secret_deliveries_do_not_enter_archive_broadcast_and_invalid_refresh_preserves_valid_token()
 {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    let mut archive = s.handle.subscribe_deferred();
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(credential("fictional-good-token", false)).await;
    barrier(&mut p).await;
    let mut invalid = credential("fictional-invalid\nTOKEN=bad", true);
    invalid["credentials"]["acme-harness.acme"]["token"] = "fictional-valid-acme".into();
    p.send(invalid).await;
    barrier(&mut p).await;
    assert_eq!(
        std::fs::read_to_string(&cfg.credentials_file).unwrap(),
        "WRAPT_TOKEN=fictional-good-token\nWRAPT_SANDBOX=th-12\n"
    );
    assert!(archive.try_recv().is_err());
    s.shutdown().await;
}

fn with_github(mut c: Value, token: &str, refresh_in: u64, expires_in: u64) -> Value {
    let now = wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock).as_jiff();
    c["github"] = json!({
        "token": token,
        "expires_at": now.checked_add(Duration::from_secs(expires_in)).unwrap(),
        "refresh_after": now.checked_add(Duration::from_secs(refresh_in)).unwrap(),
        "repositories": ["wrapt-example/shop"],
    });
    c["github_denied"] = json!(["wrapt-example/other"]);
    c
}

fn github_file(cfg: &Settings) -> std::path::PathBuf {
    cfg.credentials_file
        .with_file_name("github-credential.json")
}

#[test]
fn github_credential_debug_redacts_the_token() {
    let c: SandboxCredentials = serde_json::from_value(with_github(
        credential("fictional-agent-token", false),
        "ghs_fictional_installation",
        100,
        200,
    ))
    .unwrap();
    assert!(!format!("{c:?}").contains("ghs_fictional_installation"));
    // An older core's answer without the keys is the "no App" outcome.
    let old: SandboxCredentials =
        serde_json::from_value(credential("fictional-agent-token", false)).unwrap();
    assert!(old.github.is_none() && old.github_denied.is_empty());
    // D3: absent parses as empty; a list parses as given.
    assert!(old.github_public_read_only.is_empty());
    let mut restricted = credential("fictional-agent-token", false);
    restricted["github_public_read_only"] = json!(["acme/docs"]);
    let restricted: SandboxCredentials = serde_json::from_value(restricted).unwrap();
    assert_eq!(restricted.github_public_read_only, ["acme/docs"]);
}

#[tokio::test]
async fn github_file_carries_public_read_only_and_public_only_delivery_has_an_empty_token() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    let file = github_file(&cfg);
    // Mixed: token plus the read-only list.
    let mut mixed = with_github(
        credential("fictional-wrapt-token", false),
        "ghs_fictional_installation",
        1800,
        3600,
    );
    mixed["github_public_read_only"] = json!(["acme/docs"]);
    p.send(mixed).await;
    barrier(&mut p).await;
    let json: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(json["token"], "ghs_fictional_installation");
    assert_eq!(json["public_read_only"], json!(["acme/docs"]));
    // Unrestricted: the key is an empty list.
    p.send(with_github(
        credential("fictional-wrapt-token", false),
        "ghs_fictional_installation",
        1800,
        3600,
    ))
    .await;
    barrier(&mut p).await;
    let json: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(json["public_read_only"], json!([]));
    // Public-only: github null, list non-empty: the file is written with an empty token.
    let mut only = credential("fictional-wrapt-token", false);
    only["github_public_read_only"] = json!(["acme/docs", "acme/site"]);
    p.send(only).await;
    barrier(&mut p).await;
    let json: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(json["token"], "");
    assert_eq!(json["public_read_only"], json!(["acme/docs", "acme/site"]));
    assert!(json["expires_at"].as_str().is_some());
    assert_mode(&file, 0o600);
    let access = s
        .handle
        .credentials()
        .github_access(3, Duration::from_secs(1))
        .await
        .unwrap();
    assert!(!access.has_token && access.covered.is_empty());
    // An invalid repository name in the list refuses the delivery; the file stays as it was.
    let mut bad = credential("fictional-wrapt-token", false);
    bad["github_public_read_only"] = json!(["not a repository"]);
    p.send(bad).await;
    barrier(&mut p).await;
    let json: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(json["public_read_only"], json!(["acme/docs", "acme/site"]));
    // Removed with the rest on scrub.
    assert!(
        s.handle
            .seats()
            .scrub(Duration::from_secs(1))
            .await
            .error
            .is_none()
    );
    assert!(!file.exists() && !cfg.credentials_file.exists());
    s.shutdown().await;
}

#[tokio::test]
async fn delivery_with_github_writes_credential_file() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(with_github(
        credential("fictional-wrapt-token", false),
        "ghs_fictional_installation",
        1800,
        3600,
    ))
    .await;
    barrier(&mut p).await;
    let file = github_file(&cfg);
    let text = std::fs::read_to_string(&file).unwrap();
    let json: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["token"], "ghs_fictional_installation");
    assert_eq!(json["repositories"], json!(["wrapt-example/shop"]));
    assert_eq!(json["denied"], json!(["wrapt-example/other"]));
    assert!(json["expires_at"].as_str().is_some());
    assert_mode(&file, 0o600);
    // The agent's own file is unchanged in shape and holds no GitHub token.
    let env = std::fs::read_to_string(&cfg.credentials_file).unwrap();
    assert_eq!(
        env,
        "WRAPT_TOKEN=fictional-wrapt-token\nWRAPT_SANDBOX=th-12\n"
    );
    // The barrier's view: the delivery of generation 3 covers the shop repository.
    let access = s
        .handle
        .credentials()
        .github_access(3, Duration::from_secs(1))
        .await
        .unwrap();
    assert!(access.has_token);
    assert_eq!(access.covered, ["wrapt-example/shop"]);
    assert_eq!(access.denied, ["wrapt-example/other"]);
    assert!(
        s.handle
            .credentials()
            .github_access(4, Duration::from_millis(50))
            .await
            .is_none(),
        "another generation's barrier does not see this delivery"
    );
    // A later delivery without GitHub removes the file (the explicit "no App" outcome).
    p.send(credential("fictional-next-token", false)).await;
    barrier(&mut p).await;
    assert!(!file.exists());
    let access = s
        .handle
        .credentials()
        .github_access(3, Duration::from_secs(1))
        .await
        .unwrap();
    assert!(!access.has_token);
    // An invalid GitHub token is refused and nothing is written.
    p.send(with_github(
        credential("fictional-third-token", false),
        "ghs_bad token",
        1800,
        3600,
    ))
    .await;
    barrier(&mut p).await;
    assert!(!file.exists());
    s.shutdown().await;
}

#[tokio::test]
async fn scrub_removes_github_file() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    let c = with_github(
        credential("fictional-wrapt-token", false),
        "ghs_fictional_one",
        1800,
        3600,
    );
    p.send(c.clone()).await;
    barrier(&mut p).await;
    let file = github_file(&cfg);
    assert!(file.exists());
    assert!(
        s.handle
            .seats()
            .scrub(Duration::from_secs(1))
            .await
            .error
            .is_none()
    );
    assert!(!file.exists() && !cfg.credentials_file.exists());
    // In-flight deliveries cannot restore a scrubbed credential.
    p.send(c.clone()).await;
    barrier(&mut p).await;
    assert!(!file.exists());
    // A new binding starts clean; a stale-generation answer and a revocation remove it again.
    bind(&mut p, 4, 4, "codex_auth_json").await;
    p.send(c.clone()).await;
    barrier(&mut p).await;
    assert!(file.exists());
    bind(&mut p, 5, 5, "codex_auth_json").await;
    assert!(!file.exists(), "a new binding drops the previous delivery");
    p.send(c).await;
    barrier(&mut p).await;
    assert!(file.exists());
    p.send(json!({"t":"credentials_unavailable","reason":"stale_generation"}))
        .await;
    barrier(&mut p).await;
    assert!(!file.exists());
    s.shutdown().await;
}

#[tokio::test]
async fn refresh_at_is_earliest_refresh_after() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    // The agent token refreshes in 150 s; GitHub's refresh comes first (150 ms).
    let mut c = with_github(
        credential("fictional-wrapt-token", false),
        "ghs_fictional_one",
        1800,
        3600,
    );
    let now = wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock).as_jiff();
    c["github"]["refresh_after"] = now
        .checked_add(Duration::from_millis(150))
        .unwrap()
        .to_string()
        .into();
    p.send(c).await;
    barrier(&mut p).await;
    no_message(&mut p, "need_credentials", Duration::from_millis(60)).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), p.kind("need_credentials"))
            .await
            .unwrap()["generation"],
        3,
        "GitHub's refresh_after triggers the next request"
    );
    s.shutdown().await;
}

fn with_credentials(mut c: Value, credentials: Value) -> Value {
    c["credentials"] = credentials;
    c
}

#[allow(clippy::needless_pass_by_value)]
fn generic(token: &str, url: &str, env: Value) -> Value {
    json!({"provider":"acme","token":token,"base_url":url,"env":env})
}

/// Two harnesses deliver their own variables, qualified ids included; every token is redacted
/// in Debug output.
#[tokio::test]
async fn os7d_two_harness_credentials_deliver_their_own_variables() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    let c = with_credentials(
        credential("fictional-wrapt-token", false),
        json!({
            "acme.crm": {"provider":"crm","token":"fictional-acme-token","base_url":"https://crm.example",
                         "env":{"ACME_TOKEN":"token","ACME_URL":"base_url"}},
            "beta.crm": {"provider":"crm2","token":"fictional-beta-token","base_url":"https://crm2.example",
                         "env":{"BETA_TOKEN":"token"}},
        }),
    );
    p.send(c).await;
    barrier(&mut p).await;
    assert_eq!(
        std::fs::read_to_string(&cfg.credentials_file).unwrap(),
        "WRAPT_TOKEN=fictional-wrapt-token\nWRAPT_SANDBOX=th-12\nACME_TOKEN=fictional-acme-token\nACME_URL=https://crm.example\nBETA_TOKEN=fictional-beta-token\n"
    );
    let environment = s.handle.credentials().environment().await.unwrap();
    assert_eq!(
        environment["BETA_TOKEN"].expose_secret(),
        "fictional-beta-token"
    );
    let debug = format!("{environment:?}");
    assert!(!debug.contains("fictional-acme-token") && !debug.contains("fictional-beta-token"));
    let parsed: SandboxCredentials = serde_json::from_value(with_credentials(
        credential("t", false),
        json!({"a.b": generic("fictional-secret-x", "https://a.example", json!({"A":"token"}))}),
    ))
    .unwrap();
    assert!(!format!("{parsed:?}").contains("fictional-secret-x"));
    s.shutdown().await;
}

/// A delivery that cannot be written safely is refused whole, as an invalid agent token is:
/// two credentials filling one variable with different values, a bad variable name, a reserved
/// name, an unknown field and an invalid token or URL.
#[tokio::test]
async fn os7d_invalid_generic_credentials_are_refused() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    let good = |env: Value| generic("fictional-token-ok", "https://ok.example", env);
    let cases = [
        json!({"a.x": good(json!({"SAME":"token"})),
               "b.x": generic("fictional-other", "https://ok.example", json!({"SAME":"token"}))}),
        json!({"a.x": good(json!({"bad name":"token"}))}),
        json!({"a.x": good(json!({"1BAD":"token"}))}),
        json!({"a.x": good(json!({"WRAPT_TOKEN":"token"}))}),
        json!({"a.x": good(json!({"PATH":"token"}))}),
        json!({"a.x": good(json!({"LD_PRELOAD":"token"}))}),
        json!({"a.x": good(json!({"X":"secret"}))}),
        json!({"a.x": generic("bad token", "https://ok.example", json!({"X":"token"}))}),
        json!({"a.x": generic("fictional-token-ok", "https://u:p@ok.example", json!({"X":"base_url"}))}),
        // Collides with a variable that `credential(.., true)` already fills.
        json!({"a.x": good(json!({"ACME_API_TOKEN":"token"}))}),
    ];
    for (i, credentials) in cases.into_iter().enumerate() {
        let mut c = credential("fictional-valid-token", true);
        for (id, delivered) in credentials.as_object().unwrap() {
            c["credentials"][id] = delivered.clone();
        }
        p.send(c).await;
        barrier(&mut p).await;
        assert!(!cfg.credentials_file.exists(), "accepted invalid case {i}");
    }
    s.shutdown().await;
}

async fn refresh_command(p: &mut Peer, seq: u64) {
    p.send(json!({"t":"commands","commands":[{"seq":seq,"generation":3,"kind":"refresh_credentials"}]}))
        .await;
}

/// The command's acknowledgement and the new request arrive in either order.
async fn ack_and_request(p: &mut Peer, generation: u64) -> Value {
    let (mut ack, mut need) = (None, false);
    while ack.is_none() || !need {
        let v = p.next().await;
        match v["t"].as_str() {
            Some("ack") => ack = Some(v),
            Some("need_credentials") => {
                assert_eq!(v["generation"], generation);
                need = true;
            }
            _ => {}
        }
    }
    ack.unwrap()
}

#[tokio::test]
async fn refresh_command_requests_credentials_at_once_and_acknowledges_ok() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(credential("fictional-wrapt-token", false)).await;
    barrier(&mut p).await;
    no_message(&mut p, "need_credentials", Duration::from_millis(40)).await;
    refresh_command(&mut p, 1).await;
    assert_eq!(
        ack_and_request(&mut p, 3).await,
        json!({"t":"ack","seq":1,"outcome":"ok"})
    );
    // A repeated seq is the same command: acknowledged again, nothing new is requested.
    p.send(credential("fictional-next-token", false)).await;
    barrier(&mut p).await;
    refresh_command(&mut p, 1).await;
    assert_eq!(p.kind("ack").await["outcome"], "ok");
    no_message(&mut p, "need_credentials", Duration::from_millis(40)).await;
    // The agent credential stays; the command scrubs nothing.
    assert!(cfg.credentials_file.exists());
    s.shutdown().await;
}

#[tokio::test]
async fn refresh_then_a_delivery_without_github_removes_the_github_file() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(with_github(
        credential("fictional-wrapt-token", false),
        "ghs_fictional_installation",
        1800,
        3600,
    ))
    .await;
    barrier(&mut p).await;
    assert!(github_file(&cfg).exists());
    refresh_command(&mut p, 1).await;
    assert_eq!(ack_and_request(&mut p, 3).await["outcome"], "ok");
    p.send(credential("fictional-next-token", false)).await;
    barrier(&mut p).await;
    assert!(!github_file(&cfg).exists());
    assert!(cfg.credentials_file.exists());
    s.shutdown().await;
}

#[tokio::test]
async fn a_reply_to_a_request_sent_before_a_refresh_never_installs_github() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    // The binding's request is in flight.
    bind(&mut p, 3, 3, "codex_auth_json").await;
    refresh_command(&mut p, 1).await;
    assert_eq!(p.kind("ack").await["outcome"], "ok");
    // The in-flight request absorbs nothing: no second request while it is outstanding.
    no_message(&mut p, "need_credentials", Duration::from_millis(40)).await;
    // The delayed reply carries a token: agent credential applied, GitHub not installed.
    p.send(with_github(
        credential("fictional-old-reply", false),
        "ghs_fictional_stale",
        1800,
        3600,
    ))
    .await;
    assert_eq!(p.kind("need_credentials").await["generation"], 3);
    barrier(&mut p).await;
    assert!(!github_file(&cfg).exists());
    assert!(
        std::fs::read_to_string(&cfg.credentials_file)
            .unwrap()
            .contains("fictional-old-reply")
    );
    // The reply to the new request installs.
    p.send(with_github(
        credential("fictional-new-reply", false),
        "ghs_fictional_fresh",
        1800,
        3600,
    ))
    .await;
    barrier(&mut p).await;
    let json: Value =
        serde_json::from_str(&std::fs::read_to_string(github_file(&cfg)).unwrap()).unwrap();
    assert_eq!(json["token"], "ghs_fictional_fresh");
    no_message(&mut p, "need_credentials", Duration::from_millis(40)).await;
    s.shutdown().await;
}

fn echoing(mut reply: Value, request: &Value) -> Value {
    reply["request"] = request.clone();
    reply
}

#[tokio::test]
async fn need_credentials_carries_increasing_request_numbers() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(echoing(
        credential("fictional-wrapt-token", false),
        &json!(1),
    ))
    .await;
    barrier(&mut p).await;
    refresh_command(&mut p, 1).await;
    let second = p.kind("need_credentials").await;
    assert_eq!(second["request"], 2);
    assert_eq!(second["generation"], 3);
    s.shutdown().await;
}

#[tokio::test]
async fn a_late_reply_cannot_reinstall_github_after_a_newer_reply_removed_it() {
    let dir = temp();
    let cfg = settings(dir.path());
    let config = wrapt_threadd::agent::Config {
        credentials_request_timeout: Duration::from_millis(250),
        credentials_retry_initial: Duration::from_millis(20),
        credentials_retry_max: Duration::from_millis(50),
        ..Default::default()
    };
    let s = Service::start_with_config(cfg.clone(), State::default(), config)
        .await
        .unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(echoing(
        with_github(
            credential("fictional-wrapt-token", false),
            "ghs_fictional_installation",
            1800,
            3600,
        ),
        &json!(1),
    ))
    .await;
    barrier(&mut p).await;
    assert!(github_file(&cfg).exists());
    // Request A is in flight when a refresh arrives; it times out and B follows.
    refresh_command(&mut p, 1).await;
    let a = p.kind("need_credentials").await;
    refresh_command(&mut p, 2).await;
    let b = p.kind("need_credentials").await;
    assert_ne!(a["request"], b["request"]);
    // B's reply (revocation pending, no GitHub) arrives first and removes the file.
    p.send(echoing(
        credential("fictional-b-token", false),
        &b["request"],
    ))
    .await;
    barrier(&mut p).await;
    assert!(!github_file(&cfg).exists());
    // A's late reply still carries the old token: it is superseded.
    p.send(echoing(
        with_github(
            credential("fictional-a-token", false),
            "ghs_fictional_stale_old",
            1800,
            3600,
        ),
        &a["request"],
    ))
    .await;
    barrier(&mut p).await;
    assert!(!github_file(&cfg).exists());
    let file = std::fs::read_to_string(&cfg.credentials_file).unwrap();
    assert!(file.contains("fictional-b-token"), "{file}");
    s.shutdown().await;
}
