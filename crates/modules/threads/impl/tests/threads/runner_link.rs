//! OV4c T4 and T5: Wrapt's link key, the link columns of a pairing, and the
//! pairing that records the link (`pair.v2`, the token claim, adoption). The machine is the
//! in-process `wrapt_runner_pairing::server` of `runner_pairing`.

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::post;
use serde_json::json;
use uuid::Uuid;
use wrapt_runner_pairing::{LinkDirection, LinkInfo, MachineKey};
use wrapt_threads::runner::link_key::{LinkKeyError, load_or_create};
use wrapt_threads::runner::pairing::{LinkDirectionSetting, PairingRuntime, PairingSettings};
use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets};

use super::runner_pairing::{
    audit_rows, claim_for, count, live_runner_accounts, machine, meta, pair, post_claim, profiles,
    token_for,
};
use super::runner_pairing_adopt::{populate, remote, sandbox_refs};
use super::runner_pairing_guard::{confirm, paired_with};
use super::support::http::Api;
use super::support::*;

type Row = (String, String, Vec<u8>, Vec<u8>, String);

async fn key_rows(fx: &Fx) -> Vec<Row> {
    sqlx::query_as(
        "SELECT public_key, fingerprint, sealed, nonce, key_id FROM threads.runner_link_key",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

fn settings(core_url: Option<&str>, direction: LinkDirectionSetting) -> PairingSettings {
    PairingSettings {
        core_url: core_url.map(str::to_owned),
        thread_core_url: core_url.map(str::to_owned),
        thread_console_addr: Some("core.wrapt.example:8091".to_owned()),
        runner_binary_url: Some("https://downloads.wrapt.example/wrapt-sandbox".to_owned()),
        runner_binary_sha256: Some("a".repeat(64)),
        thread_image: Some(format!(
            "registry.example/wrapt/thread@sha256:{}",
            "b".repeat(64)
        )),
        public_origin: "https://wrapt.example".to_owned(),
        link_direction: direction,
        link_console_addr: None,
        tunnel_ca_dir: None,
        runner_image: None,
        aws_template_url: None,
        aws_instance_types: Vec::new(),
        ..Default::default()
    }
}

async fn api_with(core_url: Option<&str>, direction: LinkDirectionSetting) -> Api {
    let mut fx = Fx::new().await;
    fx.deps.pairing = Arc::new(PairingRuntime::new(settings(core_url, direction)));
    fx.service = wrapt_threads::service(fx.deps.clone());
    Api::over(fx).await
}

/// A link row of the pairing: direction, address, fingerprint, versions, state.
type Link = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Vec<i16>>,
    Option<String>,
);

async fn link_of(fx: &Fx, id: Uuid) -> Link {
    sqlx::query_as(
        "SELECT link_direction, link_address, wrapt_key_fingerprint, link_versions, link_state
         FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

// --- T4: Wrapt's link key ----------------------------------------------------------------------

#[tokio::test]
async fn the_first_use_creates_one_key_and_it_reopens() {
    let fx = Fx::new().await;
    assert!(key_rows(&fx).await.is_empty());
    let key = load_or_create(&fx.deps).await.unwrap();
    assert!(key.public_line().starts_with("ssh-ed25519 "));
    assert!(key.fingerprint().starts_with("SHA256:"));
    let rows = key_rows(&fx).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, key.public_line());
    assert_eq!(rows[0].1, key.fingerprint());
    assert!(!rows[0].2.is_empty() && rows[0].3.len() == 12);
    // The row holds ciphertext, never the key's own bytes.
    let der = key.key().to_pkcs8_der();
    assert!(
        !rows[0]
            .2
            .windows(der.len().min(16))
            .any(|w| w == &der[..der.len().min(16)]),
        "the private key is not stored in the clear"
    );

    // A restart: a fresh load on the same database returns the same key.
    let again = load_or_create(&fx.deps).await.unwrap();
    assert_eq!(again.public_line(), key.public_line());
    assert_eq!(again.fingerprint(), key.fingerprint());
    assert_eq!(key_rows(&fx).await.len(), 1);
    assert_eq!(key_rows(&fx).await[0], rows[0]);
}

#[tokio::test]
async fn two_concurrent_first_uses_produce_one_row_and_the_same_key() {
    let fx = Fx::new().await;
    let (a, b, c, d) = tokio::join!(
        load_or_create(&fx.deps),
        load_or_create(&fx.deps),
        load_or_create(&fx.deps),
        load_or_create(&fx.deps),
    );
    let lines: Vec<String> = [a, b, c, d]
        .into_iter()
        .map(|k| k.unwrap().public_line().to_owned())
        .collect();
    assert!(lines.iter().all(|l| l == &lines[0]), "{lines:?}");
    let rows = key_rows(&fx).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, lines[0]);
}

#[tokio::test]
async fn without_a_seat_key_the_link_key_is_unavailable_and_names_the_setting() {
    let mut fx = Fx::new().await;
    fx.deps.seats = Arc::new(AesSeatSecrets::new(None)) as Arc<dyn SeatSecrets>;
    let error = load_or_create(&fx.deps).await.unwrap_err();
    assert!(matches!(error, LinkKeyError::NotConfigured), "{error:?}");
    assert!(error.to_string().contains("seat_key"), "{error}");
    assert!(
        key_rows(&fx).await.is_empty(),
        "no key is made without the setting"
    );
}

#[tokio::test]
async fn a_seat_key_that_does_not_open_the_row_is_unavailable_and_the_row_stays() {
    let mut fx = Fx::new().await;
    let first = load_or_create(&fx.deps).await.unwrap();
    let before = key_rows(&fx).await;
    fx.deps.seats = Arc::new(AesSeatSecrets::new(Some([7u8; 32]))) as Arc<dyn SeatSecrets>;
    let error = load_or_create(&fx.deps).await.unwrap_err();
    assert!(matches!(error, LinkKeyError::DoesNotOpen), "{error:?}");
    assert!(error.to_string().contains("seat_key"), "{error}");
    assert_eq!(key_rows(&fx).await, before, "the row is never replaced");
    // The right key still opens it.
    fx.deps.seats = Arc::new(AesSeatSecrets::new(Some(SEAT_KEY))) as Arc<dyn SeatSecrets>;
    let again = load_or_create(&fx.deps).await.unwrap();
    assert_eq!(again.public_line(), first.public_line());
}

#[tokio::test]
async fn the_key_prints_no_secret() {
    let fx = Fx::new().await;
    let key = load_or_create(&fx.deps).await.unwrap();
    let text = format!("{key:?}");
    assert!(
        !text.to_lowercase().contains("seed") || text.contains("redacted"),
        "{text}"
    );
    let der = key.key().to_pkcs8_der();
    let hex: String = der.iter().map(|b| format!("{b:02x}")).collect();
    assert!(
        !text.contains(&hex) && !text.contains(&format!("{:?}", &der[..])),
        "{text}"
    );
}

#[tokio::test]
async fn the_migration_adds_only_nullable_columns_so_the_frozen_n_minus_one_pairing_sql_works() {
    let fx = Fx::new().await;
    // The N-1 insert of OV4b names none of the new columns.
    sqlx::query(
        "INSERT INTO threads.runner_pairing
            (id, profile, adopting, method, state, public_key, fingerprint, hostname, address,
             kind, backend_identity, docker_host, account_id, account_name, created_at, created_by)
         VALUES ($1, 'old-style', false, 'code', 'pending', 'k', 'SHA256:x', 'h.example', NULL,
                 'docker', 'docker:x', NULL, $2, 'runner-x', now(), NULL)",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let (direction, state): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT link_direction, link_state FROM threads.runner_pairing")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(direction.is_none() && state.is_none());
    for bad in [
        "UPDATE threads.runner_pairing SET link_direction = 'both'",
        "UPDATE threads.runner_pairing SET link_state = 'lost'",
    ] {
        assert!(
            sqlx::query(bad).execute(fx.test.admin()).await.is_err(),
            "{bad}"
        );
    }
    assert!(
        sqlx::query("UPDATE threads.runner_pairing SET link_state = 'unknown_to_machine'")
            .execute(fx.test.admin())
            .await
            .is_ok()
    );
}

// --- T5: a code pairing records the link ---------------------------------------------------------

#[tokio::test]
async fn without_core_url_a_code_pairing_is_wrapt_dials_and_the_machine_gets_wrapts_key() {
    let api = api_with(None, LinkDirectionSetting::Auto).await;
    let fx = &api.fx;
    let m = machine(fx, meta()).await;
    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    let wrapt = load_or_create(&fx.deps).await.unwrap();

    let joined = m.joined.lock().unwrap().clone();
    assert_eq!(joined.len(), 1);
    assert_eq!(
        joined[0].core_url, "",
        "no stable address: the empty core_url"
    );
    assert_eq!(
        joined[0].link,
        Some(LinkInfo {
            direction: LinkDirection::WraptDials,
            wrapt_key: wrapt.public_line().to_owned(),
        })
    );
    let (direction, address, fp, versions, state) = link_of(fx, id).await;
    assert_eq!(direction.as_deref(), Some("wrapt_dials"));
    assert_eq!(address.as_deref(), Some(m.address().as_str()));
    assert_eq!(fp.as_deref(), Some(wrapt.fingerprint()));
    assert_eq!(versions, None, "this machine reported no link versions");
    assert_eq!(state.as_deref(), Some("waiting"));
    let changed: Option<bool> = sqlx::query_scalar(
        "SELECT link_changed_at IS NOT NULL FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(changed, Some(true));
    assert!(
        !r.body.to_string().contains(wrapt.public_line()),
        "no key in the DTO"
    );
}

#[tokio::test]
async fn the_machines_link_versions_are_recorded() {
    let api = api_with(None, LinkDirectionSetting::Auto).await;
    let fx = &api.fx;
    let mut metadata = meta();
    metadata.link = Some(vec![1]);
    let m = machine(fx, metadata).await;
    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(link_of(fx, id).await.3, Some(vec![1]));
}

#[tokio::test]
async fn with_core_url_set_auto_records_runner_dials_and_the_setting_overrides() {
    // Auto with a stable address: the machine dials Wrapt.
    let api = api_with(
        Some("https://core.wrapt.example"),
        LinkDirectionSetting::Auto,
    )
    .await;
    let fx = &api.fx;
    let m = machine(fx, meta()).await;
    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    let (direction, address, fp, _, state) = link_of(fx, id).await;
    assert_eq!(direction.as_deref(), Some("runner_dials"));
    assert_eq!(address, None, "the machine dials: no address to dial");
    assert!(fp.is_some());
    assert_eq!(state.as_deref(), Some("waiting"));
    let joined = m.joined.lock().unwrap().clone();
    assert_eq!(joined[0].core_url, "https://core.wrapt.example");
    assert_eq!(
        joined[0].link.as_ref().unwrap().direction,
        LinkDirection::RunnerDials
    );

    // `wrapt_dials` overrides `auto` even with a core_url.
    let api = api_with(
        Some("https://core.wrapt.example"),
        LinkDirectionSetting::WraptDials,
    )
    .await;
    let fx = &api.fx;
    let m = machine(fx, meta()).await;
    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    let (direction, address, ..) = link_of(fx, id).await;
    assert_eq!(direction.as_deref(), Some("wrapt_dials"));
    assert_eq!(address.as_deref(), Some(m.address().as_str()));
    let joined = m.joined.lock().unwrap().clone();
    assert_eq!(joined[0].core_url, "https://core.wrapt.example");
    assert_eq!(
        joined[0].link.as_ref().unwrap().direction,
        LinkDirection::WraptDials
    );

    // `runner_dials` without a core_url cannot work: pairing is unavailable.
    let api = api_with(None, LinkDirectionSetting::RunnerDials).await;
    let m = machine(&api.fx, meta()).await;
    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(r.reason(), "pairing_unavailable");
    assert!(r.body.to_string().contains("core_url"), "{}", r.body);
}

/// A machine of OV4b: every handshake answers `400 protocol_mismatch` to `pair.v2`.
async fn v1_only_machine() -> String {
    let refuse = || async {
        (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"code": "protocol_mismatch"})),
        )
    };
    let app = Router::new()
        .route("/wrapt-pairing/v1/hello", post(refuse))
        .route("/wrapt-pairing/v1/join", post(refuse));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr.to_string()
}

