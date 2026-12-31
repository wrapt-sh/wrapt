//! Personal access tokens (plan D9). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sha2::{Digest, Sha256};
use sqlx::query_scalar;
use support::{
    Fixture, HoldSink, MAYA, TOM, ZOE, admin_cx, advance, authenticate, base_config, bearer,
    big_db, build, cx_with, fixture, member_cx, seeds, with_sink,
};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{
    DataClass, MODULES, PrincipalKind, Role, SYSTEM_USER_ID, Scope, ScopeLevel,
};
use wrapt_core::{Clock, ErrorCode, HasErrorCode};
use wrapt_identity::{
    Authentication, CreatePat, GrantTarget, IdentityEvent, UserStatus, agent_token_is_well_formed,
    generate_agent_token, generate_pat, pat_is_well_formed,
};

const DAY: i64 = 86_400;

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn new_pat(name: &str) -> CreatePat {
    CreatePat {
        name: name.to_owned(),
        scopes: None,
        expires_in_days: None,
    }
}

fn scope(s: &str) -> Scope {
    s.parse().unwrap()
}

const B62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

#[test]
fn token_format_has_a_body_and_a_checksum() {
    let t = generate_pat();
    assert_eq!(t.len(), "hrn_pat_".len() + 43 + 1 + 6, "{t}");
    let rest = t.strip_prefix("hrn_pat_").unwrap();
    let (body, sum) = rest.split_once('_').unwrap();
    assert_eq!(body.len(), 43);
    assert_eq!(sum.len(), 6);
    assert!(body.bytes().chain(sum.bytes()).all(|c| B62.contains(&c)));
    // The checksum is the CRC-32 of the part before the last underscore, in base62.
    let crc = crc32fast::hash(format!("hrn_pat_{body}").as_bytes());
    let mut expected = [b'0'; 6];
    let mut n = u64::from(crc);
    for slot in expected.iter_mut().rev() {
        *slot = B62[usize::try_from(n % 62).unwrap()];
        n /= 62;
    }
    assert_eq!(sum.as_bytes(), expected);
    assert!(pat_is_well_formed(&t));
    assert_ne!(t, generate_pat());
}

#[test]
fn malformed_tokens_and_wrong_checksums_are_not_well_formed() {
    let good = generate_pat();
    assert!(pat_is_well_formed(&good));
    let mut flipped = good.clone().into_bytes();
    let last = flipped.len() - 1;
    flipped[last] = if flipped[last] == b'0' { b'1' } else { b'0' };
    let mut flipped_body = good.clone().into_bytes();
    flipped_body[10] = if flipped_body[10] == b'0' { b'1' } else { b'0' };
    for bad in [
        String::new(),
        "hrn_pat_".to_owned(),
        good[..good.len() - 1].to_owned(),
        format!("{good}0"),
        good.replacen("hrn_pat_", "hrn_PAT_", 1),
        good.replacen("hrn_pat_", "hrn_sat_", 1),
        good.replace('_', "-"),
        good.replacen(&good[8..9], "!", 1),
        String::from_utf8(flipped).unwrap(),
        String::from_utf8(flipped_body).unwrap(),
        format!(" {good}"),
        format!("{good} "),
    ] {
        assert!(!pat_is_well_formed(&bad), "{bad:?}");
    }
}

#[test]
fn agent_token_format_is_the_pat_format_with_another_prefix() {
    let t = generate_agent_token();
    assert_eq!(t.len(), "hrn_agt_".len() + 43 + 1 + 6, "{t}");
    let rest = t.strip_prefix("hrn_agt_").unwrap();
    let (body, sum) = rest.split_once('_').unwrap();
    assert_eq!((body.len(), sum.len()), (43, 6));
    assert!(body.bytes().chain(sum.bytes()).all(|c| B62.contains(&c)));
    // The checksum is the CRC-32 of everything before the last underscore, in base62.
    let crc = crc32fast::hash(format!("hrn_agt_{body}").as_bytes());
    let mut expected = [b'0'; 6];
    let mut n = u64::from(crc);
    for slot in expected.iter_mut().rev() {
        *slot = B62[usize::try_from(n % 62).unwrap()];
        n /= 62;
    }
    assert_eq!(sum.as_bytes(), expected);
    assert!(agent_token_is_well_formed(&t));
    assert_ne!(t, generate_agent_token());
}

