//! The Google Ads connector as an opt-in plugin through the composed app (CM6b T4, ADR-0108 as
//! amended, ADR-0115, plan D9): without the plugin row the provider is "not configured",
//! connecting is refused, nothing is polled and the fake Google Ads API (and its token endpoint)
//! sees no call; with no OAuth client in server settings the provider is absent from the catalog
//! and an install changes nothing; an admin installs the official plugin, connects with a refresh
//! token, switches the discovered account on and the sync reaches Campaigns end to end (campaign
//! totals promote into `spend_entry`; with ad-group rows the parent campaign keeps its total minus
//! the mapped ad groups and campaign-only spend is kept); disabled, in maintenance and purged the
//! provider is unavailable again and every row stays; the purge is an idempotent no-op. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::path::PathBuf;

use serde_json::{Value, json};
use support::integrations::{Api, master_key};
use support::{MAYA, TestApp, session_cx};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_app::plugin_gate::PluginGate;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_integrations_google_ads::client::GOOGLE_ADS_VERSION;
use wrapt_jobs::JobDraft;
use wrapt_plugin_sdk::manifest::{self, Options};
use wrapt_plugins_api::{PluginState, PluginsService};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const PLUGIN: &str = "google-ads-connector";
const PROVIDER: &str = "google_ads";
const CATALOG: &str = "/api/v1/integrations/catalog";
const LIST: &str = "/api/v1/integrations/connections";
const CONNECT: &str = "/api/v1/integrations/connections:connect";
const INSTALL: &str = "/api/v1/plugins:install";
const ACCOUNTS: &str = "/api/v1/campaigns/import/accounts";
const OBJECTS: &str = "/api/v1/campaigns/import/objects";
const REFRESH_TOKEN: &str = "1//fictional-refresh-token-0123456789";
const ACCOUNT: &str = "1110000001";
const SEARCH: &str = "/googleAds:searchStream";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

fn api_path(rest: &str) -> String {
    format!("/{GOOGLE_ADS_VERSION}/{rest}")
}

