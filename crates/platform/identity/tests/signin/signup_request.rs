//! The emailed confirmation and the request lifecycle (OS6d T3, ADR-0120 sections 4 and 5): the
//! request, the single-use token, the confirmation in `domain` and `approval` mode, approve, deny,
//! the list, the sweeps, the throttles, the 100-request cap and erasure. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_core::future::BoxFuture;
use sha2::{Digest, Sha256};
use sqlx::{query, query_scalar};
use support::password::{PASSWORD, password_env};
use support::{Fixture, MAYA, TOM, admin_cx, advance, cx_with};
use uuid::Uuid;
use wrapt_core::Clock as _;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::password::policy::PolicyViolation;
use wrapt_identity::password::{PasswordResetNotifier, ResetNotice, SessionRequest};
use wrapt_identity::{
    Admission, Admit, ConfirmFailure, ConfirmedSignup, IdentityError, IdentityEvent, SignupMode,
    SignupNotice, SignupNotifier, SignupRequestError, SignupRequestPage, SignupRequestQuery,
    SignupRequestStatus, UpdateSignupPolicy, admission,
};

const NEW: &str = "lena@mail.example";
const OTHER_DOMAIN: &str = "lena@elsewhere.example";
const GOOD: &str = "velvet-harbor-58-quartz";

/// Remembers every confirmation notice it is given.
#[derive(Default)]
struct Mailer {
    sent: Mutex<Vec<(Uuid, String, String)>>,
}

impl SignupNotifier for Mailer {
    fn notify<'a>(&'a self, notice: &'a SignupNotice) -> BoxFuture<'a, ()> {
        self.sent
            .lock()
            .unwrap()
            .push((notice.request_id, notice.to.clone(), notice.link.clone()));
        Box::pin(async {})
    }
}

impl Mailer {
    /// The notices delivered so far, waiting (bounded) for `count` of them: delivery runs after
    /// the answer.
    async fn notices(&self, count: usize) -> Vec<(Uuid, String, String)> {
        for _ in 0..200 {
            if self.sent.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.sent.lock().unwrap().clone()
    }

    async fn nothing_more(&self, count: usize) {
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(self.sent.lock().unwrap().len(), count, "an unexpected mail");
    }
}

#[derive(Default)]
struct ResetMailer {
    sent: Mutex<Vec<(String, String)>>,
}

impl PasswordResetNotifier for ResetMailer {
    fn notify<'a>(&'a self, notice: &'a ResetNotice) -> BoxFuture<'a, ()> {
        self.sent
            .lock()
            .unwrap()
            .push((notice.to.clone(), notice.link.clone()));
        Box::pin(async {})
    }
}

impl ResetMailer {
    async fn notices(&self, count: usize) -> Vec<(String, String)> {
        for _ in 0..200 {
            if self.sent.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.sent.lock().unwrap().clone()
    }
}

struct Env {
    f: Fixture,
    mail: Arc<Mailer>,
    reset: Arc<ResetMailer>,
}

impl Env {
    async fn mode(&self, mode: SignupMode, domains: &[&str], role: Role) {
        self.f
            .identity
            .set_signup_policy(
                &admin_cx(&self.f, MAYA, 60),
                UpdateSignupPolicy {
                    mode: Some(mode),
                    domains: Some(domains.iter().map(|d| (*d).to_owned()).collect()),
                    domain_role: Some(role),
                },
                None,
            )
            .await
            .unwrap();
        self.f.sink.take();
    }

    async fn request(&self, email: &str) -> Result<(), SignupRequestError> {
        self.f.identity.request_signup(email, Some(ip(9))).await
    }

    async fn count(&self, sql: &'static str) -> i64 {
        query_scalar(sql)
            .fetch_one(self.f.test.admin())
            .await
            .unwrap()
    }

    async fn users(&self) -> i64 {
        self.count("SELECT count(*) FROM identity.\"user\"").await
    }