#[test]
fn a_pat_is_not_a_well_formed_agent_token_and_the_other_way_round() {
    let pat = generate_pat();
    let agent = generate_agent_token();
    assert!(pat_is_well_formed(&pat) && agent_token_is_well_formed(&agent));
    assert!(!agent_token_is_well_formed(&pat));
    assert!(!pat_is_well_formed(&agent));
    // Swapping the prefix alone breaks the checksum, so a retagged token is refused too.
    assert!(!agent_token_is_well_formed(
        &pat.replacen("hrn_pat_", "hrn_agt_", 1)
    ));
    assert!(!pat_is_well_formed(
        &agent.replacen("hrn_agt_", "hrn_pat_", 1)
    ));
}

#[test]
fn malformed_agent_tokens_are_not_well_formed() {
    let good = generate_agent_token();
    let mut flipped = good.clone().into_bytes();
    let last = flipped.len() - 1;
    flipped[last] = if flipped[last] == b'0' { b'1' } else { b'0' };
    let mut flipped_body = good.clone().into_bytes();
    flipped_body[10] = if flipped_body[10] == b'0' { b'1' } else { b'0' };
    for bad in [
        String::new(),
        "hrn_agt_".to_owned(),
        good[..good.len() - 1].to_owned(),
        format!("{good}0"),
        good.replacen("hrn_agt_", "hrn_AGT_", 1),
        good.replacen("hrn_agt_", "hrn_sat_", 1),
        good.replace('_', "-"),
        String::from_utf8(flipped).unwrap(),
        String::from_utf8(flipped_body).unwrap(),
        format!(" {good}"),
        format!("{good} "),
    ] {
        assert!(!agent_token_is_well_formed(&bad), "{bad:?}");
    }
}

/// A server without a module offers no scope of it, to a token that names no scopes. A scope that
/// is asked for by name is still accepted: it opens nothing.
#[tokio::test]
async fn the_default_scopes_leave_out_a_module_this_server_does_not_have() {
    let f = seeded().await;
    let absent = vec!["tasks".to_owned(), "crm".to_owned()];
    assert!(f.identity.set_absent_modules(absent));
    let created = f
        .identity
        .tokens()
        .create(&member_cx(&f, TOM), new_pat("laptop"))
        .await
        .unwrap();
    let got: Vec<String> = created.scopes.iter().map(ToString::to_string).collect();
    assert!(got.contains(&"threads:write".to_owned()), "{got:?}");
    assert!(
        !got.iter()
            .any(|s| s.starts_with("tasks:") || s.starts_with("crm:")),
        "{got:?}"
    );
}