fn query_of(request: &wiremock::Request) -> String {
    serde_json::from_slice::<Value>(&request.body)
        .ok()
        .and_then(|v| v.get("query").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

/// The `(from, to)` of a report query's `BETWEEN 'a' AND 'b'`.
fn window_of(query: &str) -> (String, String) {
    let rest = query.split("BETWEEN '").nth(1).unwrap_or_default();
    let from = rest.split('\'').next().unwrap_or_default().to_owned();
    let to = rest
        .split("AND '")
        .nth(1)
        .and_then(|r| r.split('\'').next())
        .unwrap_or_default()
        .to_owned();
    (from, to)
}

/// A fake Google Ads API and token endpoint on loopback, days relative to the app clock
/// (2026-10-20, so yesterday is 2026-10-19). One advertiser account in Los Angeles, in USD, with
/// the campaigns "Spring Launch" (utm `spring-launch`, two days) and "Brand Search" (utm
/// `brand-search`, one day) and one ad group of Spring Launch (no utm) on 2026-10-18.
async fn fake_google() -> MockServer {
    let server = MockServer::start().await;
    let json_body =
        |body: String| ResponseTemplate::new(200).set_body_raw(body, "application/json");
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(json_body(
            json!({"access_token": "ya29.fictional-access-0001", "expires_in": 3599,
                "token_type": "Bearer"})
            .to_string(),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(api_path("customers:listAccessibleCustomers")))
        .respond_with(json_body(
            json!({"resourceNames": [format!("customers/{ACCOUNT}")]}).to_string(),
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(api_path(&format!("customers/{ACCOUNT}{SEARCH}"))))
        .respond_with(|request: &wiremock::Request| {
            let query = query_of(request);
            let (since, until) = window_of(&query);
            let inside = |day: &str| day >= since.as_str() && day <= until.as_str();
            let results: Vec<Value> = if query.contains("FROM customer WHERE")
                || query.ends_with("FROM customer")
            {
                vec![json!({"customer": {"id": ACCOUNT, "descriptiveName": "Northwind Example US",
                    "currencyCode": "USD", "timeZone": "America/Los_Angeles", "manager": false}})]
            } else if query.contains("FROM ad_group") {
                [("2026-10-18", "5000000")]
                    .into_iter()
                    .filter(|(day, _)| inside(day))
                    .map(|(day, micros)| {
                        json!({"adGroup": {"id": "4400000001", "name": "Spring Brand Terms"},
                            "campaign": {"id": "3300000001"},
                            "metrics": {"clicks": "12", "costMicros": micros, "impressions": "600"},
                            "segments": {"date": day}})
                    })
                    .collect()
            } else if query.contains("FROM campaign") {
                let spring = [("2026-10-18", "12340000"), ("2026-10-19", "70000")]
                    .into_iter()
                    .filter(|(day, _)| inside(day))
                    .map(|(day, micros)| {
                        json!({"campaign": {"id": "3300000001", "name": "Spring Launch",
                            "finalUrlSuffix": "utm_campaign=spring-launch"},
                            "metrics": {"clicks": "20", "costMicros": micros, "impressions": "1000"},
                            "segments": {"date": day}})
                    });
                let brand = [("2026-10-18", "3500000")]
                    .into_iter()
                    .filter(|(day, _)| inside(day))
                    .map(|(day, micros)| {
                        json!({"campaign": {"id": "3300000002", "name": "Brand Search",
                            "finalUrlSuffix": "utm_campaign=brand-search"},
                            "metrics": {"clicks": "5", "costMicros": micros, "impressions": "90"},
                            "segments": {"date": day}})
                    });
                spring.chain(brand).collect()
            } else {
                Vec::new()
            };
            ResponseTemplate::new(200).set_body_raw(
                json!([{"results": results, "requestId": "req-fictional-t4"}]).to_string(),
                "application/json",
            )
        })
        .mount(&server)
        .await;
    server
}

/// The `(method, path, query)` of every call the fake received; every one a read.
async fn calls(google: &MockServer) -> Vec<(String, String, String)> {
    google
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| {
            let read = r.method.as_str() == "GET"
                || r.url.path().ends_with("searchStream")
                || r.url.path() == "/token";
            assert!(read, "Google Ads is read-only: {} {}", r.method, r.url);
            let query = if r.url.path().ends_with("searchStream") {
                query_of(r)
            } else {
                String::new()
            };
            (r.method.to_string(), r.url.path().to_owned(), query)
        })
        .collect()
}

/// The report reads (`searchStream` of campaign or ad-group rows) only.
fn reports(seen: &[(String, String, String)]) -> Vec<&(String, String, String)> {
    seen.iter()
        .filter(|(_, _, q)| q.contains("segments.date BETWEEN"))
        .collect()
}

struct World {
    api: Api,
    google: MockServer,
}

impl World {
    /// The app with Campaigns on for everyone and the fake Google behind the connector (when
    /// `configured`); the plugin is not installed.
    async fn new() -> Self {
        Self::with(true).await
    }

    async fn with(configured: bool) -> Self {
        let google = fake_google().await;
        let base = google.uri();
        let token = format!("{base}/token");
        let master = master_key();
        let mut settings = vec![("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master.as_str())];
        if configured {
            settings.extend([
                (
                    "WRAPT__INTEGRATIONS__GOOGLE_ADS__CLIENT_ID",
                    "fictional-client.apps.example",
                ),
                (
                    "WRAPT__INTEGRATIONS__GOOGLE_ADS__CLIENT_SECRET",
                    "fictional-client-secret-abcdef",
                ),
                ("WRAPT__INTEGRATIONS__GOOGLE_ADS__API_BASE_URL", &base),
                ("WRAPT__INTEGRATIONS__GOOGLE_ADS__TOKEN_URL", &token),
            ]);
        }
        let api = Api::new(&settings).await;
        let value = json!({"all": true, "groups": [], "users": [], "percentage": 0});
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
             VALUES ('campaigns.enabled', $1, 1, $2, now()) \
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, \
                version = settings.value.version + 1",
        )
        .bind(value)
        .bind(json!({"type": "user", "user_id": MAYA}))
        .execute(api.t.test.admin())
        .await
        .unwrap();
        api.t.app.platform.settings.load().await.unwrap();
        Self { api, google }
    }

    fn t(&self) -> &TestApp {
        &self.api.t
    }

    async fn maya(&self, verb: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
        let (status, _, value) = self
            .api
            .call(Some(&self.api.maya), verb, uri, body.as_ref())
            .await;
        (status, value)
    }

    async fn tom(&self, verb: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
        let (status, _, value) = self
            .api
            .call(Some(&self.api.tom), verb, uri, body.as_ref())
            .await;
        (status, value)
    }

    async fn catalog_entry(&self) -> Option<bool> {
        let catalog = self
            .api
            .check(Some(&self.api.tom), "GET", CATALOG, CATALOG, None, 200)
            .await;
        catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == PROVIDER)
            .map(|e| e["configured"].as_bool().unwrap())
    }

    async fn catalog_configured(&self) -> bool {
        let catalog = self
            .api
            .check(Some(&self.api.tom), "GET", CATALOG, CATALOG, None, 200)
            .await;
        catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == PROVIDER)
            .expect("the connector is listed when the server has an OAuth client")["configured"]
            .as_bool()
            .unwrap()
    }

    /// Maya signs in again (these calls need a recent sign-in, and the clock moves).
    async fn fresh_maya(&self, verb: &str, uri: &str, body: Value) -> (u16, Value) {
        let session = support::integrations::session(self.t(), &self.api.app, MAYA).await;
        let (status, _, value) = self.api.call(Some(&session), verb, uri, Some(&body)).await;
        (status, value)
    }

    async fn connect(&self) -> (u16, Value) {
        self.connect_with(json!({})).await
    }

    async fn connect_with(&self, config: Value) -> (u16, Value) {
        let body = json!({"provider": PROVIDER, "scope_kind": "org", "config": config,
            "secrets": {"ads_refresh_token": REFRESH_TOKEN}});
        self.fresh_maya("POST", CONNECT, body).await
    }

    async fn install(&self) -> (u16, Value) {
        self.fresh_maya(
            "POST",
            INSTALL,
            json!({"marketplace": "first-party", "id": PLUGIN}),
        )
        .await
    }

    /// Writes the state directly and lets the gate read it.
    async fn force_state(&self, state: PluginState) {
        sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
            .bind(PLUGIN)
            .bind(state.as_str())
            .execute(self.t().test.admin())
            .await
            .unwrap();
        self.t()
            .app
            .platform
            .plugin_gate
            .refresh(&self.t().app.platform.plugins)
            .await
            .unwrap();
    }

    async fn drain(&self) {
        for _ in 0..3 {
            drain_until_idle(&self.t().app.jobs, self.t().test.db(), DrainOptions::new())
                .await
                .unwrap();
            wrapt_testkit::events::drain(&self.t().app.platform.events, self.t().test.db())
                .await
                .unwrap();
        }
    }

    /// One poll round: ten minutes pass, the poll queues what is due, the jobs and events settle.
    async fn poll(&self) {
        self.t().clock.advance(jiff::SignedDuration::from_secs(600));
        self.t().app.platform.integrations.run_poll().await.unwrap();
        self.drain().await;
    }

    /// Runs Campaigns' hourly tick (it asks for the daily window of every active account once it
    /// is 06:00 there; the app clock is 06:xx in Los Angeles), then polls until the history steps
    /// (at most 30 days each, the next one when the previous completes) have all been read.
    async fn backfill(&self) {
        let jobs = self.t().app.platform.late_jobs.get().unwrap();
        let cx = Ctx::system("test", self.t().clock.clone());
        let mut tx = wrapt_db::Tx::begin(self.t().test.db(), wrapt_campaigns::SCHEMA, &cx)
            .await
            .unwrap();
        jobs.enqueue(
            &mut tx,
            JobDraft::new(wrapt_campaigns::SPEND_IMPORT_TICK, &json!({})),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        self.drain().await;
        for _ in 0..5 {
            self.poll().await;
        }
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.t().test.admin())
            .await
            .unwrap()
    }

    /// Installs the plugin, connects, and lets the first poll discover the ad account (`off`).
    async fn connected(&self) -> String {
        self.connected_with(json!({})).await
    }

    async fn connected_with(&self, config: Value) -> String {
        let (status, body) = self.install().await;
        assert!((200..300).contains(&status), "{body}");
        let (status, body) = self.connect_with(config).await;
        assert_eq!(status, 200, "{body}");
        // The backfill that connecting queues does nothing here (Campaigns owns the windows) and
        // would swallow a poll queued under the same key, so it runs first.
        self.drain().await;
        self.poll().await;
        let (status, accounts) = self.maya("GET", ACCOUNTS, None).await;
        assert_eq!(status, 200, "{accounts}");
        let items = accounts["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{accounts}");
        assert_eq!(
            items[0]["status"], "off",
            "discovery creates an account off"
        );
        items[0]["id"].as_str().unwrap().to_owned()
    }

    async fn imported(&self) -> Vec<(String, i64, String)> {
        sqlx::query_as(
            "SELECT spent_on::text, amount_minor, source FROM campaigns.spend_entry \
             WHERE source = 'import' ORDER BY spent_on",
        )
        .fetch_all(self.t().test.admin())
        .await
        .unwrap()
    }

    /// Imported spend per campaign: `(campaign name, day, amount_minor)`.
    async fn imported_by_campaign(&self) -> Vec<(String, String, i64)> {
        sqlx::query_as(
            "SELECT c.name, e.spent_on::text, e.amount_minor FROM campaigns.spend_entry e \
             JOIN campaigns.campaign c ON c.id = e.campaign_id WHERE e.source = 'import' \
             ORDER BY c.name, e.spent_on",
        )
        .fetch_all(self.t().test.admin())
        .await
        .unwrap()
    }

    async fn campaign_named(&self, name: &str, slug: &str) -> String {
        let (status, made) = self
            .tom(
                "POST",
                "/api/v1/campaigns",
                Some(json!({"name": name, "type": "webinar"})),
            )
            .await;
        assert_eq!(status, 201, "{made}");
        assert_eq!(made["slug"], slug, "{made}");
        made["key"].as_str().unwrap().to_owned()
    }

    async fn switch_on(&self, account: &str) {
        let (status, on) = self
            .maya(
                "PATCH",
                &format!("{ACCOUNTS}/{account}"),
                Some(json!({"status": "on"})),
            )
            .await;
        assert_eq!(status, 200, "{on}");
    }
}

/// Every first-party plugin other than the opt-in connectors passes the gate with no state row,
/// as before; the opt-in connector does not.
#[test]
fn only_an_opt_in_plugin_is_inactive_without_a_row() {
    let gate = PluginGate::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut seen = 0;
    for dir in ["../../modules", "../../services/integrations"] {
        for entry in std::fs::read_dir(root.join(dir)).unwrap() {
            let file = entry.unwrap().path().join(manifest::FILE_NAME);
            if !file.is_file() {
                continue;
            }
            let m = manifest::read_with(&file, &Options { first_party: true }).unwrap();
            let module = m.native.as_ref().unwrap().legacy_module.clone().unwrap();
            assert_eq!(
                gate.module_enabled(&module),
                !m.plugin.opt_in,
                "{} (opt_in = {})",
                m.plugin.id,
                m.plugin.opt_in
            );
            seen += 1;
        }
    }
    assert!(seen >= 17, "{seen}");
    assert!(!gate.module_enabled("google_ads"));
    gate.set(PLUGIN, PluginState::Enabled);
    assert!(gate.module_enabled("google_ads"));
    gate.set(PLUGIN, PluginState::Disabled);
    assert!(!gate.module_enabled("google_ads"));
}

/// (a) A fresh instance: no row, the provider is listed but not configured, connecting is
/// refused, the poll does nothing, and the fake Google sees no call (not even a token request).
#[tokio::test]
async fn a_fresh_instance_has_no_connector_and_makes_no_external_call() {
    let w = World::new().await;
    assert_eq!(
        w.count("SELECT count(*) FROM plugins.plugin WHERE id = 'google-ads-connector'")
            .await,
        0,
        "no row is seeded"
    );
    assert!(!w.catalog_configured().await);
    let (status, refused) = w.connect().await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["reason"], "provider_not_configured", "{refused}");
    assert_eq!(
        w.count("SELECT count(*) FROM integrations.connection WHERE provider = 'google_ads'")
            .await,
        0
    );
    w.poll().await;
    w.poll().await;
    assert!(calls(&w.google).await.is_empty(), "no call to Google");
    let (status, accounts) = w.maya("GET", ACCOUNTS, None).await;
    assert_eq!(status, 200, "{accounts}");
    assert!(accounts["items"].as_array().unwrap().is_empty());
    let key = w.campaign_named("Spring Launch", "spring-launch").await;
    let (status, entry) = w
        .tom(
            "POST",
            &format!("/api/v1/campaigns/{key}/spend"),
            Some(json!({"date": "2026-10-12",
                "amount": {"amount_minor": 125_000, "currency": "USD"}, "channel": "google"})),
        )
        .await;
    assert_eq!(status, 201, "{entry}");
    let e = w
        .t()
        .app
        .platform
        .plugins
        .disable(&admin(w.t()), PLUGIN)
        .await
        .unwrap_err();
    assert!(
        matches!(e, wrapt_plugins_api::PluginsError::NotFound),
        "{e}"
    );
    assert!(calls(&w.google).await.is_empty());
}

/// Existing installs are unchanged: with no `[integrations.google_ads]` section the provider is
/// not in the catalog at all, installing the plugin does not add it or make anything callable,
/// and Google is never contacted.
#[tokio::test]
async fn without_an_oauth_client_the_provider_is_absent_and_nothing_changes() {
    let w = World::with(false).await;
    assert_eq!(w.catalog_entry().await, None);
    let (status, body) = w.install().await;
    assert!((200..300).contains(&status), "{body}");
    assert_eq!(w.catalog_entry().await, None, "an install adds nothing");
    let (status, refused) = w.connect().await;
    assert!(status >= 400, "{status}: {refused}");
    assert_eq!(
        w.count("SELECT count(*) FROM integrations.connection WHERE provider = 'google_ads'")
            .await,
        0
    );
    w.poll().await;
    assert!(calls(&w.google).await.is_empty(), "no Google call");
    let (status, accounts) = w.maya("GET", ACCOUNTS, None).await;
    assert_eq!(status, 200, "{accounts}");
    assert!(accounts["items"].as_array().unwrap().is_empty());
}

/// (b) The admin installs the official plugin; connect and discovery (account `off`), switching
/// it on and the sync reach the fake with the requested account and dates; the campaign days
/// promote into `spend_entry` with `source = 'import'`; no ad-group report is read by default.
#[tokio::test]
async fn an_installed_plugin_connects_and_syncs_end_to_end_into_campaigns() {
    let w = World::new().await;
    let _spring = w.campaign_named("Spring Launch", "spring-launch").await;
    assert!(!w.catalog_configured().await);
    let (status, body) = w.install().await;
    assert!((200..300).contains(&status), "{body}");
    assert_eq!(body["outcome"], "installed", "{body}");
    assert_eq!(body["plugin"]["state"], "enabled", "{body}");
    assert!(w.catalog_configured().await);
    let (status, body) = w.connect().await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "active", "{body}");
    w.drain().await;
    w.poll().await;
    let seen = calls(&w.google).await;
    assert!(
        seen.iter()
            .any(|(_, p, _)| p.ends_with("customers:listAccessibleCustomers")),
        "{seen:?}"
    );
    assert!(
        reports(&seen).is_empty(),
        "an account that is off is never read: {seen:?}"
    );
    let (status, accounts) = w.maya("GET", ACCOUNTS, None).await;
    assert_eq!(status, 200, "{accounts}");
    let account = &accounts["items"][0];
    assert_eq!(account["platform_account_id"], ACCOUNT, "{accounts}");
    assert_eq!(account["status"], "off");
    assert_eq!(account["currency"], "USD");
    let id = account["id"].as_str().unwrap().to_owned();
    w.switch_on(&id).await;
    w.backfill().await;
    let seen = calls(&w.google).await;
    let read = reports(&seen);
    assert!(!read.is_empty(), "the requested account is read: {seen:?}");
    assert!(
        read.iter().any(|(_, _, q)| q.contains("2026-10-19")),
        "the history is read up to yesterday of the app clock: {read:?}"
    );
    assert!(
        read.iter().all(|(_, _, q)| !q.contains("FROM ad_group")),
        "no ad-group rows unless asked for: {read:?}"
    );
    assert!(
        seen.iter().all(|(_, p, _)| !p.contains("customers/9")),
        "no other account is read: {seen:?}"
    );
    assert_eq!(
        w.imported().await,
        vec![
            ("2026-10-18".to_owned(), 1234, "import".to_owned()),
            ("2026-10-19".to_owned(), 7, "import".to_owned()),
        ],
        "the days promote into the mapped campaign; Brand Search is unmapped"
    );
    let before = calls(&w.google).await.len();
    let (status, run) = w
        .maya(
            "POST",
            &format!("{ACCOUNTS}/{id}:resync"),
            Some(json!({"from": "2026-10-10", "to": "2026-10-19"})),
        )
        .await;
    assert_eq!(status, 202, "{run}");
    w.poll().await;
    let after = calls(&w.google).await;
    assert!(
        after[before..]
            .iter()
            .any(|(_, _, q)| q.contains("'2026-10-10'") && q.contains("'2026-10-19'")),
        "{:?}",
        &after[before..]
    );
}