#[tokio::test]
async fn an_ov4b_machine_is_told_to_update_and_nothing_is_recorded() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let address = v1_only_machine().await;
    let code = wrapt_runner_pairing::PairingCode::generate().unwrap();
    let r = pair(&api, "sess-admin", &address, &code.display(), json!({})).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.reason(), "runner_update_required", "{}", r.body);
    assert!(
        r.body.to_string().contains("Update this runner"),
        "{}",
        r.body
    );
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        0
    );
    assert_eq!(profiles(fx).await, baseline);
    assert_eq!(live_runner_accounts(fx).await, 0);
}

#[tokio::test]
async fn without_a_seat_key_a_code_pairing_is_unavailable_and_nothing_is_recorded() {
    let mut fx = Fx::new().await;
    fx.deps.seats = Arc::new(AesSeatSecrets::new(None)) as Arc<dyn SeatSecrets>;
    fx.service = wrapt_threads::service(fx.deps.clone());
    let api = Api::over(fx).await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let m = machine(fx, meta()).await;
    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(r.reason(), "pairing_unavailable", "{}", r.body);
    assert!(r.body.to_string().contains("seat_key"), "{}", r.body);
    assert!(
        m.joined.lock().unwrap().is_empty(),
        "the machine was not dialed"
    );
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        0
    );
    assert_eq!(profiles(fx).await, baseline);
    assert_eq!(live_runner_accounts(fx).await, 0);
}