#[tokio::test]
async fn create_stores_only_the_hash_with_default_scopes_and_expiry() {
    let f = seeded().await;
    let cx = member_cx(&f, TOM);
    let created = f
        .identity
        .tokens()
        .create(&cx, new_pat("  laptop  "))
        .await
        .unwrap();
    assert!(pat_is_well_formed(&created.token));
    assert_eq!(created.name, "laptop");
    let want: Vec<String> = {
        let mut v: Vec<String> = MODULES
            .iter()
            .filter(|m| **m != "sandbox" && **m != "directory")
            .flat_map(|m| [format!("{m}:read"), format!("{m}:write")])
            .collect();
        v.sort();
        v
    };
    let mut got: Vec<String> = created.scopes.iter().map(ToString::to_string).collect();
    got.sort();
    assert_eq!(got, want);
    assert!(
        !got.iter()
            .any(|s| s.ends_with(":admin") || s.starts_with("dc:"))
    );
    assert_eq!(
        created.expires_at.as_jiff(),
        f.clock.now().as_jiff() + jiff::SignedDuration::from_secs(90 * DAY)
    );
    // The debug form hides the token.
    assert!(!format!("{created:?}").contains(&created.token));

    let stored: Vec<u8> = query_scalar("SELECT token_hash FROM identity.pat WHERE id = $1")
        .bind(created.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, Sha256::digest(created.token.as_bytes()).to_vec());
    let everything: String =
        query_scalar("SELECT to_jsonb(p)::text FROM identity.pat p WHERE id = $1")
            .bind(created.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(!everything.contains(&created.token));
    assert!(!everything.contains(&created.token["hrn_pat_".len()..]));
    assert_eq!(
        f.sink.take(),
        vec![IdentityEvent::PatCreated {
            user_id: TOM,
            token_id: created.id
        }]
    );
}

#[tokio::test]
async fn create_validates_name_scopes_and_expiry() {
    let f = seeded().await;
    let cx = member_cx(&f, TOM);
    let t = f.identity.tokens();
    for name in ["", "   ", &"n".repeat(101)] {
        let e = t.create(&cx, new_pat(name)).await.unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::ValidationFailed, "{name:?}");
    }
    t.create(&cx, new_pat(&"n".repeat(100))).await.unwrap();
    let e = t
        .create(
            &cx,
            CreatePat {
                expires_in_days: Some(366),
                ..new_pat("a")
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    let e = t
        .create(
            &cx,
            CreatePat {
                expires_in_days: Some(0),
                ..new_pat("a")
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    let ok = t
        .create(
            &cx,
            CreatePat {
                expires_in_days: Some(365),
                ..new_pat("a")
            },
        )
        .await
        .unwrap();
    assert_eq!(
        ok.expires_at.as_jiff(),
        f.clock.now().as_jiff() + jiff::SignedDuration::from_secs(365 * DAY)
    );
    let e = t
        .create(
            &cx,
            CreatePat {
                scopes: Some(vec![]),
                ..new_pat("a")
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    // A scope the role could never use is fine: scopes only narrow.
    let wide = t
        .create(
            &cx,
            CreatePat {
                scopes: Some(vec![
                    scope("harness:admin"),
                    scope("tasks:read"),
                    scope("tasks:read"),
                ]),
                ..new_pat("wide")
            },
        )
        .await
        .unwrap();
    assert_eq!(wide.scopes.len(), 2);
}

#[tokio::test]
async fn create_and_revoke_need_a_recent_session_sign_in() {
    let f = seeded().await;
    let t = f.identity.tokens();
    let stale = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(16 * 60));
    let none = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, None);
    for cx in [&stale, &none] {
        let e = t.create(cx, new_pat("a")).await.unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::StepUpRequired);
    }
    // A PAT-authenticated principal can never create one, however recent its time.
    let pat = cx_with(&f, TOM, Role::Member, PrincipalKind::Pat, Some(1));
    let e = t.create(&pat, new_pat("a")).await.unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::StepUpRequired);
    let made = t.create(&member_cx(&f, TOM), new_pat("a")).await.unwrap();
    for cx in [&stale, &none, &pat] {
        let e = t.revoke_mine(cx, made.id).await.unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::StepUpRequired);
    }
    // Nothing changed.
    assert!(
        authenticate(&f.identity, &bearer(&made.token))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn listing_shows_metadata_without_hashes_or_tokens() {
    let f = seeded().await;
    let t = f.identity.tokens();
    let a = t.create(&member_cx(&f, TOM), new_pat("one")).await.unwrap();
    let b = t.create(&member_cx(&f, TOM), new_pat("two")).await.unwrap();
    t.create(&member_cx(&f, ZOE), new_pat("zoe")).await.unwrap();
    t.revoke_mine(&member_cx(&f, TOM), b.id).await.unwrap();
    let list = t.list_mine(&member_cx(&f, TOM)).await.unwrap();
    assert_eq!(list.iter().map(|p| p.id).collect::<Vec<_>>(), vec![a.id]);
    assert_eq!(list[0].name, "one");
    assert_eq!(list[0].expires_at, a.expires_at);
    assert!(list[0].last_used_at.is_none());
    let json = serde_json::to_string(&list).unwrap();
    assert!(!json.contains(&a.token) && !json.contains("hash") && !json.contains("hrn_pat_"));
    let _ = MAYA;
}

#[tokio::test]
async fn another_users_token_is_not_found_and_revoking_is_idempotent() {
    let f = seeded().await;
    let t = f.identity.tokens();
    let mine = t.create(&member_cx(&f, TOM), new_pat("a")).await.unwrap();
    let e = t
        .revoke_mine(&member_cx(&f, ZOE), mine.id)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::NotFound);
    let e = t
        .revoke_mine(&member_cx(&f, ZOE), Uuid::now_v7())
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::NotFound);
    assert!(
        authenticate(&f.identity, &bearer(&mine.token))
            .await
            .is_ok()
    );
    f.sink.take();
    t.revoke_mine(&member_cx(&f, TOM), mine.id).await.unwrap();
    assert_eq!(
        f.sink.take(),
        vec![IdentityEvent::PatRevoked {
            user_id: TOM,
            token_id: mine.id,
            reason: "revoked".to_owned()
        }]
    );
    t.revoke_mine(&member_cx(&f, TOM), mine.id).await.unwrap();
    assert!(
        f.sink.take().is_empty(),
        "the second revoke records nothing"
    );
    // Revoking evicts at once: no waiting for the cache.
    let e = authenticate(&f.identity, &bearer(&mine.token))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Unauthenticated);
}

