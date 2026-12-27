//! Seat secrets (plan D7) and the administration of buckets: sealed at rest, write-only, never in
//! a response, event, audit row or log line; only the holder of the live lease receives the
//! plaintext; administrators only; the acceptance of pooled seats needs a recent sign-in.

use serde_json::json;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_threads::pool::{deliver_seat, write_back};
use wrapt_threads_api::internal::SeatSecret;
use wrapt_threads_api::{
    AcceptPooled, BucketProvider, BucketSharing, CreateBucket, CredentialId, CredentialType,
    SetCredential, ThreadStatus, ThreadsError,
};

use crate::support::*;

async fn start_as(fx: &Fx, n: u128, goal: &str) -> wrapt_threads_api::Thread {
    fx.service
        .create(&fx.cx(member(n)), start_input(goal))
        .await
        .unwrap()
}

async fn everything_stored(fx: &Fx) -> String {
    // Every event payload and every audit row as text.
    let events: Vec<String> = sqlx::query_scalar("SELECT payload::text FROM events.outbox")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    let audits: Vec<String> = sqlx::query_scalar("SELECT entry::text FROM audit.entry entry")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    format!("{events:?}{audits:?}")
}

#[tokio::test]
async fn credentials_are_sealed_at_rest() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    let (ciphertext, nonce, key_id, fingerprint): (Vec<u8>, Vec<u8>, String, String) =
        sqlx::query_as(
            "SELECT ciphertext, nonce, key_id, fingerprint FROM threads.pool_credential",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let plain = pooling::TOKEN_A.as_bytes();
    assert_ne!(ciphertext, plain);
    assert!(
        !ciphertext
            .windows(12)
            .any(|w| plain.windows(12).any(|p| p == w)),
        "no run of plaintext in the ciphertext"
    );
    assert_eq!(nonce.len(), 12);
    assert_eq!(key_id.len(), 8);
    assert_eq!(fingerprint, "1111");
    let row: String = sqlx::query_scalar("SELECT c::text FROM threads.pool_credential c")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(!row.contains("fictional-secret"));
}

#[tokio::test]
async fn a_secret_never_reaches_a_response_event_audit_row_or_log_line() {
    let (logs, _guard) = log::capture();
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let bucket = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    fx.seat(
        "claude-pool-02",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_B,
    )
    .await;
    let t = start_as(&fx, 1, "work").await;
    // Rotating the credential, listing, reading the thread, a limit hit with rotation, a
    // delivery to the holder: none of them leaks.
    let rotated = fx
        .pool_service()
        .set_credential(
            &fx.admin_cx(),
            bucket.id,
            SetCredential {
                credential_type: CredentialType::ClaudeOauthToken,
                secret: "sk-ant-oat01-fictional-secret-NEW99999".to_owned(),
            },
        )
        .await
        .unwrap();
    let listed = fx.pool_service().buckets(&fx.admin_cx()).await.unwrap();
    let detail = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    let key = t.summary.key.clone();
    let delivery = deliver_seat(&fx.deps, &key, 1).await.unwrap();
    wrapt_threads::pool::report_limit(
        &fx.deps,
        &key,
        &wrapt_threads_api::internal::LimitReport {
            generation: 1,
            lease_fence: 1,
            signal: wrapt_threads_api::internal::LimitSignal::LimitHit,
            resets_at: None,
            five_hour_pct: None,
            weekly_pct: None,
        },
    )
    .await
    .unwrap();

    for text in [
        serde_json::to_string(&rotated).unwrap(),
        serde_json::to_string(&listed).unwrap(),
        serde_json::to_string(&detail).unwrap(),
        format!("{delivery:?}"),
        everything_stored(&fx).await,
        logs.text(),
    ] {
        assert!(!text.contains("fictional-secret"), "leaked: {text}");
    }
    // The holder received the plaintext, and only the holder.
    assert_eq!(
        delivery.secret.expose(),
        "sk-ant-oat01-fictional-secret-NEW99999"
    );
}