// --- T5: the token claim -------------------------------------------------------------------------

#[tokio::test]
async fn a_claim_with_link_versions_gets_wrapts_key_and_records_runner_dials() {
    let api = Api::new().await;
    let fx = &api.fx;
    let token = token_for(&api, json!({"name": "cloud-1"})).await;
    let key = MachineKey::generate().unwrap();
    let mut metadata = meta();
    metadata.link = Some(vec![1]);
    let request = claim_for(fx, &key, &token, &metadata);
    let first = post_claim(fx, &request, "198.51.100.21").await;
    assert_eq!(first.status, 200, "{}", first.body);
    let wrapt = load_or_create(&fx.deps).await.unwrap();
    assert_eq!(
        first.body["link"],
        json!({"direction": "runner_dials", "wrapt_key": wrapt.public_line()})
    );
    let id: Uuid = first.body["pairing_id"].as_str().unwrap().parse().unwrap();
    let (direction, address, fp, versions, state) = link_of(fx, id).await;
    assert_eq!(direction.as_deref(), Some("runner_dials"));
    assert_eq!(address, None);
    assert_eq!(fp.as_deref(), Some(wrapt.fingerprint()));
    assert_eq!(versions, Some(vec![1]));
    assert_eq!(state.as_deref(), Some("waiting"));

    // A lost response and a repeated claim: the same pairing, the same link answer.
    let again = post_claim(fx, &request, "198.51.100.21").await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.body["pairing_id"], first.body["pairing_id"]);
    assert_eq!(again.body["link"], first.body["link"]);
}