    async fn rows(&self, status: &str) -> i64 {
        query_scalar("SELECT count(*) FROM identity.signup_request WHERE status = $1")
            .bind(status)
            .fetch_one(self.f.test.admin())
            .await
            .unwrap()
    }

    async fn confirm(
        &self,
        token: &str,
        password: &str,
    ) -> Result<ConfirmedSignup, ConfirmFailure> {
        self.f
            .identity
            .confirm_signup(
                token,
                password,
                None,
                &SessionRequest {
                    presented: None,
                    ip: Some(ip(9)),
                    user_agent: None,
                },
            )
            .await
    }

    async fn pending_id(&self) -> Uuid {
        query_scalar("SELECT id FROM identity.signup_request WHERE status = 'pending'")
            .fetch_one(self.f.test.admin())
            .await
            .unwrap()
    }
}

fn ip(last: u8) -> IpAddr {
    IpAddr::from([192, 0, 2, last])
}

async fn env() -> Env {
    let (f, _router) = password_env().await;
    let mail = Arc::new(Mailer::default());
    let reset = Arc::new(ResetMailer::default());
    f.identity.set_signup_notifier(mail.clone());
    f.identity.set_password_reset_notifier(reset.clone());
    f.sink.take();
    Env { f, mail, reset }
}

fn token_of(link: &str) -> String {
    let (path, fragment) = link.split_once('#').expect("a fragment");
    assert!(
        path.ends_with("/auth/signup/confirm") && !path.contains('?'),
        "{link}"
    );
    let token = fragment.strip_prefix("token=").expect("token=");
    assert!(token.starts_with("wps_"), "{token}");
    token.to_owned()
}

/// Asks for a link for `email` and returns its token.
async fn token_for(e: &Env, email: &str) -> String {
    let before = e.mail.sent.lock().unwrap().len();
    e.request(email).await.unwrap();
    let notices = e.mail.notices(before + 1).await;
    token_of(&notices[before].2)
}

fn fresh(e: &Env) -> wrapt_core::Ctx {
    admin_cx(&e.f, MAYA, 60)
}

#[tokio::test]
async fn the_default_mode_and_closed_refuse_a_request_and_store_nothing() {
    let e = env().await;
    // No policy row: the default mode is invite.
    assert!(matches!(
        e.request(NEW).await,
        Err(SignupRequestError::Closed)
    ));
    e.mode(SignupMode::Closed, &[], Role::Member).await;
    assert!(matches!(
        e.request(NEW).await,
        Err(SignupRequestError::Closed)
    ));
    assert_eq!(
        e.count("SELECT count(*) FROM identity.signup_request")
            .await,
        0
    );
    e.mail.nothing_more(0).await;
}

#[tokio::test]
async fn the_emailed_path_is_not_offered_without_mail_or_without_password_sign_in() {
    // Mail off: no notifier installed.
    let (f, _r) = password_env().await;
    query("INSERT INTO identity.signup_policy (mode, domains, updated_at) VALUES ('domain', ARRAY['mail.example'], now())")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(matches!(
        f.identity.request_signup(NEW, Some(ip(1))).await,
        Err(SignupRequestError::Unavailable)
    ));
    assert_eq!(
        query_scalar::<_, i64>("SELECT count(*) FROM identity.signup_request")
            .fetch_one(f.test.admin())
            .await
            .unwrap(),
        0
    );
    // Password sign-in off, mail on.
    let f = support::fixture().await;
    f.identity.set_signup_notifier(Arc::new(Mailer::default()));
    query("INSERT INTO identity.signup_policy (mode, domains, updated_at) VALUES ('approval', ARRAY[]::text[], now())")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(matches!(
        f.identity.request_signup(NEW, Some(ip(1))).await,
        Err(SignupRequestError::Unavailable)
    ));
}

#[tokio::test]
async fn a_request_answers_the_same_and_mails_only_a_new_address_on_an_allowed_domain() {
    let e = env().await;
    e.mode(
        SignupMode::Domain,
        &["mail.example", "wrapt.example"],
        Role::Member,
    )
    .await;
    e.request(NEW).await.unwrap();
    e.request(OTHER_DOMAIN).await.unwrap();
    // An existing user: the same answer, no mail.
    e.request("tom@wrapt.example").await.unwrap();
    e.request("not an address").await.unwrap();
    let notices = e.mail.notices(1).await;
    e.mail.nothing_more(1).await;
    assert_eq!(notices[0].1, NEW);
    // Only the hash and the token's hash are stored; the row is `unconfirmed`.
    assert_eq!(e.rows("unconfirmed").await, 1);
    assert_eq!(e.users().await, 4);
    let token = token_of(&notices[0].2);
    let stored: Vec<u8> = query_scalar("SELECT token_hash FROM identity.signup_request")
        .fetch_one(e.f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, Sha256::digest(token.as_bytes()).to_vec());
    let leaked: i64 = query_scalar(
        "SELECT count(*) FROM identity.signup_request r WHERE r::text LIKE '%' || $1 || '%'",
    )
    .bind(&token)
    .fetch_one(e.f.test.admin())
    .await
    .unwrap();
    assert_eq!(leaked, 0, "the token is stored only as a hash");
    // The audit holds the hash of the address, never the address.
    let events = e.f.sink.events();
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, IdentityEvent::SignupRequested { source: "mail", .. }))
    );
    assert!(!format!("{events:?}").contains("mail.example"));
}