#[tokio::test]
async fn without_a_seat_key_a_credential_is_refused_with_503() {
    let fx = Fx::with_pool_without_key().await;
    let b = fx
        .bucket(
            "claude-pool-01",
            BucketProvider::Anthropic,
            BucketSharing::Pooled,
            None,
            2,
        )
        .await;
    let e = fx
        .pool_service()
        .set_credential(
            &fx.admin_cx(),
            b.id,
            SetCredential {
                credential_type: CredentialType::ClaudeOauthToken,
                secret: pooling::TOKEN_A.to_owned(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::SeatStoreUnconfigured);
    assert_eq!(e.reason(), Some("seat_store_unconfigured"));
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.pool_credential")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn only_the_holder_of_the_live_lease_receives_the_seat_and_it_is_audited_without_content() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    let a = start_as(&fx, 1, "a").await;
    let b = start_as(&fx, 2, "b").await;
    let d = deliver_seat(&fx.deps, &a.summary.key, 1).await.unwrap();
    assert_eq!(d.secret.expose(), pooling::TOKEN_A);
    assert_eq!(d.credential_type, CredentialType::ClaudeOauthToken);
    assert_eq!(d.fence, 1);
    // Thread B's fence is 2: A cannot use it, nor B use A's.
    assert_eq!(
        deliver_seat(&fx.deps, &a.summary.key, 2).await.unwrap_err(),
        ThreadsError::LeaseMoved
    );
    assert_eq!(
        deliver_seat(&fx.deps, &b.summary.key, 1).await.unwrap_err(),
        ThreadsError::LeaseMoved
    );
    assert_eq!(
        deliver_seat(&fx.deps, "TH-99", 1).await.unwrap_err(),
        ThreadsError::NotFound
    );
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'threads.seat.delivered'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn rotating_a_credential_keeps_the_live_lease_valid() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    let t = start_as(&fx, 1, "a").await;
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            b.id,
            SetCredential {
                credential_type: CredentialType::ClaudeOauthToken,
                secret: pooling::TOKEN_B.to_owned(),
            },
        )
        .await
        .unwrap();
    let live: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.pool_credential WHERE revoked_at IS NULL")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(live, 1);
    let d = deliver_seat(&fx.deps, &t.summary.key, 1).await.unwrap();
    assert_eq!(d.secret.expose(), pooling::TOKEN_B);
}

#[tokio::test]
async fn write_back_re_seals_a_refreshed_codex_credential_for_the_live_lease_only() {
    let fx = Fx::with_pool().await;
    fx.set("threads.codex_enabled", json!(true)).await;
    fx.accept_pooled().await;
    let b = fx
        .bucket(
            "codex-1",
            BucketProvider::Openai,
            BucketSharing::Pooled,
            None,
            1,
        )
        .await;
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            b.id,
            SetCredential {
                credential_type: CredentialType::CodexAuthJson,
                secret: pooling::CODEX_JSON.to_owned(),
            },
        )
        .await
        .unwrap();
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "agent": "codex"})),
        )
        .await
        .unwrap();
    assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    let key = t.summary.key.clone();
    let credential: uuid::Uuid = sqlx::query_scalar("SELECT id FROM threads.pool_credential")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let credential = CredentialId::from_uuid(credential);
    let refreshed = SeatSecret::new(
        r#"{"tokens":{"account_id":"acct-fictional-0","access_token":"fictional-codex-access-NEW"}}"#,
    );
    // The same content is not stored again.
    let same = write_back(
        &fx.deps,
        credential,
        &key,
        1,
        &SeatSecret::new(pooling::CODEX_JSON),
        None,
    )
    .await
    .unwrap();
    assert!(!same.stored);
    let ack = write_back(&fx.deps, credential, &key, 1, &refreshed, None)
        .await
        .unwrap();
    assert!(ack.stored);
    assert_eq!(
        deliver_seat(&fx.deps, &key, 1)
            .await
            .unwrap()
            .secret
            .expose(),
        refreshed.expose()
    );
    // A stale fence, another thread's lease or another credential is refused.
    assert_eq!(
        write_back(&fx.deps, credential, &key, 7, &refreshed, None)
            .await
            .unwrap_err(),
        ThreadsError::LeaseMoved
    );
    assert_eq!(
        write_back(
            &fx.deps,
            CredentialId::from_uuid(uuid::Uuid::now_v7()),
            &key,
            1,
            &refreshed,
            None
        )
        .await
        .unwrap_err(),
        ThreadsError::LeaseMoved
    );
}

