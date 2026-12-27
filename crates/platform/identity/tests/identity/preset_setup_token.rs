//! The preset setup code (OV4g plan D3 and task 9): a server that a move creates is configured
//! with `[identity] setup_token_sha256`; at start one live setup token with that hash is inserted,
//! once ever. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use garde::Validate;
use sha2::{Digest, Sha256};
use sqlx::{query, query_scalar};
use support::{Fixture, advance, base_config, fixture_with, seeds};
use wrapt_identity::SetupError;

/// The setup code a source made; only its SHA-256 reaches the server.
const CODE: &str = "wsetup_Zml4dHktdGhyZWUtYnl0ZXMtb2YtZmljdGlvbmFsLWRhdGE";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn preset_hash() -> String {
    hex(&Sha256::digest(CODE.as_bytes()))
}

async fn preset_fixture() -> Fixture {
    let mut config = base_config();
    config.setup_token_sha256 = Some(preset_hash());
    fixture_with(config, vec![]).await
}

async fn count(f: &Fixture, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(f.test.admin()).await.unwrap()
}

async fn rows(f: &Fixture) -> i64 {
    count(f, "SELECT count(*) FROM identity.setup_token").await
}

async fn live(f: &Fixture) -> i64 {
    count(
        f,
        "SELECT count(*) FROM identity.setup_token WHERE used_at IS NULL",
    )
    .await
}

#[tokio::test]
async fn start_inserts_one_live_token_that_the_exchange_accepts() {
    let f = preset_fixture().await;
    let setup = f.identity.instance();
    assert!(setup.ensure_preset_token().await.unwrap().is_some());
    assert_eq!((rows(&f).await, live(&f).await), (1, 1));
    let stored: Vec<u8> = query_scalar("SELECT token_hash FROM identity.setup_token")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(hex(&stored), preset_hash());
    let ttl: f64 = query_scalar(
        "SELECT EXTRACT(EPOCH FROM expires_at - created_at)::float8 FROM identity.setup_token",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!((ttl - 72.0 * 3600.0).abs() < 1.0, "72 hours, got {ttl}");
    setup.exchange(CODE).await.expect("the code is accepted");
}

#[tokio::test]
async fn a_move_claim_with_its_id_works() {
    let f = preset_fixture().await;
    let setup = f.identity.instance();
    let id = setup.ensure_preset_token().await.unwrap().unwrap();
    let listed = setup.live_token_hashes().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, id);
    assert_eq!(hex(&listed[0].1), preset_hash());
    assert!(setup.claim_for_move(id).await.unwrap());
    assert_eq!(live(&f).await, 0);
}

#[tokio::test]
async fn a_second_start_inserts_nothing() {
    let f = preset_fixture().await;
    let setup = f.identity.instance();
    assert!(setup.ensure_preset_token().await.unwrap().is_some());
    assert!(setup.ensure_preset_token().await.unwrap().is_none());
    assert_eq!(rows(&f).await, 1);
}

#[tokio::test]
async fn nothing_is_inserted_without_the_setting() {
    let f = fixture_with(base_config(), vec![]).await;
    assert!(
        f.identity
            .instance()
            .ensure_preset_token()
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(rows(&f).await, 0);
}

#[tokio::test]
async fn the_random_start_token_is_not_issued_while_the_preset_one_is_live() {
    let f = preset_fixture().await;
    let setup = f.identity.instance();
    setup.ensure_preset_token().await.unwrap().unwrap();
    assert!(setup.ensure_token_at_start().await.unwrap().is_none());
    assert_eq!(rows(&f).await, 1);
}

#[tokio::test]
async fn after_a_burn_a_claim_or_the_expiry_it_is_never_rearmed() {
    // A claim burns it.
    let f = preset_fixture().await;
    let setup = f.identity.instance();
    let id = setup.ensure_preset_token().await.unwrap().unwrap();
    assert!(setup.claim_for_move(id).await.unwrap());
    assert!(setup.ensure_preset_token().await.unwrap().is_none());
    assert_eq!(live(&f).await, 0);

    // A rotated issue burns it.
    let f = preset_fixture().await;
    let setup = f.identity.instance();
    setup.ensure_preset_token().await.unwrap().unwrap();
    setup.issue_token(true).await.unwrap();
    query("UPDATE identity.setup_token SET used_at = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(setup.ensure_preset_token().await.unwrap().is_none());

    // The 72 hours pass.
    let f = preset_fixture().await;
    let setup = f.identity.instance();
    setup.ensure_preset_token().await.unwrap().unwrap();
    advance(&f, 72 * 3600 + 1);
    assert_eq!(setup.live_token_hashes().await.unwrap().len(), 0);
    assert!(setup.ensure_preset_token().await.unwrap().is_none());

    // The row itself is gone (a cleanup, or dropped as the sixth live token).
    let f = preset_fixture().await;
    let setup = f.identity.instance();
    setup.ensure_preset_token().await.unwrap().unwrap();
    query("DELETE FROM identity.setup_token")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(setup.ensure_preset_token().await.unwrap().is_none());
    assert_eq!(rows(&f).await, 0);
}

#[tokio::test]
async fn it_counts_toward_the_five_live_tokens() {
    let f = preset_fixture().await;
    let setup = f.identity.instance();
    for _ in 0..5 {
        setup.issue_token(false).await.unwrap();
    }
    setup.ensure_preset_token().await.unwrap().unwrap();
    assert_eq!(live(&f).await, 5);
    setup.exchange(CODE).await.expect("the preset one stays");
}

#[tokio::test]
async fn with_an_admin_present_nothing_is_inserted() {
    let f = preset_fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(
        f.identity
            .instance()
            .ensure_preset_token()
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(rows(&f).await, 0);
}

#[tokio::test]
async fn nothing_is_inserted_once_setup_is_complete() {
    let f = preset_fixture().await;
    query("UPDATE identity.instance SET setup_completed_at = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(
        f.identity
            .instance()
            .ensure_preset_token()
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        f.identity.instance().exchange(CODE).await,
        Err(SetupError::Invalid)
    ));
}

#[test]
fn a_malformed_hash_refuses_the_configuration() {
    let good = preset_hash();
    for bad in [
        "".to_owned(),
        "abc".to_owned(),
        good[..63].to_owned(),
        format!("{good}0"),
        good.to_uppercase(),
        format!("{}g", &good[..63]),
    ] {
        let mut config = base_config();
        config.setup_token_sha256 = Some(bad.clone());
        let err = config.validate().expect_err(&bad).to_string();
        assert!(err.contains("setup_token_sha256"), "{err}");
    }
    let mut config = base_config();
    config.setup_token_sha256 = Some(good);
    config.validate().unwrap();
    config.setup_token_sha256 = None;
    config.validate().unwrap();
}

#[test]
fn the_setting_is_read_from_toml_and_is_unset_by_default() {
    let c: wrapt_identity::IdentityConfig = toml::from_str(&format!(
        "public_origin = \"https://wrapt.example\"\nsetup_token_sha256 = \"{}\"\n",
        preset_hash()
    ))
    .unwrap();
    assert_eq!(
        c.setup_token_sha256.as_deref(),
        Some(preset_hash().as_str())
    );
    let c: wrapt_identity::IdentityConfig =
        toml::from_str("public_origin = \"https://wrapt.example\"\n").unwrap();
    assert!(c.setup_token_sha256.is_none());
}