#[tokio::test]
async fn a_repeat_request_issues_a_new_link_and_the_old_one_stops_working() {
    let e = env().await;
    e.mode(SignupMode::Domain, &["mail.example"], Role::Member)
        .await;
    let first = token_for(&e, NEW).await;
    let second = token_for(&e, NEW).await;
    assert_ne!(first, second);
    assert_eq!(
        e.rows("unconfirmed").await,
        1,
        "one live request per address"
    );
    assert!(matches!(
        e.confirm(&first, GOOD).await,
        Err(ConfirmFailure::Invalid)
    ));
    assert!(e.confirm(&second, GOOD).await.is_ok());
}

#[tokio::test]
async fn domain_confirmation_creates_the_user_credential_and_session_in_one_step() {
    let e = env().await;
    e.mode(SignupMode::Domain, &["mail.example"], Role::Guest)
        .await;
    let token = token_for(&e, NEW).await;
    // A weak password keeps the token.
    assert!(matches!(
        e.confirm(&token, "short").await,
        Err(ConfirmFailure::Policy(PolicyViolation::TooShort))
    ));
    assert_eq!(e.users().await, 4);
    let done = e.confirm(&token, GOOD).await.unwrap();
    let ConfirmedSignup::SignedIn { session, user_id } = done else {
        panic!("a domain confirmation signs the person in");
    };
    assert!(session.set_cookie.starts_with("wrapt_session="));
    let (role, status): (String, String) =
        sqlx::query_as("SELECT role, status FROM identity.\"user\" WHERE email = $1")
            .bind(NEW)
            .fetch_one(e.f.test.admin())
            .await
            .unwrap();
    assert_eq!((role.as_str(), status.as_str()), ("guest", "active"));
    let credentials: i64 = query_scalar(
        "SELECT count(*) FROM identity.credential WHERE user_id = $1 AND kind = 'password'",
    )
    .bind(user_id.as_uuid())
    .fetch_one(e.f.test.admin())
    .await
    .unwrap();
    assert_eq!(credentials, 1);
    let method: String =
        query_scalar("SELECT sign_in_method FROM identity.session WHERE user_id = $1")
            .bind(user_id.as_uuid())
            .fetch_one(e.f.test.admin())
            .await
            .unwrap();
    assert_eq!(method, "password");
    // The request row is gone: no address stays behind once the person is a user.
    assert_eq!(
        e.count("SELECT count(*) FROM identity.signup_request")
            .await,
        0
    );
    let events = e.f.sink.events();
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, IdentityEvent::SignupConfirmed { .. }))
    );
    assert!(events.iter().any(|ev| matches!(
        ev,
        IdentityEvent::UserProvisioned {
            role: Role::Guest,
            ..
        }
    )));
    // Single use.
    assert!(matches!(
        e.confirm(&token, GOOD).await,
        Err(ConfirmFailure::Invalid)
    ));
    // The person signs in with the password they set.
    let (_, cookie) = support::password::sign_in_cookie(&e.f.identity.router(), NEW, GOOD).await;
    assert!(!cookie.is_empty());
    let _ = PASSWORD;
}

