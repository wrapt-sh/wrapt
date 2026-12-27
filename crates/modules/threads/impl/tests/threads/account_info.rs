//! Account info of the seat pool (ADR-0054): the plan and the email learned from the pasted
//! credential, an optional label, and what a rotation does with them. Fakes only.

use base64::Engine as _;
use serde_json::json;
use wrapt_threads_api::{
    BucketProvider, BucketSharing, CreateBucket, CredentialType, PlanSource, SetCredential,
    ThreadsError, UpdateBucket,
};

use crate::support::*;

const TOKEN: &str = "sk-ant-oat01-fictional-1234";

fn create(provider: BucketProvider) -> CreateBucket {
    CreateBucket {
        label: None,
        provider,
        plan: None,
        account_email: None,
        sharing: BucketSharing::Pooled,
        holder_id: None,
        slots: None,
        credential: None,
    }
}

fn claude(secret: &str) -> SetCredential {
    SetCredential {
        credential_type: CredentialType::ClaudeOauthToken,
        secret: secret.to_owned(),
    }
}

fn codex_auth(email: &str, plan: &str) -> String {
    let part = |v: serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
    };
    let jwt = format!(
        "{}.{}.sig",
        part(json!({"alg": "none"})),
        part(json!({"email": email, "https://api.openai.com/auth": {"chatgpt_plan_type": plan}}))
    );
    json!({"tokens": {"id_token": jwt, "access_token": "a", "refresh_token": "r"}}).to_string()
}

#[tokio::test]
async fn create_without_a_label_names_the_bucket_from_the_credential() {
    let fx = Fx::with_pool().await;
    fx.probe
        .account(Some("alice@acme.example"), Some("Claude Max"));
    let svc = fx.pool_service();
    let bucket = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                credential: Some(claude(TOKEN)),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    assert_eq!(bucket.label, "Claude Max · alice@acme.example");
    assert_eq!(bucket.plan, "Claude Max");
    assert_eq!(bucket.plan_source, PlanSource::Credential);
    assert_eq!(bucket.account_email.as_deref(), Some("alice@acme.example"));
    assert_eq!(bucket.credential.unwrap().fingerprint, "1234");
    // The same account twice: the second label is made unique.
    let again = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                credential: Some(claude(TOKEN)),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    assert_eq!(again.label, "Claude Max · alice@acme.example (2)");
}

#[tokio::test]
async fn an_unknown_account_gets_a_numbered_label() {
    let fx = Fx::with_pool().await;
    let svc = fx.pool_service();
    let first = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                credential: Some(claude(TOKEN)),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    assert_eq!(first.label, "Claude seat 1");
    assert_eq!(first.plan, "");
    assert_eq!(first.plan_source, PlanSource::Manual);
    assert_eq!(first.account_email, None);
    let second = svc
        .create_bucket(&fx.admin_cx(), create(BucketProvider::Anthropic))
        .await
        .unwrap();
    assert_eq!(second.label, "Claude seat 2");
    let codex = svc
        .create_bucket(&fx.admin_cx(), create(BucketProvider::Openai))
        .await
        .unwrap();
    assert_eq!(codex.label, "Codex seat 1");
}

#[tokio::test]
async fn a_codex_id_token_gives_plan_and_email_locally() {
    let fx = Fx::with_pool().await;
    let bucket = fx
        .pool_service()
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                credential: Some(SetCredential {
                    credential_type: CredentialType::CodexAuthJson,
                    secret: codex_auth("bob@acme.example", "pro"),
                }),
                ..create(BucketProvider::Openai)
            },
        )
        .await
        .unwrap();
    assert_eq!(bucket.plan, "ChatGPT Pro");
    assert_eq!(bucket.account_email.as_deref(), Some("bob@acme.example"));
    assert_eq!(bucket.label, "ChatGPT Pro · bob@acme.example");
    assert!(
        fx.probe.calls.lock().unwrap().is_empty(),
        "no network for Codex"
    );
}

#[tokio::test]
async fn a_manual_plan_and_a_given_label_win_over_the_credential() {
    let fx = Fx::with_pool().await;
    fx.probe
        .account(Some("alice@acme.example"), Some("Claude Pro"));
    let svc = fx.pool_service();
    let bucket = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                label: Some("mine".into()),
                plan: Some("Claude Max".into()),
                credential: Some(claude(TOKEN)),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    assert_eq!(bucket.label, "mine");
    assert_eq!(bucket.plan, "Claude Max");
    assert_eq!(bucket.plan_source, PlanSource::Manual);
    // A rotation never overwrites the manual plan nor the chosen label, but learns the email.
    fx.probe
        .account(Some("alice@acme.example"), Some("Claude Pro"));
    let rotated = svc
        .set_credential(&fx.admin_cx(), bucket.id, claude(TOKEN))
        .await
        .unwrap();
    assert_eq!(rotated.plan, "Claude Max");
    assert_eq!(rotated.label, "mine");
}

