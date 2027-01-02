//! The move protocol through the app's real HTTP stack (OV4f Group D, plan D3):
//! `hello` refuses a server that is not fresh, an unknown code, an older server and another bucket
//! prefix; a bundle uploads part by part (a part over the ordinary body limit passes, another body
//! over 64 KiB does not) and `:finish` starts the restore once; the exactly-once rules survive a
//! restart of the target; a commit unfences and its retries are answered after the next restart.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use wrapt_relocation::client::{
    ClientError, Connected, MemorySeqStore, ProtocolClient, Reply, SeqStore, Transport, connect,
};
use wrapt_relocation::crypto::{Key32, b64_encode, hex_encode, sha256, wrap_dk};
use wrapt_relocation::target::{ReexecReason, advance};
use wrapt_relocation::wire::{part_path, receive_path};
use wrapt_relocation_api::protocol::{
    BeginBundleRequestV1, BeginBundleResponseV1, CommitRequestV1, FinishBundleRequestV1,
    ReceiveStatusV1, StateResponseV1,
};

use crate::fx::World;
use crate::tgt::{AppWire, PREFIX, Target};

fn bundle() -> String {
    "0193f1c2-0000-7000-8000-0000000000b1".to_owned()
}

async fn begin(c: &ProtocolClient, connected: &Connected, parts: u32) -> Reply {
    let wrapped = wrap_dk(&connected.keys.k_wrap, &bundle(), &Key32::new([9; 32])).unwrap();
    c.write(
        "POST",
        &receive_path(&connected.receive_id.to_string(), "/bundles"),
        Target::json(&BeginBundleRequestV1 {
            bundle_id: bundle(),
            part_count: parts,
            wrapped_dk: b64_encode(&wrapped),
        }),
        &[],
    )
    .await
    .unwrap()
}

async fn put(c: &ProtocolClient, connected: &Connected, i: u32, bytes: Bytes) -> Reply {
    c.write(
        "PUT",
        &part_path(&connected.receive_id.to_string(), &bundle(), i),
        bytes,
        &[],
    )
    .await
    .unwrap()
}

async fn finish(c: &ProtocolClient, connected: &Connected, parts: u32) -> Reply {
    c.write(
        "POST",
        &receive_path(
            &connected.receive_id.to_string(),
            &format!("/bundles/{}:finish", bundle()),
        ),
        Target::json(&FinishBundleRequestV1 { part_count: parts }),
        &[],
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn the_audit_trail_says_from_where_a_move_comes() {
    let t = Target::new().await;
    t.connect().await;
    let details: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = 'move.claimed'")
            .fetch_all(t.t.test.admin())
            .await
            .unwrap();
    let [details] = details.as_slice() else {
        panic!("one entry: {details:?}");
    };
    assert_eq!(details["source"], "old.example");
}

#[tokio::test]
async fn a_server_that_is_set_up_is_not_fresh() {
    // The fixture world has an administrator: setup is complete.
    let w = World::new().await;
    let wire = AppWire(Arc::new(std::sync::Mutex::new(w.http.clone())));
    let params = wrapt_relocation::client::HelloParams {
        source_origin: "https://old.example".into(),
        source_release: "1.0.0".into(),
        migrations_max: Default::default(),
        bucket_prefix: "hns-test".into(),
    };
    let err = connect(&wire, "wsetup_anything", &params)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, .. } if error == "target_not_fresh"),
        "{err}"
    );
}

#[tokio::test]
async fn a_server_with_an_object_in_any_namespace_is_not_fresh() {
    let t = Target::new().await;
    t.store
        .put_object(&format!("{PREFIX}-media"), "leftover.bin", vec![1]);
    let err = connect(&t.wire, &t.code, &t.params()).await.unwrap_err();
    match err {
        ClientError::Refused { error, detail, .. } => {
            assert_eq!(error, "target_not_fresh");
            assert!(detail.unwrap().contains("workplace-media"));
        }
        other => panic!("{other}"),
    }
    assert_eq!(t.mode().await, "normal");
}

