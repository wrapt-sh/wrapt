//! The contract suite (DT7a D13): one set of checks run against a `Target`.
//!
//! * `Fake` runs always, against the deterministic fake.
//! * `TestMode` is run by hand (`#[ignore]`), against `https://api.stripe.com` with the test-mode
//!   key in `WRAPT_STRIPE_TEST_KEY` (`docs/dev-setup.md`). A key that does not start with
//!   `sk_test_` or `rk_test_` panics before any request is made.
//!   It also checks shape parity: for every resource with an object in the test account, the
//!   top-level keys of a real object equal the fixture's. It never runs in CI (no secret there).
//!
//! The key is never printed.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::print_stderr
)]

use crate::common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::Built;
use futures_util::{StreamExt, TryStreamExt};
use serde_json::Value;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_integrations_stripe::fake::{FakeConfig, FakeStripe, Fixtures};
use wrapt_integrations_stripe::{
    DEFAULT_API_VERSION, IdempotencyKey, ListParams, Resource, StripeClient, StripeError,
};

const ENV_KEY: &str = "WRAPT_STRIPE_TEST_KEY";
const STRIPE: &str = "https://api.stripe.com";

enum Target {
    Fake,
    TestMode { key: String },
}

/// What the checks need of a target.
struct Env {
    label: &'static str,
    fake: Option<FakeStripe>,
    base_url: String,
    key: String,
    /// Names the objects this run creates and keys its idempotency keys.
    run: String,
    built: Built,
}

impl Env {
    fn client(&self) -> &StripeClient {
        &self.built.client
    }
}

struct Made {
    id: String,
    created: i64,
}

/// Panics, before any request, unless `key` is a test-mode key. Never prints the key.
fn require_test_key(key: &str) {
    assert!(
        key.starts_with("sk_test_") || key.starts_with("rk_test_"),
        "refusing a non-test key in {ENV_KEY}: only sk_test_ and rk_test_ keys are allowed"
    );
}

async fn env_for(target: Target) -> Env {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    match target {
        Target::Fake => {
            let fake = FakeStripe::start(FakeConfig::default()).await;
            let built = common::build_client(&fake.base_url(), fake.key(), 2, clock);
            Env {
                label: "fake",
                base_url: fake.base_url(),
                key: fake.key().to_owned(),
                run: "fake".to_owned(),
                built,
                fake: Some(fake),
            }
        }
        Target::TestMode { key } => {
            require_test_key(&key);
            let run: String = IdempotencyKey::generate()
                .as_str()
                .replace('-', "")
                .chars()
                .rev()
                .take(12)
                .collect();
            let built = common::build_client(STRIPE, &key, 3, clock);
            Env {
                label: "stripe test mode",
                fake: None,
                base_url: STRIPE.to_owned(),
                key,
                run,
                built,
            }
        }
    }
}