#[tokio::test]
async fn bucket_input_is_validated() {
    let fx = Fx::with_pool().await;
    let svc = fx.pool_service();
    let admin = fx.admin_cx();
    let base = || CreateBucket {
        label: Some("claude-pool-01".to_owned()),
        provider: BucketProvider::Anthropic,
        plan: None,
        sharing: BucketSharing::Pooled,
        holder_id: None,
        slots: None,
        account_email: None,
        credential: None,
    };
    let created = svc.create_bucket(&admin, base()).await.unwrap();
    assert_eq!(created.slots, 2, "Claude defaults to two slots");
    assert!(matches!(
        svc.create_bucket(&admin, base()).await.unwrap_err(),
        ThreadsError::Conflict(_)
    ));
    for bad in [
        CreateBucket {
            label: Some("x".repeat(101)),
            ..base()
        },
        CreateBucket {
            label: Some("x".into()),
            slots: Some(0),
            account_email: None,
            credential: None,
            ..base()
        },
        CreateBucket {
            label: Some("y".into()),
            slots: Some(21),
            account_email: None,
            credential: None,
            ..base()
        },
        CreateBucket {
            label: Some("z".into()),
            holder_id: Some(user(1)),
            ..base()
        },
        CreateBucket {
            label: Some("w".into()),
            sharing: BucketSharing::Personal,
            ..base()
        },
    ] {
        assert!(matches!(
            svc.create_bucket(&admin, bad).await.unwrap_err(),
            ThreadsError::Invalid(_)
        ));
    }
    let codex_default = svc
        .create_bucket(
            &admin,
            CreateBucket {
                label: Some("codex".into()),
                provider: BucketProvider::Openai,
                ..base()
            },
        )
        .await
        .unwrap();
    // Four by default: threads on a host runner share the login (ADR-0054, 2026-12-09).
    assert_eq!(codex_default.slots, 4);
    // A credential must fit the provider and not be empty.
    for (ty, secret) in [
        (CredentialType::CodexAuthJson, "{}"),
        (CredentialType::ClaudeOauthToken, "   "),
    ] {
        let e = svc
            .set_credential(
                &admin,
                created.id,
                SetCredential {
                    credential_type: ty,
                    secret: secret.to_owned(),
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(e, ThreadsError::Invalid(_)), "{e:?}");
    }
    // Update checks the version.
    let updated = svc
        .update_bucket(
            &admin,
            created.id,
            wrapt_threads_api::UpdateBucket {
                slots: Some(3),
                ..Default::default()
            },
            Some(created.version),
        )
        .await
        .unwrap();
    assert_eq!(updated.slots, 3);
    assert!(matches!(
        svc.update_bucket(
            &admin,
            created.id,
            wrapt_threads_api::UpdateBucket::default(),
            Some(created.version),
        )
        .await
        .unwrap_err(),
        ThreadsError::VersionConflict { .. }
    ));
}

#[tokio::test]
async fn only_administrators_see_and_manage_the_pool() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    fx.seat(
        "ann-personal",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_B,
    )
    .await;
    fx.probe.answer(wrapt_threads::seats::ProbeOutcome::Refused);
    let svc = fx.pool_service();
    let all = svc.buckets(&fx.admin_cx()).await.unwrap();
    let pooled = all.iter().find(|b| b.label == "claude-pool-01").unwrap();
    svc.check_bucket(&fx.admin_cx(), pooled.id).await.unwrap();
    let admin_view = svc.buckets(&fx.admin_cx()).await.unwrap();
    assert_eq!(admin_view.len(), 2);
    assert!(admin_view.iter().all(|b| b.credential.is_some()));
    assert_eq!(
        admin_view
            .iter()
            .find(|b| b.label == "claude-pool-01")
            .unwrap()
            .credential
            .as_ref()
            .unwrap()
            .fingerprint,
        "1111"
    );
    // Members cannot even look (ADR-0054, 2026-10-26: the pool is admin-only).
    for who in [member(2), member(1)] {
        assert_eq!(
            svc.buckets(&fx.cx(who)).await.unwrap_err(),
            ThreadsError::Forbidden
        );
    }
    // Members, guests and agents cannot manage; guests and agents cannot look either.
    let create = || CreateBucket {
        label: Some("x".to_owned()),
        provider: BucketProvider::Anthropic,
        plan: None,
        sharing: BucketSharing::Pooled,
        holder_id: None,
        slots: None,
        account_email: None,
        credential: None,
    };
    assert_eq!(
        svc.create_bucket(&fx.cx(member(2)), create())
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        svc.buckets(&fx.cx(guest(3))).await.unwrap_err(),
        ThreadsError::Forbidden
    );
    let (_, agent_principal) = agent(1);
    let agent_cx = fx.cx(agent_principal);
    assert_eq!(
        svc.buckets(&agent_cx).await.unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        svc.create_bucket(&agent_cx, create()).await.unwrap_err(),
        ThreadsError::Forbidden
    );
    let pat_admin = fx.cx(Principal::new(user(4), Role::Admin, PrincipalKind::Pat));
    assert!(svc.create_bucket(&pat_admin, create()).await.is_ok());
}

