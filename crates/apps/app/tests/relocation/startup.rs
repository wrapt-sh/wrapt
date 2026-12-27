//! What a server reads before it builds anything (OV4f Group D, plan D8, D9): the instance mode and
//! the key overlay. A restart of the committed target uses the imported keys; a changed seal key
//! refuses to start; a configured value that differs from an imported key logs its name only.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sqlx::{Connection, PgConnection};
use wrapt_app::relocation::keys;
use wrapt_app::relocation::startup::{self, KEY_PURPOSE, KEY_TABLE};
use wrapt_relocation::crypto::{Key32, Sealer};
use wrapt_relocation_api::Mode;
use wrapt_testkit::TestDb;

use crate::support::config;

const KEY: &str = "integrations_master_key";

fn key_value(byte: u8) -> String {
    STANDARD.encode([byte; 32])
}

async fn seal_key(test: &TestDb, name: &str, value: &str, sealer: &Sealer) {
    let sealed = sealer
        .seal(KEY_PURPOSE, KEY_TABLE, name, value.as_bytes())
        .unwrap();
    sqlx::query(
        "INSERT INTO relocation.key (name, value_sealed, value_nonce, receive_id, created_at) \
         VALUES ($1, $2, $3, '0193f1c2-0000-7000-8000-0000000000a1', now())",
    )
    .bind(name)
    .bind(&sealed.ciphertext)
    .bind(&sealed.nonce)
    .execute(test.admin())
    .await
    .unwrap();
}

async fn set_mode(test: &TestDb, sql: &'static str) {
    sqlx::query(sql).execute(test.admin()).await.unwrap();
}

#[tokio::test]
async fn the_instance_mode_is_read_before_the_app_is_built() {
    let test = TestDb::new().await.unwrap();
    let mut cfg = config(&test, &[]);
    let state = startup::prepare(&mut cfg).await.unwrap();
    assert_eq!(
        (state.mode, state.moved_to, state.imported_keys_active),
        (Mode::Normal, None, false)
    );
    set_mode(&test, "UPDATE relocation.instance SET mode = 'receiving'").await;
    assert_eq!(
        startup::prepare(&mut cfg).await.unwrap().mode,
        Mode::Receiving
    );
    set_mode(
        &test,
        "UPDATE relocation.instance SET mode = 'moved', moved_to = 'https://new.example', cutover_at = now()",
    )
    .await;
    let state = startup::prepare(&mut cfg).await.unwrap();
    assert_eq!(
        (state.mode, state.moved_to.as_deref()),
        (Mode::Moved, Some("https://new.example"))
    );
}

#[tokio::test]
async fn a_database_without_the_relocation_schema_is_a_normal_instance() {
    let test = TestDb::new().await.unwrap();
    sqlx::query("DROP SCHEMA relocation CASCADE")
        .execute(test.admin())
        .await
        .unwrap();
    let mut cfg = config(&test, &[]);
    assert_eq!(
        startup::prepare(&mut cfg).await.unwrap(),
        startup::InstanceState::normal()
    );
}

#[tokio::test]
async fn imported_keys_replace_the_configured_ones_at_every_start() {
    let test = TestDb::new().await.unwrap();
    // The development configuration falls back to the public seal key, like the server does.
    let sealer = Sealer::new(Key32::new(wrapt_relocation::config::DEV_SEAL_KEY));
    seal_key(&test, KEY, &key_value(5), &sealer).await;
    set_mode(
        &test,
        "UPDATE relocation.instance SET imported_keys_active = true",
    )
    .await;
    let mut cfg = config(&test, &[]);
    let def = keys::key(KEY).unwrap();
    assert_eq!((def.get)(&cfg), None);
    let state = startup::prepare(&mut cfg).await.unwrap();
    assert!(state.imported_keys_active);
    assert_eq!((def.get)(&cfg), Some(key_value(5)));

    // A value configured on this server differs: the imported one wins, and only the name is
    // reported.
    let mut cfg = config(
        &test,
        &[("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", &key_value(6))],
    );
    let options: sqlx::postgres::PgConnectOptions = cfg.migrator_url().expose().parse().unwrap();
    let mut conn = PgConnection::connect_with(&options).await.unwrap();
    let report = startup::apply_overlay(&mut cfg, &mut conn).await.unwrap();
    assert_eq!(report.applied, vec![KEY.to_owned()]);
    assert_eq!(report.differing, vec![KEY.to_owned()]);
    assert!(!format!("{report:?}").contains(&key_value(5)));
    assert_eq!((def.get)(&cfg), Some(key_value(5)));
    conn.close().await.unwrap();
}

#[tokio::test]
async fn a_changed_seal_key_refuses_to_start() {
    let test = TestDb::new().await.unwrap();
    let sealer = Sealer::new(Key32::new(wrapt_relocation::config::DEV_SEAL_KEY));
    seal_key(&test, KEY, &key_value(5), &sealer).await;
    set_mode(
        &test,
        "UPDATE relocation.instance SET imported_keys_active = true",
    )
    .await;
    let other = STANDARD.encode([42u8; 32]);
    let mut cfg = config(&test, &[("WRAPT__RELOCATION__SEAL_KEY", &other)]);
    let error = startup::prepare(&mut cfg).await.unwrap_err();
    assert!(error.contains("seal key changed"), "{error}");
    assert!(!error.contains(&key_value(5)));
    // Without the overlay active, the same configuration starts.
    set_mode(
        &test,
        "UPDATE relocation.instance SET imported_keys_active = false",
    )
    .await;
    assert!(startup::prepare(&mut cfg).await.is_ok());
}
