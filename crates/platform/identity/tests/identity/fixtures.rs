//! The fixture loader (plan real-sign-in-tests, task 1): people and a working password, loaded
//! only in the development and test environments.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use http::StatusCode;
use support::password::{password_config, sign_in_json};
use support::web::send;
use support::{Fixture, RecordingSink, https_config};
use wrapt_core::principal::Role;
use wrapt_core::time::Clock;
use wrapt_identity::password::{PasswordAttempt, SessionRequest, SignInFailure};
use wrapt_identity::{
    FIXTURE_PEOPLE, Identity, IdentityDeps, IdentityError, PasswordConfig, RuntimeEnv,
};
use wrapt_testkit::{TestDb, manual_clock};

fn identity_in(test: &TestDb, env_name: &str) -> Identity {
    let clock: Arc<dyn Clock> = manual_clock();
    let mut config = https_config();
    config.password = PasswordConfig {
        enabled: true,
        ..PasswordConfig::default()
    };
    Identity::new(
        IdentityDeps {
            db: test.db().clone(),
            clock,
            sink: Arc::new(RecordingSink::default()),
            membership: vec![],
        },
        config,
        &RuntimeEnv {
            env_name: env_name.to_owned(),
            listen_addrs: vec!["127.0.0.1:8080".parse().unwrap()],
            in_container: false,
        },
    )
    .unwrap()
}

async fn fixture() -> Fixture {
    support::fixture_with(password_config(), vec![]).await
}

#[tokio::test]
async fn the_file_holds_maya_and_tom_with_usable_passwords() {
    assert_eq!(FIXTURE_PEOPLE.len(), 2);
    let maya = &FIXTURE_PEOPLE[0];
    assert_eq!(
        maya.id.as_uuid().to_string(),
        "0192f000-0000-7000-8000-00000000d001"
    );
    assert_eq!(maya.email, "maya@wrapt.example");
    assert_eq!(maya.handle, "@maya");
    assert_eq!(maya.display_name, "Maya Lind");
    assert_eq!(maya.role, Role::Admin);
    let tom = &FIXTURE_PEOPLE[1];
    assert_eq!(tom.role, Role::Member);
    assert_eq!(tom.email, "tom@wrapt.example");
    for p in FIXTURE_PEOPLE.iter() {
        assert!(p.password.len() >= 12, "{}", p.email);
        assert!(p.email.ends_with(".example"));
    }
}

#[tokio::test]
async fn loading_creates_the_people_and_their_password_signs_in_for_real() {
    let f = fixture().await;
    f.identity
        .load_fixture_people(&FIXTURE_PEOPLE)
        .await
        .unwrap();
    for p in FIXTURE_PEOPLE.iter() {
        let attempt = PasswordAttempt {
            email: &p.email,
            password: &p.password,
            ip: None,
        };
        let (_session, user) = f
            .identity
            .passwords()
            .sign_in(&attempt, &SessionRequest::default())
            .await
            .unwrap();
        assert_eq!(user, p.id);
    }
    let wrong = PasswordAttempt {
        email: &FIXTURE_PEOPLE[0].email,
        password: "not-the-fixture-password-1",
        ip: None,
    };
    let refused = f
        .identity
        .passwords()
        .sign_in(&wrong, &SessionRequest::default())
        .await;
    assert!(matches!(refused, Err(SignInFailure::Failed)));
}

#[tokio::test]
async fn the_http_password_route_accepts_a_fixture_password() {
    let f = fixture().await;
    f.identity
        .load_fixture_people(&FIXTURE_PEOPLE)
        .await
        .unwrap();
    let router = f.identity.router();
    let maya = &FIXTURE_PEOPLE[0];
    let r = send(&router, sign_in_json(&maya.email, &maya.password, 9)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.set_cookie("wrapt_session").is_some());
}

#[tokio::test]
async fn loading_twice_is_idempotent_and_marks_setup_complete() {
    let f = fixture().await;
    let state = f.identity.load_fixture_people(&FIXTURE_PEOPLE).await;
    state.unwrap();
    f.identity
        .load_fixture_people(&FIXTURE_PEOPLE)
        .await
        .unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 2);
    let creds: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.credential")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(creds, 2);
    let complete: bool =
        sqlx::query_scalar("SELECT setup_completed_at IS NOT NULL FROM identity.instance")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(complete);
    // The password still works after the second load.
    let attempt = PasswordAttempt {
        email: &FIXTURE_PEOPLE[1].email,
        password: &FIXTURE_PEOPLE[1].password,
        ip: None,
    };
    f.identity
        .passwords()
        .sign_in(&attempt, &SessionRequest::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn fixture_loader_refuses_non_test_environment() {
    let test = TestDb::new().await.unwrap();
    for name in ["production", "selfhost", "staging", "Development", ""] {
        let identity = identity_in(&test, name);
        let refused = identity.load_fixture_people(&FIXTURE_PEOPLE).await;
        assert!(
            matches!(refused, Err(IdentityError::FixturesRefused)),
            "{name}: {refused:?}"
        );
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0, "a refusal writes nothing");
    for name in ["development", "test"] {
        let test = TestDb::new().await.unwrap();
        identity_in(&test, name)
            .load_fixture_people(&FIXTURE_PEOPLE)
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}