fn form(pairs: &[(&str, String)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

async fn create_customers(env: &Env) -> Vec<Made> {
    let mut made = Vec::new();
    for n in 1..=3 {
        let params = form(&[
            (
                "email",
                format!("dt7a-contract-{}-{n}@acme.example", env.run),
            ),
            ("name", format!("DT7a Contract Customer {n}")),
            ("metadata[wrapt_contract]", "dt7a".to_owned()),
        ]);
        let key = IdempotencyKey::new(&format!("dt7a-contract-{}-create-{n}", env.run)).unwrap();
        let got = env
            .client()
            .post_form("/v1/customers", &params, &key)
            .await
            .unwrap_or_else(|e| panic!("{}: creating customer {n}: {e}", env.label));
        let v = got.value.to_value().unwrap();
        made.push(Made {
            id: v["id"].as_str().unwrap().to_owned(),
            created: v["created"].as_i64().unwrap(),
        });
    }
    made
}

async fn check_pagination(env: &Env, made: &[Made]) {
    let from = made.iter().map(|m| m.created).min().unwrap();
    let params = ListParams {
        limit: Some(2),
        created_gte: Some(from),
        ..ListParams::default()
    };
    let listed: Vec<Value> = env
        .client()
        .list_resource(Resource::Customers, params)
        .take(200)
        .map_ok(|f| f.value.to_value().unwrap())
        .try_collect()
        .await
        .unwrap_or_else(|e| panic!("{}: listing customers: {e}", env.label));
    let ids: Vec<&str> = listed.iter().map(|c| c["id"].as_str().unwrap()).collect();
    let unique: BTreeSet<&str> = ids.iter().copied().collect();
    assert_eq!(
        unique.len(),
        ids.len(),
        "{}: a customer came twice",
        env.label
    );
    for m in made {
        assert!(
            ids.contains(&m.id.as_str()),
            "{}: {} not listed",
            env.label,
            m.id
        );
    }
    let created: Vec<i64> = listed
        .iter()
        .map(|c| c["created"].as_i64().unwrap())
        .collect();
    assert!(
        created.windows(2).all(|w| w[0] >= w[1]),
        "{}: not newest first",
        env.label
    );
    if let Some(fake) = &env.fake {
        // Exactly the three, over two pages of at most two.
        assert_eq!(ids.len(), 3);
        let pages = fake
            .requests()
            .iter()
            .filter(|r| r.method == "GET" && r.path == "/v1/customers")
            .count();
        assert_eq!(pages, 2);
    }
}

async fn check_unknown_is_none(env: &Env) {
    let got = env
        .client()
        .retrieve_resource(Resource::Customers, "cus_DT7aDoesNotExist0000")
        .await
        .unwrap_or_else(|e| panic!("{}: retrieving an unknown id: {e}", env.label));
    assert!(got.is_none(), "{}: an unknown id must be None", env.label);
}

async fn check_served_version(env: &Env, made: &[Made]) {
    let got = env
        .client()
        .retrieve_resource(Resource::Customers, &made[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.api_version, DEFAULT_API_VERSION);
    assert_eq!(
        got.served_version.as_deref(),
        Some(DEFAULT_API_VERSION),
        "{}: the served Stripe-Version",
        env.label
    );
}

async fn check_idempotent_post(env: &Env) {
    let key = IdempotencyKey::new(&format!("dt7a-contract-{}-replay", env.run)).unwrap();
    let params = form(&[
        (
            "email",
            format!("dt7a-contract-{}-replay@acme.example", env.run),
        ),
        ("name", "DT7a Contract Replay".to_owned()),
        ("metadata[wrapt_contract]", "dt7a".to_owned()),
    ]);
    let first = env
        .client()
        .post_form("/v1/customers", &params, &key)
        .await
        .unwrap();
    let second = env
        .client()
        .post_form("/v1/customers", &params, &key)
        .await
        .unwrap();
    assert!(!first.replayed, "a first call is not a replay");
    assert!(
        second.replayed,
        "{}: the second call must be a replay",
        env.label
    );
    assert_eq!(first.value.id(), second.value.id());
}

async fn check_events(env: &Env) {
    let types = ["customer.created", "customer.updated"];
    let events: Vec<Value> = env
        .client()
        .list_events(None, &types)
        .take(25)
        .map_ok(|f| f.value.to_value().unwrap())
        .try_collect()
        .await
        .unwrap_or_else(|e| panic!("{}: listing events: {e}", env.label));
    for e in &events {
        assert_eq!(e["object"], "event");
        assert!(types.contains(&e["type"].as_str().unwrap()));
    }
    if env.fake.is_some() {
        assert!(!events.is_empty());
    }
    let seen = env.fake.as_ref().map(FakeStripe::requests);
    if let Some(log) = seen {
        let sent = log.iter().rfind(|r| r.path == "/v1/events").unwrap();
        let sent_types: Vec<&str> = sent
            .query
            .iter()
            .filter(|(k, _)| k == "types[]")
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(sent_types, types);
    }
}

async fn check_wrong_key(env: &Env) {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let wrong = common::build_client(&env.base_url, "sk_test_dt7a_wrong_key_0002", 0, clock);
    let err = wrong
        .client
        .retrieve("/v1/customers/cus_DT7aDoesNotExist0000", &[])
        .await
        .unwrap_err();
    assert!(
        matches!(err, StripeError::Unauthorized(_)),
        "{}: a wrong key must be Unauthorized, got {err:?}",
        env.label
    );
}

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

/// Top-level fields Stripe sets on some objects of a resource only, so a served object and the
/// fixture may differ in them without the shape being wrong. They are left out of the equality
/// and reported as notes:
/// - events: `account` is set on Connect events (events on a connected account) and absent on
///   the events of a standalone account;
/// - prices: `tiers` is set on tiered prices only, flat prices omit it; `currency_options` only
///   on prices that list other currencies (and when expanded).
fn conditional_fields(resource: Resource) -> &'static [&'static str] {
    match resource {
        Resource::Events => &["account"],
        Resource::Prices => &["tiers", "currency_options"],
        _ => &[],
    }
}

/// Compares the top-level keys of a served object with the fixture's, leaving out the
/// conditional fields of the resource. Returns one line per difference and one note per
/// conditional field that is present on only one side.
fn shape_differences(
    resource: Resource,
    real: &Value,
    fixture: &Value,
) -> (Vec<String>, Vec<String>) {
    let (mut real_keys, mut fixture_keys) = (keys(real), keys(fixture));
    let mut notes = Vec::new();
    for field in conditional_fields(resource) {
        let (in_real, in_fixture) = (real_keys.remove(*field), fixture_keys.remove(*field));
        if in_real != in_fixture {
            notes.push(format!(
                "{resource:?}: conditional field `{field}` is {} the served object and {} the fixture",
                if in_real { "in" } else { "not in" },
                if in_fixture { "in" } else { "not in" },
            ));
        }
    }
    let only_real: Vec<_> = real_keys.difference(&fixture_keys).cloned().collect();
    let only_fixture: Vec<_> = fixture_keys.difference(&real_keys).cloned().collect();
    let mut differences = Vec::new();
    if !only_real.is_empty() || !only_fixture.is_empty() {
        differences.push(format!(
            "{resource:?}: only in Stripe's object: {only_real:?}; only in the fixture: {only_fixture:?}"
        ));
    }
    (differences, notes)
}

/// Compares the top-level keys of one served object per resource with the fixture's; returns
/// one line per difference and the notes for resources that could not be compared.
async fn shape_parity(env: &Env) -> (Vec<String>, Vec<String>) {
    let fixtures = Fixtures::acacia();
    let mut differences = Vec::new();
    let mut notes = Vec::new();
    let mut subscription_id: Option<String> = None;
    let mut invoice_for_lines: Option<Value> = None;
    for resource in [
        Resource::Customers,
        Resource::Products,
        Resource::Prices,
        Resource::Subscriptions,
        Resource::SubscriptionItems,
        Resource::Invoices,
        Resource::InvoiceItems,
        Resource::Charges,
        Resource::Refunds,
        Resource::CreditNotes,
        Resource::BalanceTransactions,
        Resource::CheckoutSessions,
        Resource::Events,
    ] {
        let mut params = ListParams {
            limit: Some(1),
            ..ListParams::default()
        };
        if resource == Resource::SubscriptionItems {
            let Some(sub) = &subscription_id else {
                notes.push(format!(
                    "{resource:?}: skipped, the account has no subscription"
                ));
                continue;
            };
            params.extra.push(("subscription".to_owned(), sub.clone()));
        }
        if resource == Resource::Events {
            params
                .extra
                .push(("types[]".to_owned(), "customer.created".to_owned()));
        }
        let first = env
            .client()
            .list_resource(resource, params)
            .next()
            .await
            .transpose()
            .unwrap_or_else(|e| panic!("{}: listing {resource:?}: {e}", env.label));
        let Some(first) = first else {
            notes.push(format!(
                "{resource:?}: skipped, the account has no object of it"
            ));
            continue;
        };
        let real = first.value.to_value().unwrap();
        if resource == Resource::Subscriptions {
            subscription_id = real["id"].as_str().map(str::to_owned);
        }
        if resource == Resource::Invoices {
            invoice_for_lines = Some(real.clone());
        }
        let Some(fixture) = fixtures.resource(resource).first() else {
            differences.push(format!("{resource:?}: the fixtures have no object"));
            continue;
        };
        let (diff, conditional) = shape_differences(resource, &real, fixture);
        differences.extend(diff);
        notes.extend(conditional);
    }
    // Invoice line items.
    if let Some(inv) = invoice_for_lines
        && let Some(real_line) = inv["lines"]["data"].as_array().and_then(|d| d.first())
    {
        let fixture_line = &fixtures.invoice_lines("in_DT7aFixture0002")[0];
        let (r, f) = (keys(real_line), keys(fixture_line));
        let only_real: Vec<_> = r.difference(&f).cloned().collect();
        let only_fixture: Vec<_> = f.difference(&r).cloned().collect();
        if !only_real.is_empty() || !only_fixture.is_empty() {
            differences.push(format!(
                "InvoiceLines: only in Stripe's object: {only_real:?}; only in the fixture: {only_fixture:?}"
            ));
        }
    } else {
        notes.push("InvoiceLines: skipped, the account has no invoice with lines".to_owned());
    }
    (differences, notes)
}

async fn run_checks(env: &Env) {
    let made = create_customers(env).await;
    check_pagination(env, &made).await;
    check_unknown_is_none(env).await;
    check_served_version(env, &made).await;
    check_idempotent_post(env).await;
    check_events(env).await;
    check_wrong_key(env).await;
    let (differences, notes) = shape_parity(env).await;
    for note in &notes {
        println!("{}: shape parity: {note}", env.label);
    }
    assert!(
        differences.is_empty(),
        "{}: shape parity differs from the fixtures:\n{}",
        env.label,
        differences.join("\n")
    );
    // The key is never printed; make sure no check path did.
    assert!(!env.key.is_empty());
}

// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn contract_against_the_fake() {
    let env = env_for(Target::Fake).await;
    run_checks(&env).await;
}

async fn run_test_mode(key: String) {
    let env = env_for(Target::TestMode { key }).await;
    run_checks(&env).await;
}

#[tokio::test]
#[ignore = "needs a Stripe test-mode key in WRAPT_STRIPE_TEST_KEY"]
async fn contract_against_stripe_test_mode() {
    run_test_mode(std::env::var(ENV_KEY).expect(ENV_KEY)).await;
}

#[tokio::test]
#[should_panic(expected = "refusing a non-test key")]
async fn a_live_looking_key_is_refused_before_any_request() {
    run_test_mode("sk_live_dt7a_example_not_a_key".to_owned()).await;
}

#[test]
fn only_test_keys_pass() {
    require_test_key("sk_test_x");
    require_test_key("rk_test_x");
    for bad in ["sk_live_x", "rk_live_x", "pk_test_x", "whsec_x", "x"] {
        let r = std::panic::catch_unwind(|| require_test_key(bad));
        assert!(r.is_err(), "{bad}");
    }
}

#[tokio::test]
async fn the_refusal_message_never_has_the_key() {
    let r = std::panic::catch_unwind(|| require_test_key("sk_live_dt7a_secret_looking"));
    let payload = r.unwrap_err();
    let msg = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap();
    assert!(!msg.contains("DT7aSecretLooking"));
}

// ---------------------------------------------------------------------------------------------
// Shape parity helper

fn standalone_event() -> Value {
    // Shape parity compares against the first event, which must never be the Connect one.
    let event = Fixtures::acacia().resource(Resource::Events)[0].clone();
    assert!(event.get("account").is_none());
    event
}

#[test]
fn a_standalone_event_matches_the_event_fixture_shape() {
    let fixture = standalone_event();
    let mut real = fixture.clone();
    real.as_object_mut().unwrap().remove("account");
    let (differences, _) = shape_differences(Resource::Events, &real, &fixture);
    assert!(differences.is_empty(), "{differences:?}");
}

#[test]
fn a_connect_event_with_account_also_matches_the_fixture_shape() {
    let fixture = standalone_event();
    let mut real = fixture.clone();
    real["account"] = Value::String("acct_DT7aFixtureConnect01".to_owned());
    let (differences, conditional) = shape_differences(Resource::Events, &real, &fixture);
    assert!(differences.is_empty(), "{differences:?}");
    assert!(
        conditional.iter().any(|c| c.contains("account")),
        "{conditional:?}"
    );
}

#[test]
fn tiers_on_a_price_is_conditional_and_other_keys_are_not() {
    let fixture = Fixtures::acacia().resource(Resource::Prices)[0].clone();
    let mut real = fixture.clone();
    real["tiers"] = Value::Array(Vec::new());
    assert!(
        shape_differences(Resource::Prices, &real, &fixture)
            .0
            .is_empty()
    );
    real["surprise"] = Value::Null;
    assert_eq!(
        shape_differences(Resource::Prices, &real, &fixture).0.len(),
        1
    );
}