/// (b2) With ad-group rows on: the parent campaign keeps its total minus the mapped ad groups,
/// the ad group's own spend lands in its destination campaign, and a campaign with no ad-group
/// rows keeps its whole total.
#[tokio::test]
async fn a_mapped_ad_group_takes_its_spend_from_the_parent_campaign_only() {
    let w = World::new().await;
    let _spring = w.campaign_named("Spring Launch", "spring-launch").await;
    let _brand = w.campaign_named("Brand Search", "brand-search").await;
    let summer = w.campaign_named("Summer Sale", "summer-sale").await;
    let account = w.connected_with(json!({"adset_level": true})).await;
    w.switch_on(&account).await;
    w.backfill().await;
    let seen = calls(&w.google).await;
    assert!(
        reports(&seen)
            .iter()
            .any(|(_, _, q)| q.contains("FROM ad_group")),
        "ad-group rows are read when asked for: {seen:?}"
    );
    // Unmapped, the ad group stays inside its campaign: the totals are the campaign totals.
    assert_eq!(
        w.imported_by_campaign().await,
        vec![
            ("Brand Search".to_owned(), "2026-10-18".to_owned(), 350),
            ("Spring Launch".to_owned(), "2026-10-18".to_owned(), 1234),
            ("Spring Launch".to_owned(), "2026-10-19".to_owned(), 7),
        ]
    );
    let (status, objects) = w.maya("GET", OBJECTS, None).await;
    assert_eq!(status, 200, "{objects}");
    let ad_group = objects["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["platform_object_id"] == "4400000001")
        .expect("the ad group is an object");
    assert_eq!(ad_group["kind"], "adset", "{ad_group}");
    assert_eq!(ad_group["platform"], "google", "{ad_group}");
    let (status, mapped) = w
        .tom(
            "PATCH",
            &format!("{OBJECTS}/{}", ad_group["id"].as_str().unwrap()),
            Some(json!({"campaign": summer})),
        )
        .await;
    assert_eq!(status, 200, "{mapped}");
    w.backfill().await;
    assert_eq!(
        w.imported_by_campaign().await,
        vec![
            ("Brand Search".to_owned(), "2026-10-18".to_owned(), 350),
            // The ad group's 5.00 moves out of Spring Launch (12.34 - 5.00 = 7.34).
            ("Spring Launch".to_owned(), "2026-10-18".to_owned(), 734),
            ("Spring Launch".to_owned(), "2026-10-19".to_owned(), 7),
            ("Summer Sale".to_owned(), "2026-10-18".to_owned(), 500),
        ]
    );
}

/// (c) Disabled, in maintenance and purged: the provider reads as not configured, connecting is
/// refused, no call is made (not even a token request), and the imported rows, the `ad_account`
/// rows and the connection stay; enabling brings the sync back.
#[tokio::test]
async fn a_plugin_that_is_off_makes_no_call_and_keeps_every_row() {
    let w = World::new().await;
    let _key = w.campaign_named("Spring Launch", "spring-launch").await;
    let account = w.connected().await;
    w.switch_on(&account).await;
    w.backfill().await;
    let imported = w.imported().await;
    assert_eq!(imported.len(), 2, "{imported:?}");
    for state in STATES {
        w.force_state(state).await;
        let before = calls(&w.google).await.len();
        assert!(!w.catalog_configured().await, "{state:?}");
        let (status, refused) = w.connect().await;
        assert_eq!(status, 409, "{state:?}: {refused}");
        assert_eq!(refused["reason"], "provider_not_configured", "{refused}");
        let (status, _) = w
            .maya(
                "POST",
                &format!("{ACCOUNTS}/{account}:resync"),
                Some(json!({})),
            )
            .await;
        assert!(status == 202 || status == 409, "{state:?}: {status}");
        w.poll().await;
        w.poll().await;
        assert_eq!(
            calls(&w.google).await.len(),
            before,
            "{state:?}: no external call while the plugin is off"
        );
        assert_eq!(w.imported().await, imported, "{state:?}");
        assert_eq!(
            w.count("SELECT count(*) FROM campaigns.ad_account").await,
            1,
            "{state:?}"
        );
        let (status, list) = w.maya("GET", LIST, None).await;
        assert_eq!(status, 200, "{list}");
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .any(|c| c["provider"] == PROVIDER),
            "{state:?}: the connection is still listed: {list}"
        );
        w.force_state(PluginState::Enabled).await;
        assert!(w.catalog_configured().await, "{state:?}");
    }
    let before = calls(&w.google).await.len();
    w.poll().await;
    assert!(
        calls(&w.google).await.len() > before,
        "enable brings the sync back"
    );
}

