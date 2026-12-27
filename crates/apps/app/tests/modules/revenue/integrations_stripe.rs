//! The Stripe connector through the composed app and the fake Stripe on loopback (DT7c C4,
//! plan D4): the catalogue, Connect, the `stripe_event` cursor, the webhook token and
//! `Platform::stripe_api`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::integrations::{Api, borrowed, master_key};
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::stripe::StripeObjectKind;
use wrapt_integrations_stripe::Resource;
use wrapt_integrations_stripe::fake::{FakeConfig, FakeStripe};

const CATALOG: &str = "/api/v1/integrations/catalog";
const CONNECT: &str = "/api/v1/integrations/connections:connect";
const ACCOUNT: &str = "acct_DT7cToucan01";
const WEBHOOK_SECRET: &str = "whsec_dt7c_example_secret";

fn settings(fake: &FakeStripe) -> Vec<(String, String)> {
    vec![
        (
            "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY".to_owned(),
            master_key(),
        ),
        (
            "WRAPT__INTEGRATIONS__STRIPE__BASE_URL".to_owned(),
            fake.base_url(),
        ),
    ]
}

async fn app(fake: &FakeStripe) -> Api {
    Api::new(&borrowed(&settings(fake))).await
}

fn body(key: &str) -> Value {
    json!({
        "provider": "stripe",
        "scope_kind": "org",
        "config": {"source_key": "toucan", "label": "Toucan", "account_id": ACCOUNT},
        "secrets": {"api_key": key, "webhook_secret": WEBHOOK_SECRET},
    })
}

#[tokio::test]
async fn the_catalogue_lists_stripe() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let api = app(&fake).await;
    let catalog = api
        .check(Some(&api.maya), "GET", CATALOG, CATALOG, None, 200)
        .await;
    let stripe = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "stripe")
        .expect("stripe is in the catalogue");
    assert_eq!(stripe["name"], "Stripe");
    assert_eq!(stripe["auth_mode"], "api_key");
    assert_eq!(stripe["scope_kinds"], json!(["org"]));
    assert_eq!(stripe["required_secrets"], json!(["api_key"]));
    assert_eq!(stripe["secret_names"], json!(["api_key", "webhook_secret"]));
    assert_eq!(stripe["streams"], json!(["stripe_event"]));
    assert_eq!(stripe["configured"], true);
}

#[tokio::test]
async fn connecting_creates_the_event_cursor_and_a_webhook_token() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let api = app(&fake).await;
    let connected = api
        .check(
            Some(&api.maya),
            "POST",
            CONNECT,
            CONNECT,
            Some(&body(fake.key())),
            200,
        )
        .await;
    assert!(!connected.to_string().contains(fake.key()));
    assert!(!connected.to_string().contains(WEBHOOK_SECRET));
    assert_eq!(connected["provider"], "stripe");
    assert_eq!(connected["status"], "active");
    assert_eq!(connected["external_account_id"], ACCOUNT);
    let path = connected["webhook_path"].as_str().expect("a webhook path");
    assert!(path.starts_with("/v1/stripe/"), "{path}");

    let id = connected["id"]
        .as_str()
        .unwrap()
        .parse::<uuid::Uuid>()
        .unwrap();
    let streams: Vec<String> =
        sqlx::query_scalar("SELECT stream FROM integrations.sync_cursor WHERE connection_id = $1")
            .bind(id)
            .fetch_all(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(streams, ["stripe_event"]);
    let token: Option<String> =
        sqlx::query_scalar("SELECT webhook_token FROM integrations.connection WHERE id = $1")
            .bind(id)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert!(token.is_some_and(|t| path.ends_with(&t)));
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM integrations.credential WHERE connection_id = $1 ORDER BY kind",
    )
    .bind(id)
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert!(kinds.contains(&"webhook_secret".to_owned()), "{kinds:?}");
}

#[tokio::test]
async fn a_rejected_or_live_key_is_not_connected() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let api = app(&fake).await;
    for key in ["sk_test_dt7c_wrong_key", "sk_live_dt7c_fake_key_0001"] {
        let (status, _, answer) = api
            .call(Some(&api.maya), "POST", CONNECT, Some(&body(key)))
            .await;
        assert_eq!(status, 422, "{key}: {answer}");
        assert_eq!(answer["code"], "validation_failed");
        assert!(!answer.to_string().contains(key));
    }
    let connections: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM integrations.connection WHERE provider = 'stripe'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(connections, 0);
}

#[tokio::test]
async fn the_platform_reads_stripe_through_the_connection() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let api = app(&fake).await;
    let connected = api
        .check(
            Some(&api.maya),
            "POST",
            CONNECT,
            CONNECT,
            Some(&body(fake.key())),
            200,
        )
        .await;
    let id = ConnectionId::from_uuid(connected["id"].as_str().unwrap().parse().unwrap());
    let platform = &api.t.app.platform;
    let cx = platform.integrations.system_cx();
    let customer = fake.ids(Resource::Customers)[0].clone();
    let raw = platform
        .stripe_api()
        .retrieve(&cx, id, StripeObjectKind::Customer, &customer, &[])
        .await
        .unwrap()
        .expect("the fixture customer");
    assert_eq!(raw.id, customer);
}