#[tokio::test]
async fn the_acceptance_of_pooled_seats_needs_an_administrator_with_a_recent_sign_in() {
    let fx = Fx::with_pool().await;
    let svc = fx.pool_service();
    let body = || AcceptPooled {
        note: Some("Decided in the owner's note (fictional).".into()),
        reference: Some("N-1".into()),
    };
    assert_eq!(
        svc.accept_pooled(&fx.cx(member(1)), body())
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        svc.accept_pooled(&fx.stale_admin_cx(), body())
            .await
            .unwrap_err(),
        ThreadsError::StepUpRequired
    );
    let pat = fx.cx(Principal::new(user(4), Role::Admin, PrincipalKind::Pat));
    assert_eq!(
        svc.accept_pooled(&pat, body()).await.unwrap_err(),
        ThreadsError::StepUpRequired
    );
    assert!(
        svc.pooled_acceptances(&fx.admin_cx())
            .await
            .unwrap()
            .is_empty()
    );
    let accepted = svc.accept_pooled(&fx.admin_cx(), body()).await.unwrap();
    assert_eq!(accepted.accepted_by, user(4));
    assert_eq!(accepted.reference, "N-1");
    assert_eq!(
        svc.pooled_acceptances(&fx.admin_cx()).await.unwrap().len(),
        1
    );
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'threads.pooled_accepted'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn a_codex_bucket_takes_one_to_twenty_slots_and_defaults_to_four() {
    let fx = Fx::with_pool().await;
    let svc = fx.pool_service();
    let admin = fx.admin_cx();
    let codex = |label: &str, slots| CreateBucket {
        label: Some(label.to_owned()),
        provider: BucketProvider::Openai,
        plan: None,
        sharing: BucketSharing::Pooled,
        holder_id: None,
        slots,
        account_email: None,
        credential: None,
    };
    // Threads on a host runner share one auth.json per login (ADR-0054, 2026-12-09): a Codex
    // bucket takes several slots on create and on update.
    let three = svc
        .create_bucket(&admin, codex("codex-three", Some(3)))
        .await
        .unwrap();
    assert_eq!(three.slots, 3);
    let two = svc
        .update_bucket(
            &admin,
            three.id,
            wrapt_threads_api::UpdateBucket {
                slots: Some(2),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(two.slots, 2);
    // Without slots: four for Codex (the host runner's default max_running), two for Claude.
    let default = svc
        .create_bucket(&admin, codex("codex-default", None))
        .await
        .unwrap();
    assert_eq!(default.slots, 4);
    let claude = svc
        .create_bucket(
            &admin,
            CreateBucket {
                provider: BucketProvider::Anthropic,
                ..codex("claude-default", None)
            },
        )
        .await
        .unwrap();
    assert_eq!(claude.slots, 2);
    // Outside 1 to 20 is refused for both providers.
    for (provider, slots) in [
        (BucketProvider::Openai, 0),
        (BucketProvider::Openai, 21),
        (BucketProvider::Anthropic, 0),
        (BucketProvider::Anthropic, 21),
    ] {
        let e = svc
            .create_bucket(
                &admin,
                CreateBucket {
                    provider,
                    ..codex(&format!("bad-{}-{slots}", provider.as_str()), Some(slots))
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(e, ThreadsError::Invalid(_)), "{e:?}");
    }
    // The summary counts the stored Codex slots (of buckets with a credential).
    svc.set_credential(
        &admin,
        default.id,
        SetCredential {
            credential_type: CredentialType::CodexAuthJson,
            secret: pooling::CODEX_JSON.to_owned(),
        },
    )
    .await
    .unwrap();
    let s = svc.summary(&admin).await.unwrap();
    assert_eq!(s.unit, wrapt_threads_api::PoolUnit::Slots);
    assert_eq!((s.total, s.free), (4, 4));
}

#[tokio::test]
async fn the_upgrade_moves_one_slot_codex_buckets_to_four_and_keeps_every_other_row() {
    const MIGRATION: &str = include_str!("../../migrations/20261209120000_codex_bucket_slots.sql");
    let fx = Fx::with_pool().await;
    let make = |label: &'static str, provider| {
        let fx = &fx;
        async move {
            fx.bucket(label, provider, BucketSharing::Pooled, None, 1)
                .await
        }
    };
    let one = make("codex-one", BucketProvider::Openai).await;
    let three = make("codex-three", BucketProvider::Openai).await;
    let claude = make("claude-one", BucketProvider::Anthropic).await;
    let removed = make("codex-removed", BucketProvider::Openai).await;
    // The rows as an older release stored them.
    sqlx::query(
        "UPDATE threads.capacity_bucket SET slots = CASE label WHEN 'codex-three' THEN 3 ELSE 1 END,
                removed_at = CASE label WHEN 'codex-removed' THEN now() END",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let row = |id: wrapt_threads_api::BucketId| {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT slots, version FROM threads.capacity_bucket WHERE id = $1",
        )
        .bind(id.as_uuid())
        .fetch_one(fx.test.admin())
    };
    let before = row(one.id).await.unwrap().1;
    sqlx::raw_sql(MIGRATION)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row(one.id).await.unwrap(), (4, before + 1));
    assert_eq!(row(three.id).await.unwrap().0, 3);
    assert_eq!(row(claude.id).await.unwrap().0, 1);
    assert_eq!(row(removed.id).await.unwrap().0, 1);
    // Running it again changes nothing.
    sqlx::raw_sql(MIGRATION)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row(one.id).await.unwrap(), (4, before + 1));
}