#[tokio::test]
async fn the_claude_credentials_json_stores_only_the_access_token() {
    let fx = Fx::with_pool().await;
    let json_secret = json!({"claudeAiOauth": {
        "accessToken": TOKEN,
        "refreshToken": "sk-ant-ort01-fictional-9999",
        "subscriptionType": "max",
        "rateLimitTier": "default_claude_max_5x"
    }})
    .to_string();
    let bucket = fx
        .pool_service()
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                credential: Some(claude(&json_secret)),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    assert_eq!(bucket.plan, "Claude Max 5x");
    assert_eq!(bucket.credential.unwrap().fingerprint, "1234");
    assert!(matches!(
        fx.pool_service()
            .create_bucket(
                &fx.admin_cx(),
                CreateBucket {
                    credential: Some(claude(r#"{"claudeAiOauth": {}}"#)),
                    ..create(BucketProvider::Anthropic)
                },
            )
            .await
            .unwrap_err(),
        ThreadsError::Invalid(_)
    ));
}

#[tokio::test]
async fn an_inline_credential_needs_the_seat_store_and_the_right_type() {
    let fx = Fx::with_pool_without_key().await;
    assert_eq!(
        fx.pool_service()
            .create_bucket(
                &fx.admin_cx(),
                CreateBucket {
                    credential: Some(claude(TOKEN)),
                    ..create(BucketProvider::Anthropic)
                },
            )
            .await
            .unwrap_err(),
        ThreadsError::SeatStoreUnconfigured
    );
    let fx = Fx::with_pool().await;
    assert!(matches!(
        fx.pool_service()
            .create_bucket(
                &fx.admin_cx(),
                CreateBucket {
                    credential: Some(SetCredential {
                        credential_type: CredentialType::CodexAuthJson,
                        secret: "{}".into(),
                    }),
                    ..create(BucketProvider::Anthropic)
                },
            )
            .await
            .unwrap_err(),
        ThreadsError::Invalid(_)
    ));
    let none: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.capacity_bucket")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(none, 0, "a refused create leaves nothing behind");
}

#[tokio::test]
async fn a_rotation_to_another_account_warns_and_is_kept() {
    let fx = Fx::with_pool().await;
    fx.probe
        .account(Some("alice@acme.example"), Some("Claude Max"));
    let svc = fx.pool_service();
    let bucket = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                credential: Some(claude(TOKEN)),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    // Same account (any case): no warning.
    fx.probe
        .account(Some("Alice@Acme.example"), Some("Claude Max"));
    let same = svc
        .set_credential(
            &fx.admin_cx(),
            bucket.id,
            claude("sk-ant-oat01-fictional-5678"),
        )
        .await
        .unwrap();
    assert_eq!(same.account_warning, None);
    assert_eq!(same.credential.unwrap().fingerprint, "5678");
    // Another account: the rotation stays, the email and the generated label follow, a warning.
    fx.probe
        .account(Some("carol@acme.example"), Some("Claude Pro"));
    let other = svc
        .set_credential(
            &fx.admin_cx(),
            bucket.id,
            claude("sk-ant-oat01-fictional-9012"),
        )
        .await
        .unwrap();
    let warning = other.account_warning.clone().unwrap();
    assert!(warning.contains("different account"), "{warning}");
    assert_eq!(other.account_email.as_deref(), Some("carol@acme.example"));
    assert_eq!(other.plan, "Claude Pro");
    assert_eq!(other.label, "Claude Pro · carol@acme.example");
    assert_eq!(other.credential.unwrap().fingerprint, "9012");
    // The warning is not stored: the next read has none.
    let listed = svc.buckets(&fx.admin_cx()).await.unwrap();
    assert_eq!(listed[0].account_warning, None);
    // The email is in the pool screens only: no audit row and no event carries it.
    let events: Vec<String> = sqlx::query_scalar("SELECT payload::text FROM events.outbox")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    let audits: Vec<String> = sqlx::query_scalar("SELECT entry::text FROM audit.entry entry")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    let stored = format!("{events:?}{audits:?}");
    assert!(!stored.contains("acme.example"), "{stored}");
}

#[tokio::test]
async fn only_a_generated_label_follows_the_account() {
    let fx = Fx::with_pool().await;
    fx.probe
        .account(Some("alice@acme.example"), Some("Claude Max"));
    let svc = fx.pool_service();
    let auto = svc
        .create_bucket(&fx.admin_cx(), create(BucketProvider::Anthropic))
        .await
        .unwrap();
    assert_eq!(auto.label, "Claude seat 1");
    let auto = svc
        .set_credential(&fx.admin_cx(), auto.id, claude(TOKEN))
        .await
        .unwrap();
    assert_eq!(auto.label, "Claude Max · alice@acme.example");
    assert_eq!(auto.plan_source, PlanSource::Credential);
    // Renaming by hand ends the automatic label.
    let renamed = svc
        .update_bucket(
            &fx.admin_cx(),
            auto.id,
            UpdateBucket {
                label: Some("kept".into()),
                ..UpdateBucket::default()
            },
            None,
        )
        .await
        .unwrap();
    fx.probe
        .account(Some("carol@acme.example"), Some("Claude Pro"));
    let rotated = svc
        .set_credential(&fx.admin_cx(), renamed.id, claude(TOKEN))
        .await
        .unwrap();
    assert_eq!(rotated.label, "kept");
    assert_eq!(rotated.account_email.as_deref(), Some("carol@acme.example"));
}

#[tokio::test]
async fn editing_the_plan_and_the_email() {
    let fx = Fx::with_pool().await;
    fx.probe
        .account(Some("alice@acme.example"), Some("Claude Pro"));
    let svc = fx.pool_service();
    let bucket = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                credential: Some(claude(TOKEN)),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    assert_eq!(bucket.plan_source, PlanSource::Credential);
    let manual = svc
        .update_bucket(
            &fx.admin_cx(),
            bucket.id,
            UpdateBucket {
                plan: Some("Claude Max".into()),
                account_email: Some(Some("dana@acme.example".into())),
                ..UpdateBucket::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(manual.plan_source, PlanSource::Manual);
    assert_eq!(manual.plan, "Claude Max");
    assert_eq!(manual.account_email.as_deref(), Some("dana@acme.example"));
    // Untouched fields stay.
    let slots_only = svc
        .update_bucket(
            &fx.admin_cx(),
            bucket.id,
            UpdateBucket {
                slots: Some(3),
                ..UpdateBucket::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        slots_only.account_email.as_deref(),
        Some("dana@acme.example")
    );
    assert_eq!(slots_only.plan_source, PlanSource::Manual);
    // A bad email is refused; a blank one clears; a blank plan hands the plan back.
    assert!(matches!(
        svc.update_bucket(
            &fx.admin_cx(),
            bucket.id,
            UpdateBucket {
                account_email: Some(Some("not an email".into())),
                ..UpdateBucket::default()
            },
            None,
        )
        .await
        .unwrap_err(),
        ThreadsError::Invalid(_)
    ));
    let cleared = svc
        .update_bucket(
            &fx.admin_cx(),
            bucket.id,
            UpdateBucket {
                plan: Some(" ".into()),
                account_email: Some(Some(" ".into())),
                ..UpdateBucket::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(cleared.account_email, None);
    assert_eq!(cleared.plan, "");
    assert_eq!(cleared.plan_source, PlanSource::Credential);
    let refilled = svc
        .set_credential(&fx.admin_cx(), bucket.id, claude(TOKEN))
        .await
        .unwrap();
    assert_eq!(refilled.plan, "Claude Pro");
}

#[tokio::test]
async fn the_email_is_for_administrators_only() {
    let fx = Fx::with_pool().await;
    fx.probe.account(Some("alice@acme.example"), None);
    let svc = fx.pool_service();
    svc.create_bucket(
        &fx.admin_cx(),
        CreateBucket {
            credential: Some(claude(TOKEN)),
            ..create(BucketProvider::Anthropic)
        },
    )
    .await
    .unwrap();
    // The whole pool refuses members; the email never reaches them.
    assert_eq!(
        svc.buckets(&fx.cx(member(1))).await.unwrap_err(),
        ThreadsError::Forbidden
    );
}

#[tokio::test]
async fn thread_views_carry_no_email() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "Claude Max · alice@acme.example",
        BucketSharing::Pooled,
        None,
        2,
        "sk-ant-oat01-fictional-1234",
    )
    .await;
    fx.accept_pooled().await;
    let thread = fx
        .service
        .create(&fx.cx(member(1)), start_input("work"))
        .await
        .unwrap();
    let key = thread.summary.key.clone();
    let admin = fx.admin_cx();
    let detail = fx.service.get(&admin, &key).await.unwrap();
    let text = serde_json::to_string(&detail).unwrap();
    assert!(!text.contains("acme.example"), "{text}");
    assert!(
        text.contains("Claude Max"),
        "the seat is still named: {text}"
    );
    let list = fx.service.list(&admin, Default::default()).await.unwrap();
    let text = serde_json::to_string(&list).unwrap();
    assert!(!text.contains("acme.example"), "{text}");
}

#[tokio::test]
async fn a_stalled_profile_lookup_still_saves_the_credential_as_unknown() {
    let fx = Fx::with_pool().await;
    fx.probe
        .account(Some("alice@acme.example"), Some("Claude Max"));
    fx.probe
        .hang
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let started = std::time::Instant::now();
    let bucket = fx
        .pool_service()
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                credential: Some(claude(TOKEN)),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(8));
    assert_eq!(bucket.label, "Claude seat 1");
    assert_eq!(bucket.account_email, None);
    assert_eq!(bucket.credential.unwrap().fingerprint, "1234");
    let started = std::time::Instant::now();
    let rotated = fx
        .pool_service()
        .set_credential(
            &fx.admin_cx(),
            bucket.id,
            claude("sk-ant-oat01-fictional-5678"),
        )
        .await
        .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(8));
    assert_eq!(rotated.credential.unwrap().fingerprint, "5678");
}

#[tokio::test]
async fn editing_details_recomputes_a_generated_label_only() {
    let fx = Fx::with_pool().await;
    fx.probe
        .account(Some("alice@acme.example"), Some("Claude Pro"));
    let svc = fx.pool_service();
    let auto = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                credential: Some(claude(TOKEN)),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    assert_eq!(auto.label, "Claude Pro · alice@acme.example");
    let patch = |plan: Option<&str>, email: Option<&str>| UpdateBucket {
        plan: plan.map(str::to_owned),
        account_email: email.map(|e| Some(e.to_owned())),
        ..UpdateBucket::default()
    };
    let changed = svc
        .update_bucket(
            &fx.admin_cx(),
            auto.id,
            patch(Some("Claude Max"), None),
            None,
        )
        .await
        .unwrap();
    assert_eq!(changed.label, "Claude Max · alice@acme.example");
    let cleared = svc
        .update_bucket(&fx.admin_cx(), auto.id, patch(None, Some(" ")), None)
        .await
        .unwrap();
    assert_eq!(cleared.account_email, None);
    assert_eq!(cleared.label, "Claude Max");
    // A second generated label that would collide gets a suffix.
    let other = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                plan: Some("Claude Max".into()),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    assert_eq!(other.label, "Claude Max (2)");
    // A label an administrator chose is kept.
    let named = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                label: Some("mine".into()),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    let kept = svc
        .update_bucket(
            &fx.admin_cx(),
            named.id,
            patch(Some("Claude Pro"), Some("bob@acme.example")),
            None,
        )
        .await
        .unwrap();
    assert_eq!(kept.label, "mine");
}

#[test]
fn account_email_in_a_patch_distinguishes_omitted_null_and_a_value() {
    let omitted: UpdateBucket = serde_json::from_value(json!({"slots": 2})).unwrap();
    assert_eq!(omitted.account_email, None);
    let null: UpdateBucket = serde_json::from_value(json!({"account_email": null})).unwrap();
    assert_eq!(null.account_email, Some(None));
    let value: UpdateBucket =
        serde_json::from_value(json!({"account_email": "a@acme.example"})).unwrap();
    assert_eq!(value.account_email, Some(Some("a@acme.example".to_owned())));
}

#[tokio::test]
async fn a_null_account_email_clears_it_and_an_omitted_one_keeps_it() {
    let fx = Fx::with_pool().await;
    let svc = fx.pool_service();
    let bucket = svc
        .create_bucket(
            &fx.admin_cx(),
            CreateBucket {
                account_email: Some("alice@acme.example".into()),
                ..create(BucketProvider::Anthropic)
            },
        )
        .await
        .unwrap();
    let kept = svc
        .update_bucket(
            &fx.admin_cx(),
            bucket.id,
            serde_json::from_value(json!({"slots": 3})).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(kept.account_email.as_deref(), Some("alice@acme.example"));
    let cleared = svc
        .update_bucket(
            &fx.admin_cx(),
            bucket.id,
            serde_json::from_value(json!({"account_email": null})).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(cleared.account_email, None);
}