#[tokio::test]
async fn a_pat_resolves_to_a_pat_principal_with_the_token_scopes() {
    let f = seeded().await;
    let made = f
        .identity
        .tokens()
        .create(
            &member_cx(&f, TOM),
            CreatePat {
                scopes: Some(vec![scope("tasks:read"), scope("notes:write")]),
                ..new_pat("narrow")
            },
        )
        .await
        .unwrap();
    let auth = authenticate(&f.identity, &bearer(&made.token))
        .await
        .unwrap();
    let Authentication::Pat {
        principal,
        token_id,
    } = auth
    else {
        panic!("expected a PAT");
    };
    assert_eq!(token_id, made.id);
    assert_eq!(principal.kind, PrincipalKind::Pat);
    assert_eq!(principal.user_id, TOM);
    assert_eq!(principal.role, Role::Member);
    assert!(principal.auth_time.is_none());
    let scopes = principal.scopes.as_ref().unwrap();
    assert_eq!(scopes.len(), 2);
    assert!(scopes.grants_module("tasks".parse().unwrap(), ScopeLevel::Read));
    assert!(!scopes.grants_module("tasks".parse().unwrap(), ScopeLevel::Write));
}

#[tokio::test]
async fn data_classes_are_held_classes_narrowed_by_dc_scopes() {
    let f = seeded().await;
    let admin = admin_cx(&f, MAYA, 60);
    for class in [DataClass::Revenue, DataClass::CrmPii] {
        f.identity
            .grant_data_class(&admin, GrantTarget::User(TOM), class, "analysis", None)
            .await
            .unwrap();
    }
    let t = f.identity.tokens();
    let mk = |scopes: &[&str]| CreatePat {
        scopes: Some(scopes.iter().map(|s| scope(s)).collect()),
        ..new_pat("x")
    };
    let none = t
        .create(&member_cx(&f, TOM), mk(&["tasks:read"]))
        .await
        .unwrap();
    // `dc:revenue` is held; `dc:secrets` is not and must not be added; `dc:crm.pii` is left out.
    let some = t
        .create(
            &member_cx(&f, TOM),
            mk(&["tasks:read", "dc:revenue", "dc:secrets"]),
        )
        .await
        .unwrap();
    let class_names = |token: &str| {
        let token = token.to_owned();
        let f = &f;
        async move {
            let Authentication::Pat { principal, .. } =
                authenticate(&f.identity, &bearer(&token)).await.unwrap()
            else {
                panic!("expected a PAT")
            };
            principal.data_classes.wire_names()
        }
    };
    assert!(class_names(&none.token).await.is_empty());
    assert_eq!(class_names(&some.token).await, vec!["revenue"]);
}

#[tokio::test]
async fn expired_and_revoked_tokens_fail() {
    let f = seeded().await;
    let t = f.identity.tokens();
    let short = t
        .create(
            &member_cx(&f, TOM),
            CreatePat {
                expires_in_days: Some(1),
                ..new_pat("short")
            },
        )
        .await
        .unwrap();
    advance(&f, DAY - 1);
    assert!(
        authenticate(&f.identity, &bearer(&short.token))
            .await
            .is_ok()
    );
    advance(&f, 1);
    let e = authenticate(&f.identity, &bearer(&short.token))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Unauthenticated);

    // A revoked row fails even when the cache is cold.
    let b = t.create(&member_cx(&f, TOM), new_pat("b")).await.unwrap();
    sqlx::query("UPDATE identity.pat SET revoked_at = now() WHERE id = $1")
        .bind(b.id)
        .execute(f.test.admin())
        .await
        .unwrap();
    let e = authenticate(&f.identity, &bearer(&b.token))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Unauthenticated);

    // An unknown but well-formed token.
    let e = authenticate(&f.identity, &bearer(&generate_pat()))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Unauthenticated);
}