#[tokio::test]
async fn a_second_concurrent_lease_on_a_codex_bucket_queues_even_with_stored_extra_slots() {
    let fx = Fx::with_pool().await;
    fx.set("threads.codex_enabled", json!(true)).await;
    fx.accept_pooled().await;
    let b = fx
        .bucket(
            "codex-1",
            BucketProvider::Openai,
            BucketSharing::Pooled,
            None,
            1,
        )
        .await;
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            b.id,
            SetCredential {
                credential_type: CredentialType::CodexAuthJson,
                secret: pooling::CODEX_JSON.to_owned(),
            },
        )
        .await
        .unwrap();
    // A row stored before the limit existed.
    sqlx::query("UPDATE threads.capacity_bucket SET slots = 3 WHERE id = $1")
        .bind(b.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let start = |n: u128, goal: &'static str| {
        let (service, cx) = (fx.service.clone(), fx.cx(member(n)));
        async move {
            service
                .create(&cx, input(json!({"goal": goal, "agent": "codex"})))
                .await
                .unwrap()
        }
    };
    let first = start(1, "one").await;
    assert_eq!(first.summary.status, ThreadStatus::Provisioning);
    let second = start(2, "two").await;
    assert_eq!(second.summary.status, ThreadStatus::Queued);
    assert_eq!(fx.lease_count("active").await, 1);
}

fn limit_hit(
    fence: u64,
    resets_at: Option<wrapt_core::Timestamp>,
) -> wrapt_threads_api::internal::LimitReport {
    wrapt_threads_api::internal::LimitReport {
        generation: 1,
        lease_fence: fence,
        signal: wrapt_threads_api::internal::LimitSignal::LimitHit,
        resets_at,
        five_hour_pct: None,
        weekly_pct: None,
    }
}

fn after(fx: &Fx, secs: i64) -> wrapt_core::Timestamp {
    wrapt_core::Timestamp::from_jiff(fx.now().as_jiff() + jiff::SignedDuration::from_secs(secs))
}