#[tokio::test]
async fn a_claim_without_link_pairs_in_direct_mode_with_a_byte_identical_answer() {
    let api = Api::new().await;
    let fx = &api.fx;
    let token = token_for(&api, json!({"name": "cloud-2"})).await;
    let key = MachineKey::generate().unwrap();
    let r = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.22").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.get("link").is_none(), "{}", r.body);
    let keys: Vec<&String> = r.body.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["pairing_id", "state"], "{}", r.body);
    let id: Uuid = r.body["pairing_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(link_of(fx, id).await, (None, None, None, None, None));
    assert!(
        key_rows(fx).await.is_empty(),
        "no link key is made for an OV4b claim"
    );
}

#[tokio::test]
async fn a_claim_with_link_without_a_seat_key_is_unavailable_and_uses_no_token() {
    let mut fx = Fx::new().await;
    fx.deps.seats = Arc::new(AesSeatSecrets::new(None)) as Arc<dyn SeatSecrets>;
    fx.service = wrapt_threads::service(fx.deps.clone());
    let api = Api::over(fx).await;
    let fx = &api.fx;
    // The token is made over the keyed admin API of the fixture; the settings do not matter.
    let token = token_for(&api, json!({"name": "cloud-3"})).await;
    let key = MachineKey::generate().unwrap();
    let mut metadata = meta();
    metadata.link = Some(vec![1]);
    let r = post_claim(fx, &claim_for(fx, &key, &token, &metadata), "198.51.100.23").await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(r.body.to_string().contains("seat_key"), "{}", r.body);
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        0
    );
    assert_eq!(live_runner_accounts(fx).await, 0);
    // Not silently direct mode: the same token still works for a machine without `link`.
    let ok = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.23").await;
    assert_eq!(ok.status, 200, "{}", ok.body);
}

// --- T5: adoption through a wrapt_dials pairing ---------------------------------------------------

#[tokio::test]
async fn adoption_through_a_wrapt_dials_pairing_sets_the_address_and_keeps_the_profile() {
    let api = api_with(None, LinkDirectionSetting::Auto).await;
    let fx = &api.fx;
    remote(fx, "remote", "docker:daemon-a").await;
    fx.live_as("remote", "static-control", Some("o1")).await;
    let _ = populate(fx, "remote").await;
    let refs = sandbox_refs(fx).await;
    let before: (Option<String>, String) = sqlx::query_as(
        "SELECT backend_identity, name FROM threads.runner_profile WHERE name = 'remote'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();

    let mut metadata = meta();
    metadata.backend_identity = "docker:daemon-a".to_owned();
    let p = paired_with(&api, metadata, json!({"adopt": "remote"})).await;
    let (direction, address, fp, _, state) = link_of(fx, p.id).await;
    assert_eq!(direction.as_deref(), Some("wrapt_dials"));
    assert_eq!(address.as_deref(), Some(p.machine.address().as_str()));
    assert!(fp.is_some());
    assert_eq!(state.as_deref(), Some("waiting"));
    let adopting: bool =
        sqlx::query_scalar("SELECT adopting FROM threads.runner_pairing WHERE id = $1")
            .bind(p.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(adopting);

    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let after: (Option<String>, String) = sqlx::query_as(
        "SELECT backend_identity, name FROM threads.runner_profile WHERE name = 'remote'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        after, before,
        "the profile keeps its name and backend identity"
    );
    assert_eq!(sandbox_refs(fx).await, refs, "no resource id moved");
    assert_eq!(
        link_of(fx, p.id).await.1,
        address,
        "the link address survives confirmation"
    );
    assert_eq!(audit_rows(fx, "threads.runner_adopted").await.len(), 1);
}