#[tokio::test]
async fn a_token_of_an_inactive_user_fails() {
    let f = seeded().await;
    let made = f
        .identity
        .tokens()
        .create(&member_cx(&f, TOM), new_pat("a"))
        .await
        .unwrap();
    assert!(
        authenticate(&f.identity, &bearer(&made.token))
            .await
            .is_ok()
    );
    f.identity
        .set_status(&admin_cx(&f, MAYA, 60), TOM, UserStatus::Deactivated)
        .await
        .unwrap();
    let e = authenticate(&f.identity, &bearer(&made.token))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Unauthenticated);
    let _ = SYSTEM_USER_ID;
    let _ = UserId::new();
}

#[tokio::test]
async fn last_used_is_written_at_most_once_a_minute() {
    let f = seeded().await;
    let made = f
        .identity
        .tokens()
        .create(&member_cx(&f, TOM), new_pat("a"))
        .await
        .unwrap();
    let used = || async {
        query_scalar::<_, Option<wrapt_core::time::Timestamp>>(
            "SELECT last_used_at FROM identity.pat WHERE id = $1",
        )
        .bind(made.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
    };
    assert!(used().await.is_none());
    let mut headers = bearer(&made.token);
    headers.insert("x-unused", http::HeaderValue::from_static("1"));
    let ip: std::net::IpAddr = "198.51.100.7".parse().unwrap();
    let request = |h| wrapt_identity::CredentialRequest {
        headers: h,
        listener: wrapt_identity::Listener::Public,
        peer_ip: Some(ip),
    };
    f.identity.authenticate(&request(&headers)).await.unwrap();
    let t0 = f.clock.now();
    assert_eq!(used().await, Some(t0));
    let host: Option<String> =
        query_scalar("SELECT host(last_used_ip) FROM identity.pat WHERE id = $1")
            .bind(made.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(host.as_deref(), Some("198.51.100.7"));
    advance(&f, 31);
    f.identity.authenticate(&request(&headers)).await.unwrap();
    assert_eq!(used().await, Some(t0), "31 s: not written");
    advance(&f, 30);
    f.identity.authenticate(&request(&headers)).await.unwrap();
    assert_eq!(used().await, Some(f.clock.now()), "61 s: written");
}

#[tokio::test]
async fn a_malformed_token_never_reaches_the_database() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = big_db(&test, 2);
    let pool = db.pool().clone();
    let f = build(test, db, base_config(), vec![]);
    f.identity.seed_users(&seeds()).await.unwrap();
    let made = f
        .identity
        .tokens()
        .create(&member_cx(&f, TOM), new_pat("a"))
        .await
        .unwrap();
    pool.close().await;
    // A well-formed token needs the database, which is gone: a database failure, not a 401.
    let e = authenticate(&f.identity, &bearer(&generate_pat()))
        .await
        .unwrap_err();
    assert_ne!(e.error_code(), ErrorCode::Unauthenticated, "{e}");
    let mut bad = made.token.clone().into_bytes();
    let last = bad.len() - 1;
    bad[last] = if bad[last] == b'0' { b'1' } else { b'0' };
    for token in [
        String::from_utf8(bad).unwrap(),
        "hrn_pat_short".to_owned(),
        "hrn_pat_".to_owned(),
        "garbage".to_owned(),
        "hrn_sat_0123456789".to_owned(),
        "hrn_agt_0123456789".to_owned(),
    ] {
        let e = authenticate(&f.identity, &bearer(&token))
            .await
            .unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::Unauthenticated, "{token}");
    }
}

