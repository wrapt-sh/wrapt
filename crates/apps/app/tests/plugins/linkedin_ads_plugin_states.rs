//! The LinkedIn Ads connector as an opt-in plugin through the composed app (CM6c, ADR-0108 as
//! amended, ADR-0115, plan "Plugin"): the same states as the Meta Ads connector's. The plugin has
//! no row on a fresh instance, so the provider is "not configured", connecting is refused, nothing
//! is polled and the fake LinkedIn API sees no call; an admin installs the official plugin (a row,
//! `enabled`, no code fetched) and then connects, switches an account on and syncs end to end
//! into Campaigns (the request Campaigns makes reaches the fake with the requested account and
//! dates, the items promote into `spend_entry` with `source = 'import'` once the campaign is
//! mapped); disabled, in maintenance and purged the provider is unavailable again, no external
//! call is made, the imported rows, the `ad_account` rows and the connections stay; the purge is
//! an idempotent no-op; the stream is owned by Campaigns, so it waits while Campaigns is off and
//! keeps its cursor. The real connector with the real integrations core: a pasted token that has
//! expired, with no refresh token and no app credentials, moves the connection to `needs_reauth`
//! and stops the stream. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use serde_json::{Value, json};
use support::integrations::{Api, master_key};
use support::{MAYA, TestApp, session_cx};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_app::plugin_gate::PluginGate;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsService};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const PLUGIN: &str = "linkedin-ads-connector";
const PROVIDER: &str = "linkedin_ads";
const CATALOG: &str = "/api/v1/integrations/catalog";
const LIST: &str = "/api/v1/integrations/connections";
const CONNECT: &str = "/api/v1/integrations/connections:connect";
const INSTALL: &str = "/api/v1/plugins:install";
const ACCOUNTS: &str = "/api/v1/campaigns/import/accounts";
const OBJECTS: &str = "/api/v1/campaigns/import/objects";
const TOKEN: &str = "AQX-fictional-token-0123456789";
const ACCOUNT: &str = "5100000009";
const CAMPAIGN_OBJECT: &str = "7100000001";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

/// The numbers of a Rest.li `dateRange` value, `(start:(year:Y,month:M,day:D),end:(...))`, as two
/// ISO dates.
fn restli_range(value: &str) -> Option<(String, String)> {
    let nums: Vec<u32> = value
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    let [y1, m1, d1, y2, m2, d2] = nums[..] else {
        return None;
    };
    Some((
        format!("{y1:04}-{m1:02}-{d1:02}"),
        format!("{y2:04}-{m2:02}-{d2:02}"),
    ))
}

fn side(day: &str) -> Value {
    let (y, rest) = day.split_once('-').unwrap();
    let (m, d) = rest.split_once('-').unwrap();
    json!({"year": y.parse::<u32>().unwrap(), "month": m.parse::<u32>().unwrap(),
        "day": d.parse::<u32>().unwrap()})
}