/// What comes with a move has no place for a plugin that is already here.
#[tokio::test]
async fn a_server_with_a_plugin_that_is_a_program_is_not_fresh() {
    let t = Target::new().await;
    sqlx::query(
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version, state) \
         VALUES ('counters', 'first-party', 'process', 'module', '1.0.0', 'enabled')",
    )
    .execute(t.t.test.admin())
    .await
    .unwrap();
    let err = connect(&t.wire, &t.code, &t.params()).await.unwrap_err();
    match err {
        ClientError::Refused { error, detail, .. } => {
            assert_eq!(error, "target_not_fresh");
            assert!(detail.unwrap().contains("counters"));
        }
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn a_bucket_that_was_never_created_counts_as_empty() {
    // `llm-logs` is registered even when AI is off, and is then not provisioned (S3 answers
    // NoSuchBucket): a fresh server with no such bucket is still fresh.
    let t = Target::new().await;
    let buckets = t.t.app.platform.files.inventory.buckets();
    assert!(
        buckets.iter().any(|b| b.ends_with("-llm-logs")),
        "{buckets:?}"
    );
    for bucket in &buckets {
        t.store.missing_bucket(bucket);
    }
    let connected = t.connect().await;
    assert_eq!(connected.target_origin, t.origin());
    assert_eq!(t.mode().await, "receiving");
}

#[tokio::test]
async fn an_unknown_code_an_older_server_and_another_prefix_are_refused_before_anything_changes() {
    let t = Target::new().await;
    let err = connect(&t.wire, "wsetup_not-the-code", &t.params())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, .. } if error == "unknown_code"),
        "{err}"
    );
    let mut params = t.params();
    let (schema, version) = params
        .migrations_max
        .iter()
        .next()
        .map(|(s, v)| (s.clone(), *v))
        .unwrap();
    params.migrations_max.insert(schema, version + 1);
    let err = connect(&t.wire, &t.code, &params).await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, .. } if error == "target_older"),
        "{err}"
    );
    let mut params = t.params();
    params.bucket_prefix = "acme".into();
    let err = connect(&t.wire, &t.code, &params).await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, detail, .. }
            if error == "bucket_prefix_mismatch" && detail.as_deref().is_some_and(|d| d.contains("files.bucket_prefix"))),
        "{err}"
    );
    assert_eq!(t.mode().await, "normal");
    let tokens: i64 =
        sqlx::query_scalar("SELECT count(*) FROM identity.setup_token WHERE used_at IS NULL")
            .fetch_one(t.t.test.admin())
            .await
            .unwrap();
    assert_eq!(tokens, 1, "a refused hello does not burn the setup code");
}

#[tokio::test]
async fn a_good_code_gets_the_targets_facts_and_claiming_burns_the_setup_code() {
    let t = Target::with(&[
        ("WRAPT__IDENTITY__GOOGLE__CLIENT_ID", "client.example"),
        ("WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET", "secret-example"),
    ])
    .await;
    let connected = t.connect().await;
    assert_eq!(connected.target_origin, t.origin());
    assert_eq!(connected.target_release, t.t.app.platform.release.version);
    let google = &connected.facts.file_providers;
    assert_eq!(google.len(), 1);
    assert_eq!(google[0].slug, "google");
    assert_eq!(google[0].client_id, "client.example");
    assert!(
        connected.facts.sign_in.password,
        "development turns password sign-in on"
    );
    assert_eq!(t.mode().await, "receiving");
    assert_eq!(t.restarts.all(), vec![ReexecReason::Claimed]);
    let live: i64 =
        sqlx::query_scalar("SELECT count(*) FROM identity.setup_token WHERE used_at IS NULL")
            .fetch_one(t.t.test.admin())
            .await
            .unwrap();
    assert_eq!(live, 0, "the setup code is used");
    // The code cannot take a second move.
    let again = connect(&t.wire, &t.code, &t.params()).await.unwrap_err();
    assert!(matches!(again, ClientError::Refused { .. }), "{again}");
}

/// The claim after a hello that went stale: the target must refuse and stay unfenced.
async fn stale_claim_is_refused(t: &Target, between: crate::tgt::Hook) {
    let wire = crate::tgt::BeforeClaim {
        inner: t.wire.clone(),
        before: between,
    };
    let err = connect(&wire, &t.code, &t.params()).await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, .. } if error == "target_not_fresh"),
        "{err}"
    );
    assert_eq!(t.mode().await, "normal");
    let receives: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.receive")
        .fetch_one(t.t.test.admin())
        .await
        .unwrap();
    assert_eq!(receives, 0, "no receive was recorded");
    assert!(t.restarts.all().is_empty(), "no restart was asked for");
}

fn sql_hook(pool: sqlx::PgPool, sql: &'static str) -> crate::tgt::Hook {
    Box::new(move || {
        let pool = pool.clone();
        Box::pin(async move {
            sqlx::query(sql).execute(&pool).await.unwrap();
        })
    })
}