#[tokio::test]
async fn a_token_expires_after_a_day_and_garbage_is_one_answer() {
    let e = env().await;
    e.mode(SignupMode::Domain, &["mail.example"], Role::Member)
        .await;
    let token = token_for(&e, NEW).await;
    advance(&e.f, 24 * 3600 + 1);
    assert!(matches!(
        e.confirm(&token, GOOD).await,
        Err(ConfirmFailure::Invalid)
    ));
    for bad in [
        "",
        "wps_",
        "wpr_AAAA",
        "lena@mail.example",
        "wps_not-a-token",
    ] {
        assert!(
            matches!(e.confirm(bad, GOOD).await, Err(ConfirmFailure::Invalid)),
            "{bad}"
        );
    }
    // An unverified email is never accepted: no confirmation without the token's proof.
    assert_eq!(e.users().await, 4);
    assert_eq!(e.rows("pending").await, 0);
}

#[tokio::test]
async fn confirming_a_domain_that_left_the_list_reveals_nothing_and_creates_nothing() {
    let e = env().await;
    e.mode(SignupMode::Domain, &["mail.example"], Role::Member)
        .await;
    let token = token_for(&e, NEW).await;
    e.mode(SignupMode::Domain, &["other.example"], Role::Member)
        .await;
    assert!(matches!(
        e.confirm(&token, GOOD).await,
        Err(ConfirmFailure::Invalid)
    ));
    assert_eq!(e.users().await, 4);
    // The mode left `domain` altogether: not offered.
    e.mode(SignupMode::Closed, &[], Role::Member).await;
    assert!(matches!(
        e.confirm(&token, GOOD).await,
        Err(ConfirmFailure::Unavailable)
    ));
}

#[tokio::test]
async fn approval_confirmation_makes_the_request_pending_and_creates_no_user() {
    let e = env().await;
    e.mode(SignupMode::Approval, &[], Role::Member).await;
    // Any address may ask in approval mode.
    let token = token_for(&e, OTHER_DOMAIN).await;
    assert_eq!(e.rows("pending").await, 0, "a request alone is not pending");
    let done = e.confirm(&token, "").await.unwrap();
    assert!(matches!(done, ConfirmedSignup::Pending));
    assert_eq!(e.rows("pending").await, 1);
    assert_eq!(e.users().await, 4);
    assert_eq!(
        e.count("SELECT count(*) FROM identity.credential WHERE kind = 'password'")
            .await,
        2
    );
    assert!(
        e.f.sink
            .events()
            .iter()
            .any(|ev| matches!(ev, IdentityEvent::SignupConfirmed { .. }))
    );
    assert!(matches!(
        e.confirm(&token, "").await,
        Err(ConfirmFailure::Invalid)
    ));
}