async fn tom_pats(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.pat WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_token_created_while_the_user_is_being_suspended_does_not_survive() {
    // Suspension holds its transaction open; a creation that started meanwhile must wait, then
    // fail, so no token exists to come back when the user is reactivated.
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = big_db(&test, 8);
    let f = build(test, db.clone(), base_config(), vec![]);
    f.identity.seed_users(&seeds()).await.unwrap();
    let hold = HoldSink::new();
    let suspender = with_sink(&f, &db, hold.clone());
    let a = {
        let cx = admin_cx(&f, MAYA, 0);
        tokio::spawn(async move { suspender.set_status(&cx, TOM, UserStatus::Suspended).await })
    };
    hold.wait_entered().await;
    let b = {
        let identity = f.identity.clone();
        let cx = member_cx(&f, TOM);
        tokio::spawn(async move { identity.tokens().create(&cx, new_pat("late")).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(!b.is_finished(), "the creation waits for the suspension");
    hold.release();
    a.await.unwrap().unwrap();
    let e = b.await.unwrap().unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Unauthenticated);
    assert_eq!(tom_pats(&f).await, 0);
    f.identity
        .set_status(&admin_cx(&f, MAYA, 0), TOM, UserStatus::Active)
        .await
        .unwrap();
    assert_eq!(tom_pats(&f).await, 0);
}

#[tokio::test]
async fn a_token_created_just_before_a_suspension_is_revoked_by_it() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = big_db(&test, 8);
    let f = build(test, db.clone(), base_config(), vec![]);
    f.identity.seed_users(&seeds()).await.unwrap();
    let hold = HoldSink::new();
    let creator = with_sink(&f, &db, hold.clone());
    let b = {
        let cx = member_cx(&f, TOM);
        tokio::spawn(async move { creator.tokens().create(&cx, new_pat("early")).await })
    };
    hold.wait_entered().await;
    let a = {
        let identity = f.identity.clone();
        let cx = admin_cx(&f, MAYA, 0);
        tokio::spawn(async move { identity.set_status(&cx, TOM, UserStatus::Suspended).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(!a.is_finished(), "the suspension waits for the creation");
    hold.release();
    let made = b.await.unwrap().unwrap();
    a.await.unwrap().unwrap();
    f.identity
        .set_status(&admin_cx(&f, MAYA, 0), TOM, UserStatus::Active)
        .await
        .unwrap();
    assert!(
        authenticate(&f.identity, &bearer(&made.token))
            .await
            .is_err(),
        "a token made around the suspension does not authenticate after reactivation"
    );
}

#[tokio::test]
async fn creating_a_token_for_an_inactive_or_system_user_is_refused() {
    let f = seeded().await;
    f.identity
        .set_status(&admin_cx(&f, MAYA, 0), TOM, UserStatus::Deactivated)
        .await
        .unwrap();
    let e = f
        .identity
        .tokens()
        .create(&member_cx(&f, TOM), new_pat("x"))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Unauthenticated);
    let e = f
        .identity
        .tokens()
        .create(&member_cx(&f, SYSTEM_USER_ID), new_pat("x"))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Unauthenticated);
}

#[tokio::test]
async fn pat_presets_never_include_the_sandbox_module() {
    let f = seeded().await;
    let created = f
        .identity
        .tokens()
        .create(&member_cx(&f, TOM), new_pat("preset"))
        .await
        .unwrap();
    assert!(
        created
            .scopes
            .iter()
            .all(|s| !s.to_string().starts_with("sandbox:"))
    );
}

#[tokio::test]
async fn pat_creation_refuses_any_sandbox_scope() {
    let f = seeded().await;
    for s in ["sandbox:read", "sandbox:write", "sandbox:admin"] {
        let mut req = new_pat("x");
        req.scopes = Some(vec![scope("tasks:read"), scope(s)]);
        let e = f
            .identity
            .tokens()
            .create(&member_cx(&f, TOM), req)
            .await
            .unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::ValidationFailed, "{s}: {e}");
        assert!(e.to_string().contains("sandbox"), "{e}");
    }
}

#[tokio::test]
async fn pat_creation_refuses_any_directory_scope() {
    let f = seeded().await;
    for s in ["directory:read", "directory:write", "directory:admin"] {
        let mut req = new_pat("x");
        req.scopes = Some(vec![scope("tasks:read"), scope(s)]);
        let e = f
            .identity
            .tokens()
            .create(&member_cx(&f, TOM), req)
            .await
            .unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::ValidationFailed, "{s}: {e}");
        assert!(e.to_string().contains("directory"), "{e}");
    }
    let n: i64 = query_scalar("SELECT count(*) FROM identity.pat")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}