#[tokio::test]
async fn a_claim_after_setup_completed_between_hello_and_claim_is_refused() {
    let t = Target::new().await;
    let hook = sql_hook(
        t.t.test.admin().clone(),
        "UPDATE identity.instance SET setup_completed_at = now()",
    );
    stale_claim_is_refused(&t, hook).await;
}

#[tokio::test]
async fn a_claim_whose_setup_code_was_used_between_hello_and_claim_is_refused() {
    let t = Target::new().await;
    let hook = sql_hook(
        t.t.test.admin().clone(),
        "UPDATE identity.setup_token SET used_at = now()",
    );
    stale_claim_is_refused(&t, hook).await;
}

#[tokio::test]
async fn a_claim_whose_setup_code_expired_between_hello_and_claim_is_refused() {
    let t = Target::new().await;
    let clock = t.t.clock.clone();
    let expire: crate::tgt::Hook = Box::new(move || {
        clock.advance(jiff::SignedDuration::from_hours(24 * 30));
        Box::pin(async {})
    });
    stale_claim_is_refused(&t, expire).await;
}

#[tokio::test]
async fn a_bundle_uploads_through_the_real_stack_and_the_body_limits_hold() {
    let t = Target::new().await;
    let connected = t.connect().await;
    let seq = MemorySeqStore::default();
    let c = t.client(&connected, &seq);
    let began: BeginBundleResponseV1 = begin(&c, &connected, 2).await.json().unwrap();
    assert!(began.have.is_empty());
    // A part over the ordinary 1 MiB request limit is accepted (the limit is 8 MiB + 64 KiB here).
    let big = Bytes::from(vec![0xAB; 2 * 1024 * 1024]);
    let stored = put(&c, &connected, 0, big.clone()).await;
    assert!(stored.is_ok(), "{:?}", stored.error_code());
    put(&c, &connected, 1, Bytes::from_static(b"last")).await;
    // Any other body over 64 KiB is refused before anything is read of it (no MAC is needed to
    // see that).
    let refused = t
        .wire
        .send(wrapt_relocation::client::WireRequest {
            method: "POST".into(),
            path: receive_path(
                &connected.receive_id.to_string(),
                &format!("/bundles/{}:finish", bundle()),
            ),
            headers: vec![(
                "x-wrapt-move-receive".into(),
                connected.receive_id.to_string(),
            )],
            body: Bytes::from(vec![b' '; 70 * 1024]),
        })
        .await
        .unwrap();
    assert_eq!(refused.status, 413);
    let done = finish(&c, &connected, 2).await;
    assert_eq!(
        done.json::<StateResponseV1>().unwrap().state.as_str(),
        "restoring"
    );
    for _ in 0..100 {
        if !t.restore.calls().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(t.restore.calls().len(), 1);
    // The parts are staged unchanged in the `<prefix>-move` bucket.
    use wrapt_files::ObjectStore as _;
    let key = format!("receives/{}/bundles/{}/0", connected.receive_id, bundle());
    let head = t
        .store
        .head(&format!("{PREFIX}-move"), &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.size, 2 * 1024 * 1024);
    let status: ReceiveStatusV1 = c
        .read(&receive_path(&connected.receive_id.to_string(), ""))
        .await
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(status.parts_received, 2);
}

#[tokio::test]
async fn the_exactly_once_rules_hold_across_a_restart_of_the_target_with_a_lost_answer() {
    let t = Target::new().await;
    let connected = t.connect().await;
    let seq = MemorySeqStore::default();
    let c = t.client(&connected, &seq);
    begin(&c, &connected, 1).await;
    // The part is applied and its answer is lost; the target restarts; the source rebuilds the
    // identical request from its persisted pending write.
    let lose = Arc::new(AtomicBool::new(true));
    struct Lossy {
        inner: AppWire,
        lose: Arc<AtomicBool>,
    }
    #[async_trait::async_trait]
    impl wrapt_relocation::client::Transport for Lossy {
        async fn send(
            &self,
            request: wrapt_relocation::client::WireRequest,
        ) -> Result<wrapt_relocation::client::WireResponse, ClientError> {
            let response = self.inner.send(request).await?;
            if self.lose.swap(false, Ordering::SeqCst) {
                return Err(ClientError::Transport("lost".into()));
            }
            Ok(response)
        }
    }
    let lossy = ProtocolClient::new(
        Arc::new(Lossy {
            inner: t.wire.clone(),
            lose: lose.clone(),
        }),
        connected.receive_id,
        connected.keys.clone(),
        Arc::new(seq.clone()),
    )
    .with_retry(wrapt_relocation::client::Retry {
        attempts: 1,
        backoff: std::time::Duration::from_millis(1),
    });
    let path = part_path(&connected.receive_id.to_string(), &bundle(), 0);
    let first = lossy
        .write("PUT", &path, Bytes::from_static(b"zero"), &[])
        .await;
    assert!(matches!(first, Err(ClientError::Transport(_))));
    assert_eq!(seq.get().pending.map(|p| p.0), Some(2));
    let t = t.restart().await;
    let resumed = t.client(&connected, &seq);
    let again = resumed
        .write("PUT", &path, Bytes::from_static(b"zero"), &[])
        .await
        .unwrap();
    assert!(again.is_ok());
    assert_eq!(seq.get().acked, 2);
    let last: i64 = sqlx::query_scalar("SELECT last_write_seq FROM relocation.receive")
        .fetch_one(t.t.test.admin())
        .await
        .unwrap();
    assert_eq!(last, 2, "applied once");
    // A gap after the restart is a conflict that names the last write.
    let ahead = MemorySeqStore::default();
    ahead.ack(9).await.unwrap();
    let err = t
        .client(&connected, &ahead)
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::Conflict { last: 2, .. }),
        "{err}"
    );
}

