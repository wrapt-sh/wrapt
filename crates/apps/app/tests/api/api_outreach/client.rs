//! The world of the tests: the composed app pointing at a fake Google, two people (Tom, a member,
//! and Maya, an administrator) who enabled email, and the helpers that send and read.

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_integrations_google::fake::{FakeGoogle, Fixtures};

use crate::support::integrations::{Api, Session, borrowed, master_key};
use crate::support::{MAYA, TOM, send};

pub const MESSAGES: &str = "/api/v1/outreach/messages";
pub const MESSAGE: &str = "/api/v1/outreach/messages/{id}";
const CONNECT: &str = "/api/v1/integrations/connections:connect";
const REDIRECT: &str = "http://localhost:5173/api/v1/integrations/oauth/callback";

pub struct World {
    pub api: Api,
    pub fake: FakeGoogle,
    /// The Google address of Tom's connection.
    pub tom_email: String,
}

fn settings(fake: &FakeGoogle) -> Vec<(String, String)> {
    let pair = |k: &str, v: String| (k.to_owned(), v);
    vec![
        pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master_key()),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__CLIENT_ID",
            fake.client_id().to_owned(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__CLIENT_SECRET",
            fake.client_secret().to_owned(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__API_BASE_URL",
            fake.api_base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__MEET_BASE_URL",
            fake.base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__DRIVE_BASE_URL",
            fake.base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__AUTH_URL",
            fake.auth_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__TOKEN_URL",
            fake.token_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__REVOKE_URL",
            fake.revoke_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__USERINFO_URL",
            fake.userinfo_url().to_string(),
        ),
        // The agents' MCP listener, for the draft tools.
        pair("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081".to_owned()),
    ]
}

/// The app with the Google section pointing at a fake Google and nobody connected yet.
pub async fn bare() -> World {
    let fake = FakeGoogle::start(Fixtures::calendar()).await;
    let pairs = settings(&fake);
    let api = Api::new(&borrowed(&pairs)).await;
    fake.set_now(wrapt_core::time::Clock::now(&*api.t.clock));
    let tom_email = fake.account_email().clone();
    World {
        api,
        fake,
        tom_email,
    }
}

/// The app with Tom (member) and Maya (administrator) connected with email enabled, each on their
/// own Google account.
pub async fn world() -> World {
    let w = bare().await;
    enable_email(&w, &w.api.tom).await;
    w.fake
        .switch_account("110000000000000007777", "maya.sender@wrapt.example");
    enable_email(&w, &w.api.maya).await;
    w
}

async fn consent(authorize_url: &str) -> String {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let res = client.get(authorize_url).send().await.unwrap();
    assert!(res.status().is_redirection(), "{}", res.status());
    let to = res
        .headers()
        .get(header::LOCATION)
        .expect("a Location")
        .to_str()
        .unwrap()
        .to_owned();
    let url = url::Url::parse(&to).unwrap();
    assert_eq!(
        format!("{}://{}{}", url.scheme(), url.authority(), url.path()),
        REDIRECT
    );
    format!("{}?{}", url.path(), url.query().unwrap_or_default())
}

/// Connects Google with the email feature for `who`; returns the connection id.
pub async fn enable_email(w: &World, who: &Session) -> String {
    let started = w
        .api
        .check(
            Some(who),
            "POST",
            CONNECT,
            CONNECT,
            Some(&json!({"provider": "google", "scope_kind": "user", "features": ["email"]})),
            202,
        )
        .await;
    let callback = consent(started["authorize_url"].as_str().unwrap()).await;
    let req = Request::builder()
        .method("GET")
        .uri(&callback)
        .header(header::COOKIE, &who.cookie)
        .body(Body::empty())
        .unwrap();
    let res = send(&w.api.app, req, None).await;
    assert_eq!(res.status().as_u16(), 303);
    let location = res
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let url = url::Url::parse(&format!("http://app.example{location}")).unwrap();
    let q: BTreeMap<String, String> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(q["email"], "enabled", "{location}");
    q["connection"].clone()
}

/// A valid body.
pub fn body() -> Value {
    json!({
        "to": ["ana@acme.example"],
        "subject": "Hello from the example team",
        "body_md": "Hi **Ana**, a short note.",
    })
}

/// A fresh idempotency key.
pub fn key() -> String {
    Uuid::now_v7().to_string()
}

pub struct Reply {
    pub status: u16,
    pub body: Value,
}

impl Reply {
    pub fn reason(&self) -> &str {
        self.body["reason"].as_str().unwrap_or("")
    }

    pub fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }

    pub fn show(&self) -> String {
        format!("{} {}", self.status, self.body)
    }

    pub fn field_codes(&self) -> Vec<String> {
        self.body["errors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|e| e["code"].as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl World {
    /// `POST /outreach/messages` as `who`, checking a 2xx answer against the document.
    pub async fn send(&self, who: &Session, key: &str, body: &Value) -> Reply {
        let (status, value, _) = self
            .api
            .call_with(
                Some(who),
                "POST",
                MESSAGES,
                Some(body),
                &[("Idempotency-Key", key)],
            )
            .await;
        if status == 200 || status == 201 {
            self.api
                .spec
                .check("POST", MESSAGES, status, "application/json", &value);
        }
        Reply {
            status,
            body: value,
        }
    }

    pub async fn get(&self, who: &Session, uri: &str, template: &str) -> Reply {
        let (status, value, _) = self.api.call_with(Some(who), "GET", uri, None, &[]).await;
        if status == 200 {
            self.api
                .spec
                .check("GET", template, status, "application/json", &value);
        }
        Reply {
            status,
            body: value,
        }
    }

    /// A second browser session of Tom: a different credential, so the platform's replay cache
    /// does not stand in front of the service.
    pub async fn tom_again(&self) -> Session {
        crate::support::integrations::session(&self.api.t, &self.api.app, TOM).await
    }

    pub async fn maya_again(&self) -> Session {
        crate::support::integrations::session(&self.api.t, &self.api.app, MAYA).await
    }

    pub async fn rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM outreach.send_request")
            .fetch_one(self.api.t.test.admin())
            .await
            .unwrap()
    }

    pub async fn audit(&self, action: &str) -> Vec<Value> {
        sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = $1 ORDER BY occurred_at")
            .bind(action)
            .fetch_all(self.api.t.test.admin())
            .await
            .unwrap()
    }

    /// Tom's Google connection id.
    pub async fn connection_of(&self, user: wrapt_core::id::UserId) -> Uuid {
        sqlx::query_scalar(
            "SELECT id FROM integrations.connection WHERE owner_user_id = $1 AND provider = 'google'",
        )
        .bind(user.as_uuid())
        .fetch_one(self.api.t.test.admin())
        .await
        .unwrap()
    }
}