/// (d) The purge handler: a no-op, idempotent, and the Campaigns rows and the connection stay.
#[tokio::test]
async fn the_purge_is_an_idempotent_no_op_that_keeps_the_rows() {
    let w = World::new().await;
    let _key = w.campaign_named("Spring Launch", "spring-launch").await;
    let account = w.connected().await;
    w.switch_on(&account).await;
    w.backfill().await;
    let imported = w.imported().await;
    assert_eq!(imported.len(), 2);
    let tables = [
        "SELECT count(*) FROM campaigns.ad_account",
        "SELECT count(*) FROM campaigns.ad_spend_day",
        "SELECT count(*) FROM campaigns.platform_object",
        "SELECT count(*) FROM campaigns.import_run",
        "SELECT count(*) FROM integrations.connection WHERE provider = 'google_ads'",
        "SELECT count(*) FROM integrations.credential",
    ];
    let mut before = Vec::new();
    for sql in tables {
        before.push(w.count(sql).await);
    }
    assert!(before.iter().all(|n| *n > 0), "{before:?}");
    let plugins = &w.t().app.platform.plugins;
    let cx = admin(w.t());
    plugins.remove(&cx, PLUGIN).await.unwrap();
    plugins.purge(&cx, PLUGIN, PLUGIN).await.unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM plugins.plugin WHERE id = 'google-ads-connector' AND state = 'purged'")
            .await,
        1
    );
    let mut after = Vec::new();
    for sql in tables {
        after.push(w.count(sql).await);
    }
    assert_eq!(before, after, "the purge deletes nothing");
    assert_eq!(w.imported().await, imported);
    let handler = w
        .t()
        .app
        .platform
        .plugin_purges
        .get(PLUGIN)
        .expect("the connector registers a purge handler");
    for _ in 0..2 {
        handler
            .purge(wrapt_plugins_api::PurgeCtx {
                plugin: PLUGIN,
                cx: &cx,
            })
            .await
            .unwrap();
    }
    let mut again = Vec::new();
    for sql in tables {
        again.push(w.count(sql).await);
    }
    assert_eq!(before, again);
    let calls_before = calls(&w.google).await.len();
    w.poll().await;
    assert_eq!(calls(&w.google).await.len(), calls_before);
}