#[tokio::test]
async fn commit_unfences_and_its_retry_is_answered_after_the_next_restart() {
    let t = Target::new().await;
    let connected = t.connect().await;
    let seq = MemorySeqStore::default();
    let c = t.client(&connected, &seq);
    begin(&c, &connected, 1).await;
    put(&c, &connected, 0, Bytes::from_static(b"zero")).await;
    finish(&c, &connected, 1).await;
    // The restore pipeline (Group D2) would do this.
    let manifest = sha256(b"manifest");
    let ready = connected.keys.ready_mac(&bundle(), &manifest);
    let clock: Arc<dyn wrapt_core::time::Clock> = t.t.clock.clone();
    let db = t.t.app.platform.db.clone();
    advance(
        &db,
        &clock,
        connected.receive_id,
        wrapt_relocation::state::ReceiveEvent::Restored,
    )
    .await
    .unwrap();
    wrapt_relocation::target::mark_ready(&db, &clock, connected.receive_id, &manifest, &ready)
        .await
        .unwrap();
    let path = receive_path(&connected.receive_id.to_string(), ":commit");
    let body = Target::json(&CommitRequestV1 {
        bundle_id: bundle(),
        ready_mac: hex_encode(&ready),
    });
    let reply = c.write("POST", &path, body.clone(), &[]).await.unwrap();
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        "committed"
    );
    assert_eq!(t.mode().await, "normal");
    assert!(t.restarts.all().contains(&ReexecReason::Committed));
    // The source never saw the answer: after the restart into the normal server the same write is
    // answered from the record, MAC'd.
    let t = t.restart().await;
    let retry_seq = MemorySeqStore::default();
    retry_seq
        .set_pending(
            seq.get().acked,
            wrapt_relocation::wire::request_hash("POST", &path, seq.get().acked, &body),
        )
        .await
        .unwrap();
    let retry = t.client(&connected, &retry_seq);
    let again = retry.write("POST", &path, body, &[]).await.unwrap();
    assert_eq!(
        again.json::<StateResponseV1>().unwrap().state.as_str(),
        "committed"
    );
    // The target serves normally now: its sign-in options answer.
    let app = t.wire.0.lock().unwrap().clone();
    let res = crate::support::send(
        &app,
        axum::http::Request::builder()
            .uri("/api/health")
            .body(axum::body::Body::empty())
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), axum::http::StatusCode::OK);
}

#[tokio::test]
async fn the_move_routes_are_not_cut_off_by_the_ordinary_handler_timeout() {
    // A discard empties the database and runs every migration again, a commit and a restore start
    // do heavy work too: on a slow machine that takes longer than the ordinary handler timeout
    // (10 s), and a request cut off there answered 503 every time it was sent again. The move
    // routes have their own, longer timeout. A 1 ms ordinary timeout stands in for the slow
    // machine: `hello` needs several database round trips, and passes.
    let t = Target::with(&[("WRAPT__HTTP__HANDLER_TIMEOUT_MS", "1")]).await;
    let connected = t.connect().await;
    assert_eq!(connected.target_origin, t.origin());
}