async fn cooling_after(fx: &Fx, secs: i64) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM threads.capacity_bucket WHERE cooling_until > $1")
        .bind(after(fx, secs))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_guest_reported_reset_is_bounded_to_one_provider_window() {
    // F2-4: a reset 400 days away cools the bucket for at most the five-hour window.
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    fx.seat("b-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_B)
        .await;
    let t = start_as(&fx, 1, "work").await;
    wrapt_threads::pool::report_limit(
        &fx.deps,
        &t.summary.key,
        &limit_hit(1, Some(after(&fx, 400 * 24 * 3600))),
    )
    .await
    .unwrap();
    assert_eq!(cooling_after(&fx, 5 * 3600 + 1).await, 0);
    assert_eq!(cooling_after(&fx, 0).await, 1);
}

#[tokio::test]
async fn a_thread_that_keeps_reporting_limits_rotates_once_and_then_waits() {
    // F2-4: three hits in a row cool two buckets at most; the third seat stays usable.
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    for (name, token) in [
        ("a-pool", pooling::TOKEN_A),
        ("b-pool", pooling::TOKEN_B),
        ("c-pool", pooling::TOKEN_C),
    ] {
        fx.seat(name, BucketSharing::Pooled, None, 2, token).await;
    }
    let t = start_as(&fx, 1, "work").await;
    let first = wrapt_threads::pool::report_limit(&fx.deps, &t.summary.key, &limit_hit(1, None))
        .await
        .unwrap();
    assert!(first.rotated);
    let second = wrapt_threads::pool::report_limit(&fx.deps, &t.summary.key, &limit_hit(2, None))
        .await
        .unwrap();
    assert!(!second.rotated, "a second rotation inside the window");
    // The periodic job does not rotate it either.
    wrapt_threads::pool::jobs::uncool(&fx.deps).await.unwrap();
    let third = wrapt_threads::pool::report_limit(&fx.deps, &t.summary.key, &limit_hit(2, None))
        .await
        .unwrap();
    assert!(!third.rotated);
    assert_eq!(cooling_after(&fx, 0).await, 2);
}

#[tokio::test]
async fn a_write_back_of_another_account_is_refused_and_the_credential_stays() {
    // F2-5: a refresh keeps the account; another account's auth.json is not stored.
    let fx = Fx::with_pool().await;
    fx.set("threads.codex_enabled", json!(true)).await;
    fx.accept_pooled().await;
    let b = fx
        .bucket(
            "codex-1",
            BucketProvider::Openai,
            BucketSharing::Pooled,
            None,
            1,
        )
        .await;
    let original =
        r#"{"tokens":{"account_id":"acct-fictional-1","access_token":"fictional-codex-access-1"}}"#;
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            b.id,
            SetCredential {
                credential_type: CredentialType::CodexAuthJson,
                secret: original.to_owned(),
            },
        )
        .await
        .unwrap();
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "agent": "codex"})),
        )
        .await
        .unwrap();
    assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    let key = t.summary.key.clone();
    let (credential, before): (uuid::Uuid, Vec<u8>) =
        sqlx::query_as("SELECT id, ciphertext FROM threads.pool_credential")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let credential = CredentialId::from_uuid(credential);
    for forged in [
        r#"{"tokens":{"account_id":"acct-attacker","access_token":"x"}}"#,
        r#"{"OPENAI_API_KEY":"sk-fictional-attacker"}"#,
        r#"{"tokens":{"access_token":"no-account"}}"#,
        // The account id kept, the tokens gone or replaced by nothing.
        r#"{"tokens":{"account_id":"acct-fictional-1"}}"#,
        r#"{"tokens":{"account_id":"acct-fictional-1","access_token":""}}"#,
        r#"["not","an","object"]"#,
    ] {
        let e = write_back(
            &fx.deps,
            credential,
            &key,
            1,
            &SeatSecret::new(forged),
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(e, ThreadsError::Invalid(_)), "{forged}: {e:?}");
    }
    let after: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM threads.pool_credential")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(before, after);
    // The same account refreshes.
    let ok = write_back(
        &fx.deps,
        credential,
        &key,
        1,
        &SeatSecret::new(
            r#"{"tokens":{"account_id":"acct-fictional-1","access_token":"fictional-codex-access-2"}}"#,
        ),
        None,
    )
    .await
    .unwrap();
    assert!(ok.stored);
}

// ---- The pool keeps the newest pair of a shared Codex login (ADR-0054, 2026-12-09) ----

/// A fictional Codex `auth.json` of account `acct-fictional-0` whose access token expires at
/// `exp` (a JWT built here, no signature), or an opaque token without `exp`.
fn codex_doc(exp: Option<i64>, refresh: &str) -> String {
    use base64::Engine as _;
    let part = |v: serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
    };
    let access = exp.map_or_else(
        || format!("opaque-fictional-{refresh}"),
        |e| {
            format!(
                "{}.{}.sig",
                part(json!({"alg": "none"})),
                part(json!({"exp": e}))
            )
        },
    );
    json!({"tokens": {"account_id": "acct-fictional-0", "access_token": access,
        "refresh_token": refresh}})
    .to_string()
}