/// A fake LinkedIn Marketing API on loopback, shaped like the recorded fixtures of the connector's
/// tests, with the account of this test and days relative to the app clock (2026-10-20, so
/// yesterday is 2026-10-19). `adAnalytics` answers by the window asked for.
async fn fake_linkedin() -> MockServer {
    let server = MockServer::start().await;
    let account = json!({"id": ACCOUNT.parse::<u64>().unwrap(), "name": "Northwind Example US",
        "currency": "USD", "status": "ACTIVE", "type": "BUSINESS"});
    let mounts = [
        (
            "/rest/adAccounts".to_owned(),
            json!({"elements": [account.clone()], "metadata": {}}).to_string(),
        ),
        (format!("/rest/adAccounts/{ACCOUNT}"), account.to_string()),
        (
            format!("/rest/adAccounts/{ACCOUNT}/adCampaigns"),
            json!({"elements": [{"id": CAMPAIGN_OBJECT.parse::<u64>().unwrap(),
                "name": "Spring Launch", "status": "ACTIVE"}], "metadata": {}})
            .to_string(),
        ),
    ];
    for (p, body) in mounts {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/rest/adAnalytics"))
        .respond_with(|request: &wiremock::Request| {
            let query = |key: &str| {
                request
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default()
            };
            let (from, to) = restli_range(&query("dateRange")).unwrap_or_default();
            let pivot = json!([format!("urn:li:sponsoredCampaign:{CAMPAIGN_OBJECT}")]);
            let elements: Vec<Value> = if query("timeGranularity") == "ALL" {
                vec![
                    json!({"dateRange": {"start": side(&from), "end": side(&to)},
                    "pivotValues": pivot, "approximateMemberReach": 800}),
                ]
            } else {
                [("2026-10-18", "12.34"), ("2026-10-19", "0.07")]
                    .into_iter()
                    .filter(|(day, _)| *day >= from.as_str() && *day <= to.as_str())
                    .map(|(day, cost)| {
                        json!({"dateRange": {"start": side(day), "end": side(day)},
                            "pivotValues": pivot, "costInLocalCurrency": cost,
                            "impressions": 1000, "clicks": 20})
                    })
                    .collect()
            };
            ResponseTemplate::new(200).set_body_raw(
                json!({"paging": {"start": 0, "count": elements.len(), "links": []},
                    "elements": elements})
                .to_string(),
                "application/json",
            )
        })
        .mount(&server)
        .await;
    server
}

/// The `(path, query)` of every call the fake received.
async fn calls(linkedin: &MockServer) -> Vec<(String, String)> {
    linkedin
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| {
            assert_eq!(r.method.as_str(), "GET", "LinkedIn Ads is read-only");
            (
                r.url.path().to_owned(),
                r.url.query().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

struct World {
    api: Api,
    linkedin: MockServer,
}

impl World {
    /// The app with Campaigns switched on for everyone and the fake LinkedIn API behind the
    /// connector; the plugin is not installed.
    async fn new() -> Self {
        let linkedin = fake_linkedin().await;
        let api = Api::new(&[
            ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", &master_key()),
            (
                "WRAPT__INTEGRATIONS__LINKEDIN_ADS__BASE_URL",
                &linkedin.uri(),
            ),
            (
                "WRAPT__INTEGRATIONS__LINKEDIN_ADS__TOKEN_URL",
                &format!("{}/oauth/v2/accessToken", linkedin.uri()),
            ),
        ])
        .await;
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
        Self { api, linkedin }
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
            .expect("the connector is always listed in the catalog")["configured"]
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
        self.connect_expiring("2026-12-19T00:00:00Z").await
    }

    /// Connects with a pasted token that LinkedIn's token tool says expires at `expires`: with no
    /// app credentials on the server the connection needs the date (plan, "Tokens").
    async fn connect_expiring(&self, expires: &str) -> (u16, Value) {
        let body = json!({"provider": PROVIDER, "scope_kind": "org",
            "config": {"access_token_expires_at": expires},
            "secrets": {"access_token": TOKEN}});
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
    /// is 06:00 there; LinkedIn days are UTC and the app clock is 13:xx UTC), then polls until the history steps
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
        let (status, body) = self.install().await;
        assert!((200..300).contains(&status), "{body}");
        let (status, body) = self.connect().await;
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

    /// A campaign. LinkedIn gives no UTM values in this slice, so the imported campaign is mapped
    /// by hand (`map_object`).
    async fn campaign(&self) -> String {
        let (status, made) = self
            .tom(
                "POST",
                "/api/v1/campaigns",
                Some(json!({"name": "Spring Launch", "type": "webinar"})),
            )
            .await;
        assert_eq!(status, 201, "{made}");
        assert_eq!(made["slug"], "spring-launch", "{made}");
        made["key"].as_str().unwrap().to_owned()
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

    /// Maps the one unmapped LinkedIn campaign of the fake to `key` (the admin's decision in the
    /// queue); Campaigns promotes the staged days to spend.
    async fn map_object(&self, key: &str) {
        let (status, list) = self
            .maya("GET", &format!("{OBJECTS}?state=unmapped"), None)
            .await;
        assert_eq!(status, 200, "{list}");
        let items = list["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{list}");
        assert_eq!(items[0]["platform_object_id"], CAMPAIGN_OBJECT, "{list}");
        let id = items[0]["id"].as_str().unwrap().to_owned();
        let (status, mapped) = self
            .maya(
                "PATCH",
                &format!("{OBJECTS}/{id}"),
                Some(json!({"campaign": key})),
            )
            .await;
        assert_eq!(status, 200, "{mapped}");
        self.drain().await;
    }

    async fn connection_status(&self) -> String {
        sqlx::query_scalar(
            "SELECT status FROM integrations.connection WHERE provider = 'linkedin_ads'",
        )
        .fetch_one(self.t().test.admin())
        .await
        .unwrap()
    }
}

/// The opt-in connector is inactive without a row and follows its state row once there (D11).
#[test]
fn the_linkedin_provider_is_inactive_without_a_row_and_follows_its_state() {
    let gate = PluginGate::new();
    assert!(!gate.module_enabled("linkedin_ads"));
    assert!(!gate.name_enabled("linkedin_ads.x"));
    gate.set(PLUGIN, PluginState::Enabled);
    assert!(gate.module_enabled("linkedin_ads"));
    gate.set(PLUGIN, PluginState::Disabled);
    assert!(!gate.module_enabled("linkedin_ads"));
}

/// (a) A fresh instance: no row, the provider is listed but not configured, connecting is
/// refused, the poll does nothing, and the fake LinkedIn API sees no call. Campaigns works as before
/// with no ad account and no connection.
#[tokio::test]
async fn a_fresh_instance_has_no_connector_and_makes_no_external_call() {
    let w = World::new().await;
    assert_eq!(
        w.count("SELECT count(*) FROM plugins.plugin WHERE id = 'linkedin-ads-connector'")
            .await,
        0,
        "no row is seeded"
    );
    assert!(!w.catalog_configured().await);
    let (status, refused) = w.connect().await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["reason"], "provider_not_configured", "{refused}");
    assert_eq!(
        w.count("SELECT count(*) FROM integrations.connection WHERE provider = 'linkedin_ads'")
            .await,
        0
    );
    w.poll().await;
    w.poll().await;
    assert!(
        calls(&w.linkedin).await.is_empty(),
        "no call to the platform"
    );
    // Campaigns without a connector: the account list is empty and spend routes behave as before.
    let (status, accounts) = w.maya("GET", ACCOUNTS, None).await;
    assert_eq!(status, 200, "{accounts}");
    assert!(accounts["items"].as_array().unwrap().is_empty());
    let key = w.campaign().await;
    let (status, entry) = w
        .tom(
            "POST",
            &format!("/api/v1/campaigns/{key}/spend"),
            Some(json!({"date": "2026-10-12",
                "amount": {"amount_minor": 125_000, "currency": "USD"}, "channel": "linkedin"})),
        )
        .await;
    assert_eq!(status, 201, "{entry}");
    // Disabling or purging a plugin that was never installed is not found, and nothing appears.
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
    assert!(calls(&w.linkedin).await.is_empty());
}

/// (b) The admin installs the official plugin; it is `enabled`; connect, discovery, switching the
/// account on and the sync reach the fake with the requested account and dates; the campaign is
/// mapped by hand (no UTM values in this slice) and its days promote into `spend_entry` with
/// `source = 'import'`; reach is read for the mapped campaign.
#[tokio::test]
async fn an_installed_plugin_connects_and_syncs_end_to_end_into_campaigns() {
    let w = World::new().await;
    let key = w.campaign().await;
    assert!(!w.catalog_configured().await);
    let (status, body) = w.install().await;
    assert!((200..300).contains(&status), "{body}");
    assert_eq!(body["outcome"], "installed", "{body}");
    assert_eq!(body["plugin"]["state"], "enabled", "{body}");
    assert_eq!(
        w.count("SELECT count(*) FROM plugins.plugin WHERE id = 'linkedin-ads-connector' AND state = 'enabled'")
            .await,
        1
    );
    assert!(w.catalog_configured().await);
    let (status, body) = w.connect().await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "active", "{body}");

    // The first poll reads discovery only: Campaigns has no active account yet, so no analytics.
    w.drain().await;
    w.poll().await;
    let seen = calls(&w.linkedin).await;
    assert!(
        seen.iter().any(|(p, _)| p == "/rest/adAccounts"),
        "{seen:?}"
    );
    assert!(
        !seen.iter().any(|(p, _)| p == "/rest/adAnalytics"),
        "an account that is off is never read: {seen:?}"
    );
    let (status, accounts) = w.maya("GET", ACCOUNTS, None).await;
    assert_eq!(status, 200, "{accounts}");
    let account = &accounts["items"][0];
    assert_eq!(account["platform_account_id"], ACCOUNT, "{accounts}");
    assert_eq!(account["status"], "off");
    assert_eq!(account["currency"], "USD");
    assert_eq!(account["timezone"], "UTC", "LinkedIn reports days in UTC");
    let id = account["id"].as_str().unwrap().to_owned();

    // The admin switches it on; the next poll hands Campaigns' request to the fake.
    let (status, on) = w
        .maya(
            "PATCH",
            &format!("{ACCOUNTS}/{id}"),
            Some(json!({"status": "on"})),
        )
        .await;
    assert_eq!(status, 200, "{on}");
    assert_eq!(on["status"], "active", "{on}");
    w.backfill().await;
    let seen = calls(&w.linkedin).await;
    let analytics: Vec<&(String, String)> = seen
        .iter()
        .filter(|(p, q)| p == "/rest/adAnalytics" && q.contains("timeGranularity=DAILY"))
        .collect();
    assert!(
        !analytics.is_empty(),
        "the requested account is read: {seen:?}"
    );
    assert!(
        analytics.iter().all(
            |(_, q)| q.contains(&format!("sponsoredAccount%3A{ACCOUNT}"))
                || q.contains(&format!("sponsoredAccount:{ACCOUNT}"))
        ),
        "only the requested account is read: {analytics:?}"
    );
    assert!(
        analytics
            .iter()
            .any(|(_, q)| q.contains("day%3A19") || q.contains("day:19")),
        "the history is read up to yesterday of the app clock: {analytics:?}"
    );
    assert!(
        w.imported().await.is_empty(),
        "the unmapped campaign promotes nothing yet"
    );
    w.map_object(&key).await;
    w.backfill().await;
    assert_eq!(
        w.imported().await,
        vec![
            ("2026-10-18".to_owned(), 1234, "import".to_owned()),
            ("2026-10-19".to_owned(), 7, "import".to_owned()),
        ],
        "the days promote into the mapped campaign {key}"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.spend_entry e JOIN campaigns.campaign c ON c.id = e.campaign_id WHERE e.source = 'import' AND c.number = 1")
            .await,
        2
    );

    // A resync reaches the fake again with the account and the dates asked for.
    let before = calls(&w.linkedin).await.len();
    let (status, run) = w
        .maya(
            "POST",
            &format!("{ACCOUNTS}/{id}:resync"),
            Some(json!({"from": "2026-10-10", "to": "2026-10-19"})),
        )
        .await;
    assert_eq!(status, 202, "{run}");
    w.poll().await;
    let after = calls(&w.linkedin).await;
    assert!(after.len() > before, "the resync was read");
    assert!(
        after[before..].iter().any(|(p, q)| p == "/rest/adAnalytics"
            && q.contains("DAILY")
            && (q.contains("day%3A10") || q.contains("day:10"))),
        "{:?}",
        &after[before..]
    );
}

/// (c) Disabled, in maintenance and purged: the provider reads as not configured, connecting is
/// refused, the stream makes no call, and the imported rows, the `ad_account` rows and the
/// connection stay; enabling brings the sync back.
#[tokio::test]
async fn a_plugin_that_is_off_makes_no_call_and_keeps_every_row() {
    let w = World::new().await;
    let key = w.campaign().await;
    let account = w.connected().await;
    let (status, _) = w
        .maya(
            "PATCH",
            &format!("{ACCOUNTS}/{account}"),
            Some(json!({"status": "on"})),
        )
        .await;
    assert_eq!(status, 200);
    w.backfill().await;
    w.map_object(&key).await;
    w.backfill().await;
    let imported = w.imported().await;
    assert_eq!(imported.len(), 2, "{imported:?}");

    for state in STATES {
        w.force_state(state).await;
        let before = calls(&w.linkedin).await.len();
        assert!(!w.catalog_configured().await, "{state:?}");
        let (status, refused) = w.connect().await;
        assert_eq!(status, 409, "{state:?}: {refused}");
        assert_eq!(refused["reason"], "provider_not_configured", "{refused}");
        // A resync request waits; the poll makes no call.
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
            calls(&w.linkedin).await.len(),
            before,
            "{state:?}: no external call while the plugin is off"
        );
        // Everything stays: imported rows, the account, the connection (listed and readable).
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
        let (status, accounts) = w.maya("GET", ACCOUNTS, None).await;
        assert_eq!(status, 200, "{state:?}: {accounts}");
        assert_eq!(accounts["items"].as_array().unwrap().len(), 1);
        w.force_state(PluginState::Enabled).await;
        assert!(w.catalog_configured().await, "{state:?}");
    }
    // Enabled again: the waiting request is read.
    let before = calls(&w.linkedin).await.len();
    w.poll().await;
    assert!(
        calls(&w.linkedin).await.len() > before,
        "enable brings the sync back"
    );
}

/// (d) The purge handler: a no-op, idempotent, and the Campaigns rows and the connection stay.
#[tokio::test]
async fn the_purge_is_an_idempotent_no_op_that_keeps_the_rows() {
    let w = World::new().await;
    let key = w.campaign().await;
    let account = w.connected().await;
    w.maya(
        "PATCH",
        &format!("{ACCOUNTS}/{account}"),
        Some(json!({"status": "on"})),
    )
    .await;
    w.backfill().await;
    w.map_object(&key).await;
    w.backfill().await;
    let imported = w.imported().await;
    assert_eq!(imported.len(), 2);
    let tables = [
        "SELECT count(*) FROM campaigns.ad_account",
        "SELECT count(*) FROM campaigns.ad_spend_day",
        "SELECT count(*) FROM campaigns.platform_object",
        "SELECT count(*) FROM campaigns.import_run",
        "SELECT count(*) FROM integrations.connection WHERE provider = 'linkedin_ads'",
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
        w.count("SELECT count(*) FROM plugins.plugin WHERE id = 'linkedin-ads-connector' AND state = 'purged'")
            .await,
        1
    );
    let mut after = Vec::new();
    for sql in tables {
        after.push(w.count(sql).await);
    }
    assert_eq!(before, after, "the purge deletes nothing");
    assert_eq!(w.imported().await, imported);
    // Running the handler again changes nothing.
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
    // Purged: nothing is read.
    let calls_before = calls(&w.linkedin).await.len();
    w.poll().await;
    assert_eq!(calls(&w.linkedin).await.len(), calls_before);
}

/// (f) The stream is owned by Campaigns: while Campaigns is off the stream is not polled, no call
/// is made, the cursor stays and nothing is marked failed; Campaigns on again, it runs.
#[tokio::test]
async fn the_stream_waits_while_campaigns_is_off_and_keeps_its_cursor() {
    let w = World::new().await;
    let _key = w.campaign().await;
    let _account = w.connected().await;
    let cursor = || async {
        sqlx::query_as::<_, (String, Option<Value>, Option<String>)>(
            "SELECT status, cursor, last_error FROM integrations.sync_cursor WHERE stream = 'linkedin_ad_report_day'",
        )
        .fetch_one(w.t().test.admin())
        .await
        .unwrap()
    };
    let resting = cursor().await;
    assert_eq!(resting.0, "idle");
    assert!(resting.1.is_some(), "discovery left a resting cursor");
    sqlx::query("UPDATE plugins.plugin SET state = 'disabled' WHERE id = 'campaigns'")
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
    let before = calls(&w.linkedin).await.len();
    w.poll().await;
    w.poll().await;
    assert_eq!(
        calls(&w.linkedin).await.len(),
        before,
        "no call while Campaigns is off"
    );
    assert_eq!(
        cursor().await,
        resting,
        "the cursor is kept and nothing failed"
    );
    sqlx::query("UPDATE plugins.plugin SET state = 'enabled' WHERE id = 'campaigns'")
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
    // A day later (the discovery is once a day) the stream runs again.
    w.t().clock.advance(jiff::SignedDuration::from_secs(86_400));
    w.poll().await;
    assert!(
        calls(&w.linkedin).await.len() > before,
        "the stream runs again"
    );
}

/// The real connector with the real integrations core: the admin pasted an access token that
/// LinkedIn says expires on 2026-10-25 and no refresh token, and the server holds no app
/// credentials. Before that date the stream runs; once the clock passes it the core asks the
/// connector's refresher, which answers `token_expired`, so the connection is `needs_reauth`, the
/// stream stops and the fake sees no further call.
#[tokio::test]
async fn an_expired_token_with_nothing_to_refresh_it_with_needs_reauth() {
    let w = World::new().await;
    let _key = w.campaign().await;
    let (status, body) = w.install().await;
    assert!((200..300).contains(&status), "{body}");
    let (status, body) = w.connect_expiring("2026-10-25T00:00:00Z").await;
    assert_eq!(status, 200, "{body}");
    w.drain().await;
    w.poll().await;
    assert_eq!(w.connection_status().await, "active");
    let before = calls(&w.linkedin).await.len();
    assert!(before > 0, "discovery read the account list");
    // Six days later the token has expired.
    w.t()
        .clock
        .advance(jiff::SignedDuration::from_secs(6 * 86_400));
    w.poll().await;
    w.poll().await;
    assert_eq!(w.connection_status().await, "needs_reauth");
    assert_eq!(
        calls(&w.linkedin).await.len(),
        before,
        "an expired token is never sent"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM integrations.connection WHERE provider = 'linkedin_ads'")
            .await,
        1,
        "the connection stays for the admin to reconnect"
    );
}
