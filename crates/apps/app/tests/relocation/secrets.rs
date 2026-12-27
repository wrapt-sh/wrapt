//! No secret appears in clear (OV4f Group E2, plan threat model and Group E): a whole move is run
//! with the tracing output of the process captured, the argument list of every child process
//! logged, and then every text, varchar, jsonb, json and bytea column of both databases (all
//! schemas) and every bundle part of both stores is scanned for each configured key (as
//! configured, in base64 and as raw bytes), the data key, the session keys, the setup code, and
//! each one-time link with its token. Sealed columns hold ciphertext.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use wrapt_core::principal::{Principal, PrincipalKind, Role};

use crate::mv::pg_bin;
use crate::proof::{LogBuffer, Needles, Tool, leaks, tools};
use crate::rig::Rig;
use crate::support::MAYA;

const RUNNER_SECRET: &str = "ghp_fictional_runner_secret_0001_abcdefghij";
const ROW_TEXT: &str = "Quarterly plan for the Zebra launch";

/// 32 bytes that look random and differ per seed.
fn key_bytes(seed: u8) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut x = u32::from(seed)
        .wrapping_mul(2_654_435_761)
        .wrapping_add(12_345);
    for byte in &mut out {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *byte = (x >> 24) as u8;
    }
    out
}

fn b64(seed: u8) -> String {
    STANDARD.encode(key_bytes(seed))
}

#[tokio::test]
async fn no_secret_of_a_whole_move_appears_in_logs_argv_databases_or_bundle_parts() {
    let Some(bin) = pg_bin() else { return };
    let logs = LogBuffer::install();
    let (dir, argv_log) = tools(&bin, &Tool::Logged, &Tool::Logged);
    let tool_dir = dir.path().to_str().unwrap().to_owned();
    let seat = b64(1);
    let integrations = b64(2);
    let provider = b64(3);
    let archive = b64(4);
    let grant = b64(5);
    let pepper = b64(7);
    let analytics = b64(8);
    let rig = Rig::with(
        &bin,
        &[
            ("WRAPT__RELOCATION__PG_BIN_DIR", &tool_dir),
            ("WRAPT__THREADS__SEAT_KEY", &seat),
            ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", &integrations),
            ("WRAPT__IDENTITY__PROVIDER_SECRET_KEY", &provider),
            ("WRAPT__REVENUE__ARCHIVE__MASTER_KEY", &archive),
            ("WRAPT__FILES__MEDIA__GRANT_KEY", &grant),
            ("WRAPT__PRIVACY__PEPPER", &pepper),
            ("WRAPT__ANALYTICS__EMAIL_PEPPER", &analytics),
        ],
        &[("WRAPT__RELOCATION__PG_BIN_DIR", &tool_dir)],
    )
    .await;

    scan_controls(&rig).await;

    // Rows with known text and a secret an administrator stored through the service.
    let key = crate::mv::task(&rig.w, ROW_TEXT).await;
    assert!(key.starts_with("T-"));
    let admin = wrapt_testkit::ctx_for(
        Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
        rig.w.t.clock.clone(),
    );
    rig.w
        .t
        .app
        .platform
        .runner_secrets()
        .set(
            &admin,
            "mac-mini",
            "repo_token",
            RUNNER_SECRET.to_owned().into(),
        )
        .await
        .unwrap();
    rig.tom_needs_a_link().await;

    // Every key the source was built with, as it reads it.
    let mut secrets = Needles::default();
    let mut configured = 0;
    for def in wrapt_app::relocation::keys::REGISTRY {
        if let Some(value) = rig.w.t.app.platform.keys.value(def.name) {
            secrets = secrets.text(value);
            configured += 1;
        }
    }
    assert!(
        configured >= 5,
        "the keys of the source are configured: {configured}"
    );
    for value in [&seat, &integrations, &provider, &archive, &grant, &pepper] {
        secrets = secrets.text(value);
    }
    secrets = secrets.text(RUNNER_SECRET).text(&rig.dst.code);
    let row_text = Needles::default().text(ROW_TEXT);

    // Up to `ready`: the data key, the session keys and the one-time links exist now.
    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");
    let attempt = rig.attempt_id().await;
    let attempts = rig.w.t.app.platform.move_attempts();
    let stored = attempts.bundle(attempt).await.unwrap();
    let session = attempts.session_keys(attempt).await.unwrap();
    secrets = secrets.bytes(stored.dk.expose());
    for k in [
        &session.k_auth_s,
        &session.k_auth_t,
        &session.k_wrap,
        &session.k_confirm,
    ] {
        secrets = secrets.bytes(k.expose());
    }
    let (status, links) = rig.get("/api/v1/admin/move/links").await;
    assert_eq!(status, 200, "{links}");
    let urls: Vec<String> = links["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["url"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(urls.len(), 1, "Tom needs a link: {links}");
    for url in &urls {
        secrets = secrets.link(url);
    }

    scan_both(&rig, &secrets, &row_text, "at ready").await;
    // The staged parts of both stores hold neither a key, nor the code, nor a row's text.
    for (name, store) in [
        ("source", rig.w.t.app.platform.files.store.clone()),
        ("target", rig.dst.store.clone()),
    ] {
        let keys = store.list_keys("hns-test-move", "").await.unwrap();
        assert!(!keys.is_empty(), "{name} holds parts");
        for key in keys {
            let bytes = store
                .read_range("hns-test-move", &key, 0..u64::MAX)
                .await
                .unwrap();
            assert!(
                secrets.found_in(&bytes).is_empty() && row_text.found_in(&bytes).is_empty(),
                "{name} part {key} holds a secret or a row in clear"
            );
        }
    }

    // The switch, then the target serves: scan again.
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], true, "{moved}");
    scan_both(&rig, &secrets, &row_text, "after the switch").await;

    // The tracing output of the whole move (both sides run in this process) and every child's
    // arguments.
    let text = logs.text();
    assert!(
        text.len() > 1000,
        "the move logged something: {} bytes",
        text.len()
    );
    assert!(
        String::from_utf8_lossy(&text).contains("move"),
        "the log holds the move's own lines"
    );
    let found = secrets.found_in(&text);
    assert!(found.is_empty(), "a secret is in the log: {found:?}");
    let argv = std::fs::read(&argv_log).unwrap_or_default();
    assert!(
        String::from_utf8_lossy(&argv).contains("pg_dump")
            && String::from_utf8_lossy(&argv).contains("pg_restore"),
        "both tools ran: {}",
        String::from_utf8_lossy(&argv)
    );
    let found = secrets.found_in(&argv);
    assert!(
        found.is_empty(),
        "a secret is in a child's arguments: {found:?}"
    );
}