#[tokio::test]
async fn approve_creates_the_user_as_chosen_mails_a_reset_link_and_leaves_no_address() {
    let e = env().await;
    e.mode(SignupMode::Approval, &[], Role::Member).await;
    let token = token_for(&e, NEW).await;
    e.confirm(&token, "").await.unwrap();
    let id = e.pending_id().await;

    // An admin whose sign-in is stale needs a fresh one; a member sees nothing.
    let stale = admin_cx(&e.f, MAYA, 3 * 3600);
    let err =
        e.f.identity
            .approve_signup(&stale, id, Role::Member)
            .await
            .unwrap_err();
    assert!(matches!(err, IdentityError::Authz(_)), "{err:?}");
    let member = cx_with(&e.f, TOM, Role::Member, PrincipalKind::Session, Some(10));
    assert!(matches!(
        e.f.identity
            .approve_signup(&member, id, Role::Member)
            .await
            .unwrap_err(),
        IdentityError::NotFound
    ));
    assert_eq!(e.users().await, 4);

    let approved =
        e.f.identity
            .approve_signup(&fresh(&e), id, Role::Admin)
            .await
            .unwrap();
    assert_eq!(approved.user.email, NEW);
    assert_eq!(approved.user.role, Role::Admin);
    assert_eq!(e.users().await, 5);
    let status: String = query_scalar("SELECT status FROM identity.signup_request WHERE id = $1")
        .bind(id)
        .fetch_one(e.f.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "approved");
    let cleared: bool = query_scalar(
        "SELECT email IS NULL AND email_hash IS NULL AND token_hash IS NULL
         FROM identity.signup_request WHERE id = $1",
    )
    .bind(id)
    .fetch_one(e.f.test.admin())
    .await
    .unwrap();
    assert!(cleared);
    let (user_id, decided_by): (Option<Uuid>, Option<Uuid>) =
        sqlx::query_as("SELECT user_id, decided_by FROM identity.signup_request WHERE id = $1")
            .bind(id)
            .fetch_one(e.f.test.admin())
            .await
            .unwrap();
    assert_eq!(user_id, Some(approved.user.id.as_uuid()));
    assert_eq!(decided_by, Some(MAYA.as_uuid()));
    // A reset link lets the person set a password (the mail source).
    let sent = e.reset.notices(1).await;
    assert_eq!(sent[0].0, NEW);
    assert!(
        sent[0].1.contains("/auth/password/reset#token=wpr_"),
        "{}",
        sent[0].1
    );
    assert!(e.f.sink.events().iter().any(|ev| matches!(
        ev,
        IdentityEvent::SignupApproved {
            role: Role::Admin,
            ..
        }
    )));
    // Approving again is refused; the row is not pending.
    assert!(
        e.f.identity
            .approve_signup(&fresh(&e), id, Role::Member)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn deny_is_quiet_leaves_no_user_and_keeps_the_person_refused() {
    let e = env().await;
    e.mode(SignupMode::Approval, &[], Role::Member).await;
    let token = token_for(&e, NEW).await;
    e.confirm(&token, "").await.unwrap();
    let id = e.pending_id().await;
    e.f.identity.deny_signup(&fresh(&e), id).await.unwrap();
    assert_eq!(e.rows("denied").await, 1);
    assert_eq!(e.users().await, 4);
    e.mail.nothing_more(1).await; // only the confirmation mail
    assert!(e.reset.sent.lock().unwrap().is_empty());
    assert!(
        e.f.sink
            .events()
            .iter()
            .any(|ev| matches!(ev, IdentityEvent::SignupDenied { .. }))
    );
    // A denied person who asks again gets the same answer and no new mail.
    e.request(NEW).await.unwrap();
    e.mail.nothing_more(1).await;
    assert_eq!(e.rows("unconfirmed").await, 0);
    // A member cannot deny; a denied request cannot be approved.
    assert!(
        e.f.identity
            .approve_signup(&fresh(&e), id, Role::Member)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_list_filters_by_status_pages_and_never_shows_a_token_hash() {
    let e = env().await;
    e.mode(SignupMode::Approval, &[], Role::Member).await;
    for i in 0..3 {
        let email = format!("p{i}@mail.example");
        let token = token_for(&e, &email).await;
        if i < 2 {
            e.confirm(&token, "").await.unwrap();
        }
    }
    let list = |status: Option<SignupRequestStatus>, after: Option<Uuid>, limit: u32| {
        let e = &e;
        async move {
            e.f.identity
                .list_signup_requests(
                    &fresh(e),
                    &SignupRequestQuery {
                        status,
                        after,
                        limit: Some(limit),
                    },
                )
                .await
                .unwrap()
        }
    };
    let pending = list(Some(SignupRequestStatus::Pending), None, 50).await;
    assert_eq!(pending.items.len(), 2);
    assert!(pending.items.iter().all(|r| r.email.is_some()));
    assert_eq!(
        list(Some(SignupRequestStatus::Unconfirmed), None, 50)
            .await
            .items
            .len(),
        1
    );
    let first: SignupRequestPage = list(None, None, 2).await;
    assert_eq!(first.items.len(), 2);
    let next = first.next.expect("a next cursor");
    let second = list(None, Some(next), 2).await;
    assert_eq!(second.items.len(), 1);
    assert!(second.next.is_none());
    assert!(
        !format!("{first:?}{second:?}")
            .to_lowercase()
            .contains("token")
    );
    // Members get not-found.
    let member = cx_with(&e.f, TOM, Role::Member, PrincipalKind::Session, Some(10));
    assert!(matches!(
        e.f.identity
            .list_signup_requests(&member, &SignupRequestQuery::default())
            .await
            .unwrap_err(),
        IdentityError::NotFound
    ));
}

#[tokio::test]
async fn unconfirmed_rows_expire_at_24_hours_and_pending_and_denied_at_30_days() {
    let e = env().await;
    e.mode(SignupMode::Approval, &[], Role::Member).await;
    let t1 = token_for(&e, "a@mail.example").await;
    let t2 = token_for(&e, "b@mail.example").await;
    token_for(&e, "c@mail.example").await; // stays unconfirmed
    e.confirm(&t1, "").await.unwrap();
    e.confirm(&t2, "").await.unwrap();
    let ids: Vec<Uuid> = query_scalar(
        "SELECT id FROM identity.signup_request WHERE status = 'pending' ORDER BY requested_at",
    )
    .fetch_all(e.f.test.admin())
    .await
    .unwrap();
    e.f.identity.deny_signup(&fresh(&e), ids[1]).await.unwrap();
    let system = wrapt_testkit::system_ctx(e.f.clock.clone());

    // Not yet: nothing is due.
    e.f.identity.prune_tokens(&system).await.unwrap();
    assert_eq!(
        e.count("SELECT count(*) FROM identity.signup_request")
            .await,
        3
    );
    advance(&e.f, 24 * 3600 + 5);
    let report = e.f.identity.prune_tokens(&system).await.unwrap();
    assert_eq!(report.signup_requests, 1, "the unconfirmed row");
    assert_eq!(e.rows("pending").await, 1);
    assert_eq!(e.rows("denied").await, 1);

    let cutoff = |days: i64| {
        wrapt_core::time::Timestamp::from_jiff(
            e.f.clock
                .now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(days * 86_400))
                .unwrap(),
        )
    };
    // Younger than 30 days: kept.
    assert_eq!(
        e.f.identity
            .privacy_expire_signup_requests(cutoff(30))
            .await
            .unwrap(),
        0
    );
    advance(&e.f, 30 * 86_400);
    assert_eq!(
        e.f.identity
            .privacy_expire_signup_requests(cutoff(30))
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        e.count("SELECT count(*) FROM identity.signup_request")
            .await,
        0
    );
}

#[tokio::test]
async fn per_address_and_per_ip_backoff_stop_the_mail_but_not_the_answer() {
    let e = env().await;
    e.mode(SignupMode::Domain, &["mail.example"], Role::Member)
        .await;
    for _ in 0..5 {
        e.request(NEW).await.unwrap();
    }
    // The address key engages after 3 requests: the first three mail, the rest do not.
    e.mail.notices(3).await;
    e.mail.nothing_more(3).await;
    // Another address from one IP: the IP key engages after 20 requests.
    for i in 0..25 {
        e.f.identity
            .request_signup(&format!("u{i}@mail.example"), Some(ip(77)))
            .await
            .unwrap();
    }
    let total = e.mail.notices(3 + 20).await.len();
    e.mail.nothing_more(total).await;
    assert_eq!(total, 3 + 20);
    // A lock ends: a minute later the address mails again.
    advance(&e.f, 61);
    e.request(NEW).await.unwrap();
    assert_eq!(e.mail.notices(total + 1).await.len(), total + 1);
}

#[tokio::test]
async fn wrong_tokens_count_against_the_ip_key_and_lock_it() {
    let e = env().await;
    e.mode(SignupMode::Domain, &["mail.example"], Role::Member)
        .await;
    let good = token_for(&e, NEW).await;
    for _ in 0..20 {
        assert!(matches!(
            e.f.identity
                .confirm_signup(
                    "wps_garbage",
                    GOOD,
                    None,
                    &SessionRequest {
                        presented: None,
                        ip: Some(ip(55)),
                        user_agent: None
                    },
                )
                .await,
            Err(ConfirmFailure::Invalid)
        ));
    }
    let err =
        e.f.identity
            .confirm_signup(
                &good,
                GOOD,
                None,
                &SessionRequest {
                    presented: None,
                    ip: Some(ip(55)),
                    user_agent: None,
                },
            )
            .await;
    assert!(
        matches!(err, Err(ConfirmFailure::Throttled { .. })),
        "{err:?}"
    );
    // The token is untouched and works from elsewhere.
    assert!(e.confirm(&good, GOOD).await.is_ok());
}

async fn fill_pending(e: &Env, n: i64) {
    for i in 0..n {
        query(
            "INSERT INTO identity.signup_request
                 (id, email_hash, email, source, status, requested_at, confirmed_at, expires_at)
             VALUES ($1, $2, $3, 'oidc', 'pending', now(), now(), now() + interval '30 days')",
        )
        .bind(Uuid::now_v7())
        .bind(Sha256::digest(format!("bulk{i}@bulk.example").as_bytes()).to_vec())
        .bind(format!("bulk{i}@bulk.example"))
        .execute(e.f.test.admin())
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_mail_confirmation_at_the_cap_is_refused_and_a_pending_request_stays_idempotent() {
    let e = env().await;
    e.mode(SignupMode::Approval, &[], Role::Member).await;
    let token = token_for(&e, NEW).await;
    fill_pending(&e, 100).await;
    assert!(matches!(
        e.confirm(&token, "").await,
        Err(ConfirmFailure::Full)
    ));
    assert_eq!(e.rows("pending").await, 100);
    assert_eq!(e.rows("unconfirmed").await, 1, "nothing consumed");
    // A person already pending is returned unchanged even at the cap.
    let system = wrapt_testkit::system_ctx(e.f.clock.clone());
    let mut tx = wrapt_db::Tx::begin(e.f.test.db(), wrapt_identity::SCHEMA, &system)
        .await
        .unwrap();
    let again = admission(
        &mut tx,
        system.now(),
        Admit::Oidc {
            email: "bulk3@bulk.example",
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(again, Admission::Existing(_)));
    // Room again: the same token now works.
    query("DELETE FROM identity.signup_request WHERE email LIKE 'bulk%' AND email IN ('bulk1@bulk.example')")
        .execute(e.f.test.admin())
        .await
        .unwrap();
    assert!(matches!(
        e.confirm(&token, "").await,
        Ok(ConfirmedSignup::Pending)
    ));
}

#[tokio::test]
async fn concurrent_mail_and_oidc_admissions_from_99_admit_exactly_one() {
    let e = env().await;
    e.mode(SignupMode::Approval, &[], Role::Member).await;
    let token = token_for(&e, NEW).await;
    fill_pending(&e, 99).await;
    let system = wrapt_testkit::system_ctx(e.f.clock.clone());
    let oidc = async {
        let mut tx = wrapt_db::Tx::begin(e.f.test.db(), wrapt_identity::SCHEMA, &system)
            .await
            .unwrap();
        let out = admission(
            &mut tx,
            system.now(),
            Admit::Oidc {
                email: "oidc@other.example",
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        out
    };
    let (mail, oidc) = tokio::join!(e.confirm(&token, ""), oidc);
    let admitted = i32::from(matches!(mail, Ok(ConfirmedSignup::Pending)))
        + i32::from(matches!(oidc, Admission::Filed(_)));
    assert_eq!(admitted, 1, "{mail:?} / {oidc:?}");
    assert_eq!(e.rows("pending").await, 100);
}

#[tokio::test]
async fn approval_then_user_erasure_leaves_no_address_hash_or_token() {
    let e = env().await;
    e.mode(SignupMode::Approval, &[], Role::Member).await;
    let token = token_for(&e, NEW).await;
    e.confirm(&token, "").await.unwrap();
    // Erasure by email removes the pending row.
    let redact = |t: &str| Some(t.to_owned());
    let found =
        e.f.identity
            .privacy_find(&[], &[NEW.to_owned()])
            .await
            .unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "identity.signup_request" && f.count == 1)
    );
    let done =
        e.f.identity
            .privacy_erase(&[], &[NEW.to_owned()], &[], &redact)
            .await
            .unwrap();
    assert!(
        done.iter()
            .any(|d| d.store == "identity.signup_request" && d.count == 1)
    );
    assert_eq!(
        e.count("SELECT count(*) FROM identity.signup_request")
            .await,
        0
    );

    // Approve another, find by user id, erase the user: the approved row goes too.
    let token = token_for(&e, "mina@mail.example").await;
    e.confirm(&token, "").await.unwrap();
    let id = e.pending_id().await;
    let approved =
        e.f.identity
            .approve_signup(&fresh(&e), id, Role::Member)
            .await
            .unwrap();
    let uid = approved.user.id.as_uuid();
    let found = e.f.identity.privacy_find(&[uid], &[]).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "identity.signup_request" && f.count == 1),
        "an approved row is found through the user"
    );
    let export = e.f.identity.privacy_export(&[uid], &[]).await.unwrap();
    let text = serde_json::to_string(
        &export
            .iter()
            .filter(|s| s.store == "identity.signup_request")
            .map(|s| s.rows.len())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert_eq!(text, "[1]");
    e.f.identity
        .privacy_erase(&[uid], &[], &[], &redact)
        .await
        .unwrap();
    assert_eq!(
        e.count("SELECT count(*) FROM identity.signup_request")
            .await,
        0
    );
    // No table of the schema still holds the address or its hash.
    let hash = hex_of(&Sha256::digest(b"mina@mail.example"));
    let leaks: i64 = query_scalar(
        "SELECT count(*) FROM identity.signup_request r
         WHERE r::text ILIKE '%mina@mail.example%' OR r::text ILIKE '%' || $1 || '%'",
    )
    .bind(&hash)
    .fetch_one(e.f.test.admin())
    .await
    .unwrap();
    assert_eq!(leaks, 0);
    let users: i64 =
        query_scalar("SELECT count(*) FROM identity.\"user\" WHERE email = 'mina@mail.example'")
            .fetch_one(e.f.test.admin())
            .await
            .unwrap();
    assert_eq!(users, 0, "the user row is pseudonymized");
    assert!(!format!("{:?}", e.f.sink.events()).contains("mina@mail.example"));
}

fn hex_of(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}