/// (f) The stream is owned by Campaigns: while Campaigns is off nothing is polled and the cursor
/// stays; on again, it runs.
#[tokio::test]
async fn the_stream_waits_while_campaigns_is_off_and_keeps_its_cursor() {
    let w = World::new().await;
    let _key = w.campaign_named("Spring Launch", "spring-launch").await;
    let _account = w.connected().await;
    let cursor = || async {
        sqlx::query_as::<_, (String, Option<Value>, Option<String>)>(
            "SELECT status, cursor, last_error FROM integrations.sync_cursor WHERE stream = 'google_ad_report_day'",
        )
        .fetch_one(w.t().test.admin())
        .await
        .unwrap()
    };
    let resting = cursor().await;
    assert_eq!(resting.0, "idle");
    assert!(resting.1.is_some(), "discovery left a resting cursor");
    let set = |state: &'static str| {
        let w = &w;
        async move {
            sqlx::query("UPDATE plugins.plugin SET state = $1 WHERE id = 'campaigns'")
                .bind(state)
                .execute(w.t().test.admin())
                .await
                .unwrap();
            w.t()
                .app
                .platform
                .plugin_gate
                .refresh(&w.t().app.platform.plugins)
                .await
                .unwrap();
        }
    };
    set("disabled").await;
    let before = calls(&w.google).await.len();
    w.poll().await;
    w.poll().await;
    assert_eq!(
        calls(&w.google).await.len(),
        before,
        "no call while Campaigns is off"
    );
    assert_eq!(
        cursor().await,
        resting,
        "the cursor is kept, nothing failed"
    );
    set("enabled").await;
    w.t().clock.advance(jiff::SignedDuration::from_secs(86_400));
    w.poll().await;
    assert!(
        calls(&w.google).await.len() > before,
        "the stream runs again"
    );
}