/// A planted secret in a `bytea` and a `jsonb` column, and in a text column of the other
/// database: proof that the scan sees what it is meant to see.
async fn scan_controls(rig: &Rig) {
    let planted = Needles::default().bytes(&key_bytes(99));
    sqlx::query("CREATE TABLE public.fx_scan_control (b bytea, j jsonb, t text)")
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO public.fx_scan_control VALUES ($1, $2, $3)")
        .bind(key_bytes(99).to_vec())
        .bind(serde_json::json!({"k": b64(99)}))
        .bind(crate::proof::hex(&key_bytes(99)))
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
    let found = leaks(rig.w.t.test.admin(), &planted).await;
    for column in [
        "fx_scan_control.b",
        "fx_scan_control.j",
        "fx_scan_control.t",
    ] {
        assert!(
            found.iter().any(|c| c.contains(column)),
            "the scan finds a planted secret in {column}: {found:?}"
        );
    }
    sqlx::query("DROP TABLE public.fx_scan_control")
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
}

async fn scan_both(rig: &Rig, secrets: &Needles, row_text: &Needles, when: &str) {
    let source = leaks(rig.w.t.test.admin(), secrets).await;
    assert!(
        source.is_empty(),
        "{when}: secrets in the source database: {source:?}"
    );
    let target = leaks(rig.dst.t.test.admin(), secrets).await;
    assert!(
        target.is_empty(),
        "{when}: secrets in the target database: {target:?}"
    );
    // The sanity check of the scan: a row's text is in the source, in clear (so the scan sees).
    let text_in_source = leaks(rig.w.t.test.admin(), row_text).await;
    assert!(
        text_in_source.iter().any(|c| c.starts_with("tasks.task.")),
        "{when}: the scan sees clear text: {text_in_source:?}"
    );
}