/// A pooled Codex bucket holding `doc`, one thread leasing it; `(thread key, credential)`.
async fn codex_lease(fx: &Fx, doc: &str) -> (String, CredentialId) {
    fx.set("threads.codex_enabled", json!(true)).await;
    fx.accept_pooled().await;
    let b = fx
        .bucket(
            "codex-1",
            BucketProvider::Openai,
            BucketSharing::Pooled,
            None,
            1,
        )
        .await;
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            b.id,
            SetCredential {
                credential_type: CredentialType::CodexAuthJson,
                secret: doc.to_owned(),
            },
        )
        .await
        .unwrap();
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "agent": "codex"})),
        )
        .await
        .unwrap();
    assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    let credential: uuid::Uuid = sqlx::query_scalar("SELECT id FROM threads.pool_credential")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (t.summary.key, CredentialId::from_uuid(credential))
}

#[tokio::test]
async fn an_older_pair_written_back_is_ignored_and_a_newer_one_is_stored() {
    let fx = Fx::with_pool().await;
    let now = fx.now().as_jiff().as_second();
    let stored = codex_doc(Some(now + 7200), "rt-2");
    let (key, credential) = codex_lease(&fx, &stored).await;
    let delivered = || async { deliver_seat(&fx.deps, &key, 1).await.unwrap().secret };
    // Another thread of the host runner sends a pair its file had before the last refresh.
    let older = SeatSecret::new(codex_doc(Some(now + 3600), "rt-1"));
    let ack = write_back(&fx.deps, credential, &key, 1, &older, None)
        .await
        .unwrap();
    assert!(!ack.stored);
    assert_eq!(delivered().await.expose(), stored);
    // A newer pair is stored.
    let newer = codex_doc(Some(now + 10_800), "rt-3");
    let ack = write_back(
        &fx.deps,
        credential,
        &key,
        1,
        &SeatSecret::new(&newer),
        None,
    )
    .await
    .unwrap();
    assert!(ack.stored);
    assert_eq!(delivered().await.expose(), newer);
    // A pair whose age nothing tells (opaque tokens, no last_refresh) is stored, as before.
    let unknown = codex_doc(None, "rt-4");
    let opaque = SeatSecret::new(&unknown);
    let fx2 = Fx::with_pool().await;
    let (key2, credential2) = codex_lease(&fx2, &codex_doc(None, "rt-0")).await;
    let ack = write_back(&fx2.deps, credential2, &key2, 1, &opaque, None)
        .await
        .unwrap();
    assert!(ack.stored);
}

#[tokio::test]
async fn a_new_login_raises_the_revision_and_the_previous_logins_write_backs_are_ignored() {
    let fx = Fx::with_pool().await;
    let now = fx.now().as_jiff().as_second();
    let (key, credential) = codex_lease(&fx, &codex_doc(Some(now + 3600), "rt-a")).await;
    assert_eq!(
        deliver_seat(&fx.deps, &key, 1)
            .await
            .unwrap()
            .login_revision,
        1
    );
    // The administrator pastes a new login of the bucket: revision 2.
    let bucket: uuid::Uuid = sqlx::query_scalar("SELECT id FROM threads.capacity_bucket")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let new_login = codex_doc(Some(now + 1800), "rt-b");
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            wrapt_threads_api::BucketId::from_uuid(bucket),
            SetCredential {
                credential_type: CredentialType::CodexAuthJson,
                secret: new_login.clone(),
            },
        )
        .await
        .unwrap();
    let delivery = deliver_seat(&fx.deps, &key, 1).await.unwrap();
    assert_eq!(delivery.login_revision, 2);
    assert_eq!(delivery.secret.expose(), new_login);
    // A thread still on the first login refreshed it: newer, but of the previous login.
    let refreshed_a = SeatSecret::new(codex_doc(Some(now + 7200), "rt-a2"));
    let ack = write_back(&fx.deps, credential, &key, 1, &refreshed_a, Some(1))
        .await
        .unwrap();
    assert!(!ack.stored);
    assert_eq!(
        deliver_seat(&fx.deps, &key, 1)
            .await
            .unwrap()
            .secret
            .expose(),
        new_login
    );
    // The current login's refresh is stored.
    let refreshed_b = codex_doc(Some(now + 9000), "rt-b2");
    let ack = write_back(
        &fx.deps,
        credential,
        &key,
        1,
        &SeatSecret::new(&refreshed_b),
        Some(2),
    )
    .await
    .unwrap();
    assert!(ack.stored);
}
