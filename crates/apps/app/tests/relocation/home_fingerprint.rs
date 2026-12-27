//! ADR-0125 R1, closed on 2026-12-18: a
//! server on the home network that a move creates is connected only with the fingerprint it
//! printed where it was installed. An impostor that read the published hash, and that the
//! source reaches at the server's private address, answers `hello` with a valid MAC but cannot
//! sign with the real server's target key: it gets no claim and no part of the bundle.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_relocation::client::{Transport, WireRequest};
use wrapt_relocation::crypto::{Ephemeral, SetupKey, b64_decode, b64_encode, hex_decode, sha256};
use wrapt_relocation_api::protocol::HelloRequestV1;

use crate::servers::{Sw, published, start_target, start_target_with, sw};
use crate::tgt::Target;

const SERVERS: &str = "/api/v1/admin/move/servers";
const HOME: &str = "https://wrapt.local";

/// The seal key of a machine that is not the new server (fictional, 32 bytes).
fn impostor_seal_key() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b"fictional-impostor-seal-key-32by")
}

/// Creates "Your own server" on the home network through the route; returns its id and the hash
/// its install command publishes.
pub(crate) async fn create_home(s: &Sw) -> (String, String) {
    let (status, answer) = s
        .maya(
            "POST",
            SERVERS,
            Some(json!({
                "provider": "own", "name": "home-box",
                "address": {"kind": "home_network", "host": "wrapt.local", "files_host": "files.wrapt.local"},
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let id = answer["id"].as_str().unwrap().to_owned();
    let code = s
        .servers()
        .open_token(id.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    let hash = published(&code);
    assert!(answer["install_command"].as_str().unwrap().contains(&hash));
    (id, hash)
}

/// The job, until the server answers at its address (requested, waiting for TLS, answering).
pub(crate) async fn until_answering(s: &Sw, id: &str) {
    s.probe.up(HOME);
    for _ in 0..4 {
        s.tick().await;
    }
    assert_eq!(
        s.state(id).await,
        "answering",
        "the job never connects a home-network server by itself"
    );
}

pub(crate) async fn receives(target: &Target) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM relocation.receive")
        .fetch_one(target.t.test.admin())
        .await
        .unwrap()
}

pub(crate) async fn attempts(s: &Sw) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM relocation.attempt")
        .fetch_one(s.w.t.test.admin())
        .await
        .unwrap()
}

/// The fingerprint a server shows for the hash it is armed with, computed here from its public
/// target key as the plan specifies it (an independent check of the format): the first 60 bits
/// of `SHA-256(framed("wrapt-move.v1/target-key", public))` in Crockford base32, 4-4-4.
pub(crate) async fn shown_fingerprint(target: &Target, hash_hex: &str) -> String {
    let hash: [u8; 32] = hex_decode(hash_hex).unwrap().try_into().unwrap();
    let k = SetupKey::from_hash(hash);
    let eph = Ephemeral::generate().unwrap();
    let params = target.params();
    let hello = serde_json::to_vec(&HelloRequestV1 {
        proto: wrapt_relocation_api::PROTOCOL.to_owned(),
        code_id: k.code_id(),
        source_nonce: b64_encode(&[7u8; 16]),
        source_eph_pub: b64_encode(&eph.public()),
        source_origin: params.source_origin,
        source_release: params.source_release,
        migrations_max: params.migrations_max,
        bucket_prefix: params.bucket_prefix,
        features: vec!["source_proof".to_owned(), "target_key".to_owned()],
    })
    .unwrap();
    let response = target
        .wire
        .send(WireRequest {
            method: "POST".into(),
            path: wrapt_relocation::wire::hello_path(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: hello.into(),
        })
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    let answer: Value = serde_json::from_slice(&response.body).unwrap();
    let public = b64_decode(
        answer["target_key"]["public"]
            .as_str()
            .expect("the server shows its target key when asked"),
    )
    .unwrap();
    let label = b"wrapt-move.v1/target-key";
    let mut framed = Vec::new();
    for part in [&label[..], &public[..]] {
        framed.extend_from_slice(&(part.len() as u64).to_be_bytes());
        framed.extend_from_slice(part);
    }
    let digest = sha256(&framed);
    let bits = u64::from_be_bytes(digest[..8].try_into().unwrap()) >> 4;
    let alphabet = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let chars: String = (0..12)
        .map(|i| alphabet[((bits >> (55 - 5 * i)) & 31) as usize] as char)
        .collect();
    format!("{}-{}-{}", &chars[..4], &chars[4..8], &chars[8..])
}

#[tokio::test]
async fn an_impostor_with_the_published_hash_gets_nothing_and_the_admin_connects_the_real_server() {
    let s = sw().await;
    let (id, hash) = create_home(&s).await;
    let real = start_target(&hash).await;
    let seal = impostor_seal_key();
    let impostor =
        start_target_with(&hash, &[("WRAPT__RELOCATION__SEAL_KEY", seal.as_str())]).await;
    // On the home network the source's connection reaches the impostor.
    *s.late.wire.lock().unwrap() = Some(impostor.wire.clone());

    until_answering(&s, &id).await;
    assert_eq!(receives(&impostor).await, 0, "nothing was claimed");
    assert_eq!(attempts(&s).await, 0);

    // The admin types what the new server printed: the impostor cannot show it.
    let printed = shown_fingerprint(&real, &hash).await;
    let connect = format!("{SERVERS}/{id}:connect");
    let (status, body) = s
        .maya("POST", &connect, Some(json!({"fingerprint": printed})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "fingerprint_mismatch", "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("Nothing was sent"),
        "{body}"
    );
    assert_eq!(receives(&impostor).await, 0, "the impostor got no claim");
    assert_eq!(attempts(&s).await, 0);
    assert_eq!(s.state(&id).await, "answering", "the row is unchanged");
    assert!(
        s.late
            .used
            .lock()
            .unwrap()
            .iter()
            .all(|(_, via)| *via == wrapt_relocation_api::Via::HomeNetwork)
    );

    // The real server answers: typed in lower case with spaces, it connects.
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    let typed = printed.to_lowercase().replace('-', " ");
    let (status, view) = s
        .maya("POST", &connect, Some(json!({"fingerprint": typed})))
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["state"], "connected");
    assert_eq!(view["fingerprint"], printed.as_str());
    assert_eq!(real.receive_state().await, "claimed");
    assert_eq!(
        s.row_text(&id, "fingerprint").await.as_deref(),
        Some(printed.as_str())
    );
    let attempt: (String, Option<String>, Option<Uuid>) =
        sqlx::query_as("SELECT state, via, server_id FROM relocation.attempt")
            .fetch_one(s.w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(attempt.0, "draft");
    assert_eq!(attempt.1.as_deref(), Some("home_network"));
    assert_eq!(attempt.2, Some(id.parse().unwrap()));
    let audit: Value = sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action = 'move.target_connected'",
    )
    .fetch_one(s.w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(audit["fingerprint"], printed.as_str());
    assert!(!audit.to_string().contains("wmovekey_") && !audit.to_string().contains(&hash));
}

/// The fingerprint `real` prints, typed; the server connected through `:connect`.
pub(crate) async fn connect_real(s: &Sw, id: &str, real: &Target, hash: &str) -> Value {
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    let printed = shown_fingerprint(real, hash).await;
    let (status, view) = s
        .maya(
            "POST",
            &format!("{SERVERS}/{id}:connect"),
            Some(json!({"fingerprint": printed})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    view
}

// ---- the route's rules (plan T4) ----

#[tokio::test]
async fn connect_is_only_for_an_own_home_server_that_answers_and_reads_a_fingerprint() {
    let s = sw().await;
    // Your own server with its own domain is connected by the job, as before.
    let (status, own) = s
        .maya(
            "POST",
            SERVERS,
            Some(json!({"provider": "own", "name": "domain-box",
                "address": {"kind": "domain", "host": "wrapt.example.com"}})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{own}");
    let own = own["id"].as_str().unwrap().to_owned();
    let (status, body) = s
        .maya(
            "POST",
            &format!("{SERVERS}/{own}:connect"),
            Some(json!({"fingerprint": "K7QF-2M9X-HD4P"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "move_server_state");

    let (id, _) = create_home(&s).await;
    let connect = format!("{SERVERS}/{id}:connect");
    // Not answering yet.
    let (status, body) = s
        .maya(
            "POST",
            &connect,
            Some(json!({"fingerprint": "K7QF-2M9X-HD4P"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "move_server_state");
    // Not a fingerprint: 422 whatever the state.
    for typed in ["1234", "K7QF-2M9X-HD4", "K7QF-2M9X-HD4U", ""] {
        let (status, body) = s
            .maya("POST", &connect, Some(json!({"fingerprint": typed})))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{typed}: {body}");
        assert_eq!(
            body["reason"], "move_fingerprint_invalid",
            "{typed}: {body}"
        );
    }
    let (status, _) = s
        .maya(
            "POST",
            &connect,
            Some(json!({"fingerprint": "x".repeat(65)})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = s
        .maya(
            "POST",
            &connect,
            Some(json!({"fingerprint": "K7QF-2M9X-HD4P", "code": "x"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "unknown fields are refused"
    );
    let (status, _) = s
        .maya(
            "POST",
            &format!("{SERVERS}/{}:connect", Uuid::now_v7()),
            Some(json!({"fingerprint": "K7QF-2M9X-HD4P"})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_typo_claims_nothing_and_the_right_fingerprint_connects() {
    let s = sw().await;
    let (id, hash) = create_home(&s).await;
    let real = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    until_answering(&s, &id).await;
    let (_, view) = s.maya("GET", &format!("{SERVERS}/{id}"), None).await;
    assert_eq!(view["fingerprint"], Value::Null);
    assert_eq!(
        view["waiting_for"],
        "Type the fingerprint the new server printed."
    );
    let printed = shown_fingerprint(&real, &hash).await;
    // One character off.
    let last = printed.chars().last().unwrap();
    let typo = format!(
        "{}{}",
        &printed[..printed.len() - 1],
        if last == '0' { '1' } else { '0' }
    );
    let connect = format!("{SERVERS}/{id}:connect");
    let (status, body) = s
        .maya("POST", &connect, Some(json!({"fingerprint": typo})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "fingerprint_mismatch");
    assert_eq!(receives(&real).await, 0, "a typo claims nothing");
    assert_eq!(s.state(&id).await, "answering");
    assert!(
        s.servers().has_token(id.parse().unwrap()).await.unwrap(),
        "the code is kept for the next try"
    );
    let view = connect_real(&s, &id, &real, &hash).await;
    assert_eq!(view["state"], "connected");
    assert_eq!(view["fingerprint"], printed.as_str());
    assert!(!s.servers().has_token(id.parse().unwrap()).await.unwrap());
}

#[tokio::test]
async fn a_server_that_stops_answering_is_asked_again_and_one_that_is_not_new_fails() {
    let s = sw().await;
    let (id, hash) = create_home(&s).await;
    let real = start_target(&hash).await;
    until_answering(&s, &id).await;
    // Nothing answers at the address any more.
    let printed = shown_fingerprint(&real, &hash).await;
    let connect = format!("{SERVERS}/{id}:connect");
    let (status, body) = s
        .maya("POST", &connect, Some(json!({"fingerprint": printed})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "target_unreachable");
    assert_eq!(
        s.state(&id).await,
        "waiting_tls",
        "asked again from the start"
    );

    // It answers again, but somebody set it up meanwhile.
    crate::support::load_fixture_people(&real.t).await;
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    s.tick().await;
    assert_eq!(s.state(&id).await, "answering");
    let (status, body) = s
        .maya("POST", &connect, Some(json!({"fingerprint": printed})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "target_not_fresh");
    assert_eq!(s.state(&id).await, "failed");
    assert!(!s.servers().has_token(id.parse().unwrap()).await.unwrap());
}

// ---- one connect at a time, and the draft with its row (plan T5) ----

#[tokio::test]
async fn a_connect_that_holds_the_row_keeps_others_out_until_its_lease_runs_out() {
    let s = sw().await;
    let (id, hash) = create_home(&s).await;
    let real = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    until_answering(&s, &id).await;
    // Another connect is under way (its lease, as it wrote it).
    sqlx::query("UPDATE relocation.server SET connect_until = $2 WHERE id = $1")
        .bind(id.parse::<Uuid>().unwrap())
        .bind(crate::servers::at(&s, 300))
        .execute(s.w.t.test.admin())
        .await
        .unwrap();
    let printed = shown_fingerprint(&real, &hash).await;
    let connect = format!("{SERVERS}/{id}:connect");
    let (status, body) = s
        .maya("POST", &connect, Some(json!({"fingerprint": printed})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "move_server_state");
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("already connecting"),
        "{body}"
    );
    assert_eq!(receives(&real).await, 0);
    assert_eq!(s.state(&id).await, "answering");
    // The process that held it stopped: its lease runs out.
    s.advance(301);
    let (status, view) = s
        .maya("POST", &connect, Some(json!({"fingerprint": printed})))
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        s.row_text(&id, "connect_until").await,
        None,
        "the lease is given back"
    );
}

#[tokio::test]
async fn two_connects_at_once_connect_once_and_never_fail_the_server() {
    let s = sw().await;
    let (id, hash) = create_home(&s).await;
    let real = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    until_answering(&s, &id).await;
    let printed = shown_fingerprint(&real, &hash).await;
    let connect = format!("{SERVERS}/{id}:connect");
    let body = json!({"fingerprint": printed});
    let (a, b) = tokio::join!(
        s.maya("POST", &connect, Some(body.clone())),
        s.maya("POST", &connect, Some(body.clone())),
    );
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::CONFLICT],
        "{} {}",
        a.1,
        b.1
    );
    let refused = if a.0 == StatusCode::CONFLICT {
        &a.1
    } else {
        &b.1
    };
    assert_eq!(refused["reason"], "move_server_state", "{refused}");
    assert_eq!(s.state(&id).await, "connected");
    assert_eq!(attempts(&s).await, 1);
    assert_eq!(real.receive_state().await, "claimed");
}

/// Forwards to the new server, and releases the row on the source just before the claim
/// reaches it: the admin pressed Start over while the connect was under way.
struct ReleaseBeforeClaim {
    inner: crate::tgt::AppWire,
    platform: wrapt_app::Platform,
    server: Uuid,
}

#[async_trait::async_trait]
impl Transport for ReleaseBeforeClaim {
    async fn send(
        &self,
        request: WireRequest,
    ) -> Result<wrapt_relocation::client::WireResponse, wrapt_relocation::client::ClientError> {
        if request.path == wrapt_relocation::wire::claim_path() {
            self.platform
                .move_server_release(self.server)
                .await
                .expect("released");
        }
        self.inner.send(request).await
    }
}

#[tokio::test]
async fn a_server_released_during_the_connect_keeps_no_draft_and_the_new_server_is_let_go() {
    let s = sw().await;
    let (id, hash) = create_home(&s).await;
    let real = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    until_answering(&s, &id).await;
    let printed = shown_fingerprint(&real, &hash).await;
    *s.late.over.lock().unwrap() = Some(std::sync::Arc::new(ReleaseBeforeClaim {
        inner: real.wire.clone(),
        platform: (*s.w.t.app.platform).clone(),
        server: id.parse().unwrap(),
    }));
    let (status, body) = s
        .maya(
            "POST",
            &format!("{SERVERS}/{id}:connect"),
            Some(json!({"fingerprint": printed})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "move_server_state", "{body}");
    assert_eq!(attempts(&s).await, 0, "no draft without its server");
    assert_eq!(s.state(&id).await, "released");
    assert_eq!(s.row_text(&id, "fingerprint").await, None);
    assert_ne!(
        real.receive_state().await,
        "claimed",
        "the claimed server was told to let go"
    );
}

// ---- attempts connected before the update (plan T6) ----

/// A home-network move connected through `:connect`, then made to look like one an earlier
/// release connected: no fingerprint on its server row.
async fn unchecked_draft(s: &Sw) -> (String, Target) {
    let (id, hash) = create_home(s).await;
    let real = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    until_answering(s, &id).await;
    connect_real(s, &id, &real, &hash).await;
    sqlx::query("UPDATE relocation.server SET fingerprint = NULL WHERE id = $1")
        .bind(id.parse::<Uuid>().unwrap())
        .execute(s.w.t.test.admin())
        .await
        .unwrap();
    (id, real)
}

async fn attempt_state(s: &Sw) -> String {
    sqlx::query_scalar("SELECT state FROM relocation.attempt")
        .fetch_one(s.w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_unchecked_draft_does_not_start_and_can_be_cancelled() {
    let s = sw().await;
    let (_id, _real) = unchecked_draft(&s).await;
    let (status, body) = s.maya("POST", "/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "fingerprint_unchecked", "{body}");
    assert_eq!(attempt_state(&s).await, "draft");
    let (status, body) = s.maya("POST", "/api/v1/admin/move:cancel", None).await;
    assert!(status.is_success(), "{body}");
    assert_eq!(attempt_state(&s).await, "cancelled");
}

#[tokio::test]
async fn an_unchecked_move_interrupted_by_the_update_is_not_retried() {
    for step in ["freezing", "exporting"] {
        let s = sw().await;
        let (_id, _real) = unchecked_draft(&s).await;
        // The update restarted the server in the middle of the step.
        sqlx::query("UPDATE relocation.attempt SET state = $1")
            .bind(step)
            .execute(s.w.t.test.admin())
            .await
            .unwrap();
        s.w.t.app.platform.recover_move_attempts().await.unwrap();
        assert_eq!(attempt_state(&s).await, "failed", "{step}");
        let (status, body) = s.maya("POST", "/api/v1/admin/move:retry", None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{step}: {body}");
        assert_eq!(body["reason"], "fingerprint_unchecked", "{step}: {body}");
        assert_eq!(attempt_state(&s).await, "failed", "{step}");
    }
}

#[tokio::test]
async fn an_unchecked_move_that_is_ready_does_not_switch() {
    let s = sw().await;
    let (_id, _real) = unchecked_draft(&s).await;
    sqlx::query("UPDATE relocation.attempt SET state = 'ready'")
        .execute(s.w.t.test.admin())
        .await
        .unwrap();
    let (status, body) = s
        .maya(
            "POST",
            "/api/v1/admin/move:switch",
            Some(json!({"keep_fallback": true})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "fingerprint_unchecked", "{body}");
    assert_eq!(attempt_state(&s).await, "ready");
}

#[tokio::test]
async fn a_checked_draft_starts() {
    let s = sw().await;
    let (id, hash) = create_home(&s).await;
    let real = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    until_answering(&s, &id).await;
    connect_real(&s, &id, &real, &hash).await;
    let (status, body) = s.maya("POST", "/api/v1/admin/move:start", None).await;
    assert!(
        body["reason"] != "fingerprint_unchecked",
        "{status}: {body}"
    );
    assert!(status.is_success(), "{body}");
}

// ---- the new server's terminal (plan T7) ----

#[tokio::test]
async fn the_host_command_prints_the_fingerprint_the_server_signs_with() {
    let hash = wrapt_relocation::crypto::hex_encode(&[0x24; 32]);
    let real = start_target(&hash).await;
    let settings: Vec<(&str, &str)> = real
        .settings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let config = crate::support::config(&real.t.test, &settings);
    let line = wrapt_app::relocation::host_cli::fingerprint_line(&config).unwrap();
    assert_eq!(
        line,
        format!("fingerprint: {}", shown_fingerprint(&real, &hash).await)
    );
    assert!(!line.contains(&hash));
    // A server that waits for no move has no fingerprint to show.
    let mut waiting_for_none = crate::support::config(&real.t.test, &settings);
    waiting_for_none.identity.setup_token_sha256 = None;
    assert_eq!(
        wrapt_app::relocation::host_cli::fingerprint_line(&waiting_for_none).unwrap_err(),
        "This server is not waiting for a move, so it has no fingerprint."
    );
}

// ---- a connect outlives its request ----

/// Forwards to the new server; once the claim reached it and it answered, says so and holds the
/// answer back for `hold`, like a slow network.
struct SlowClaimAnswer {
    inner: crate::tgt::AppWire,
    claimed: std::sync::Arc<tokio::sync::Notify>,
    hold: std::time::Duration,
}

#[async_trait::async_trait]
impl Transport for SlowClaimAnswer {
    async fn send(
        &self,
        request: WireRequest,
    ) -> Result<wrapt_relocation::client::WireResponse, wrapt_relocation::client::ClientError> {
        let claim = request.path == wrapt_relocation::wire::claim_path();
        let answer = self.inner.send(request).await;
        if claim {
            self.claimed.notify_one();
            tokio::time::sleep(self.hold).await;
        }
        answer
    }
}

/// Waits (real time, a few seconds at most) for the row to reach `state`.
async fn until_state(s: &Sw, id: &str, state: &str) {
    for _ in 0..100 {
        if s.state(id).await == state {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(s.state(id).await, state);
}

#[tokio::test]
async fn a_connect_cut_off_after_the_claim_still_keeps_its_draft() {
    let s = sw().await;
    let (id, hash) = create_home(&s).await;
    let real = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    until_answering(&s, &id).await;
    let printed = shown_fingerprint(&real, &hash).await;
    let claimed = std::sync::Arc::new(tokio::sync::Notify::new());
    *s.late.over.lock().unwrap() = Some(std::sync::Arc::new(SlowClaimAnswer {
        inner: real.wire.clone(),
        claimed: claimed.clone(),
        hold: std::time::Duration::from_millis(500),
    }));
    // The request's future is dropped once the new server claimed (a deadline, a closed tab).
    let platform = (*s.w.t.app.platform).clone();
    let cx = crate::servers::admin(&s);
    let server = id.parse::<Uuid>().unwrap();
    let request =
        tokio::spawn(async move { platform.move_server_connect(&cx, server, &printed).await });
    claimed.notified().await;
    request.abort();
    // The claimed server is not stranded: the draft and the connected row are kept.
    until_state(&s, &id, "connected").await;
    assert_eq!(attempts(&s).await, 1);
    assert_eq!(real.receive_state().await, "claimed");
    assert_eq!(s.row_text(&id, "connect_until").await, None);
}

#[tokio::test]
async fn the_connect_route_waits_for_a_slow_handshake_past_the_ordinary_deadline() {
    // An ordinary deadline shorter than the new server takes to answer the claim.
    let s = crate::servers::sw_settings(true, true, &[("WRAPT__HTTP__HANDLER_TIMEOUT_MS", "300")])
        .await;
    let (id, hash) = create_home(&s).await;
    let real = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(real.wire.clone());
    until_answering(&s, &id).await;
    let printed = shown_fingerprint(&real, &hash).await;
    *s.late.over.lock().unwrap() = Some(std::sync::Arc::new(SlowClaimAnswer {
        inner: real.wire.clone(),
        claimed: std::sync::Arc::new(tokio::sync::Notify::new()),
        hold: std::time::Duration::from_millis(800),
    }));
    let (status, view) = s
        .maya(
            "POST",
            &format!("{SERVERS}/{id}:connect"),
            Some(json!({"fingerprint": printed})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["state"], "connected");
}
