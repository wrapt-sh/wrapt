//! Contract tests against the real Zoom API (D12). They run only when
//! `WRAPT_ZOOM_CONTRACT_ACCOUNT_ID`, `WRAPT_ZOOM_CONTRACT_CLIENT_ID` and
//! `WRAPT_ZOOM_CONTRACT_CLIENT_SECRET` are all set (a Server-to-Server OAuth app); read-only
//! (a token, one page of users, one page of recent recordings); they print counts, never
//! content. Without the variables every test passes at once, so CI is unaffected.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use crate::support;

use std::sync::Arc;

use secrecy::SecretString;
use serde_json::json;
use support::Gate;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{ConnCtx, ConnectionInfo};
use wrapt_integrations_zoom::client::{Client, Via};
use wrapt_integrations_zoom::{ZoomConnector, ZoomSettings};

struct Live {
    account_id: String,
    client_id: String,
    client_secret: String,
}

fn live() -> Option<Live> {
    let get = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(account_id), Some(client_id), Some(client_secret)) = (
        get("WRAPT_ZOOM_CONTRACT_ACCOUNT_ID"),
        get("WRAPT_ZOOM_CONTRACT_CLIENT_ID"),
        get("WRAPT_ZOOM_CONTRACT_CLIENT_SECRET"),
    ) else {
        println!("skipped: the WRAPT_ZOOM_CONTRACT_* variables are not all set");
        return None;
    };
    Some(Live {
        account_id,
        client_id,
        client_secret,
    })
}

#[test]
fn contract_tests_skip_without_env() {
    // With no (or incomplete) credentials the live tests below return at once.
    let all_set = [
        "WRAPT_ZOOM_CONTRACT_ACCOUNT_ID",
        "WRAPT_ZOOM_CONTRACT_CLIENT_ID",
        "WRAPT_ZOOM_CONTRACT_CLIENT_SECRET",
    ]
    .iter()
    .all(|n| std::env::var(n).is_ok_and(|v| !v.is_empty()));
    assert_eq!(live().is_some(), all_set);
}

/// A token source that mints through the real connector once.
async fn conn_and_connector(live: &Live) -> (ConnCtx, Arc<ZoomConnector>) {
    let settings = ZoomSettings::new(
        live.account_id.clone(),
        live.client_id.clone(),
        SecretString::from(live.client_secret.clone()),
    );
    let connector = ZoomConnector::new(settings).unwrap();
    let gate = Arc::new(Gate::default());
    let now = SystemClock.now();
    let minted = connector.mint(&*gate, now).await.unwrap();
    println!("minted a token; {} scopes", minted.scopes.len());
    struct Fixed(SecretString);
    #[async_trait::async_trait]
    impl wrapt_integrations_api::sdk::TokenSource for Fixed {
        async fn access_token(
            &self,
        ) -> Result<SecretString, wrapt_integrations_api::sdk::ConnectorError> {
            Ok(self.0.clone())
        }
        async fn rejected(&self, _used: &SecretString) {}
    }
    let conn = ConnCtx {
        connection: ConnectionInfo {
            id: ConnectionId::new(),
            provider: "zoom".to_owned(),
            scope_kind: ScopeKind::Org,
            external_account_id: live.account_id.clone(),
            owner_user_id: None,
            status: Status::Active,
            config: json!({"account_id": live.account_id}),
            metadata: json!({}),
            granted_scopes: vec![],
        },
        tokens: Arc::new(Fixed(minted.token)),
        gate,
        now,
    };
    (conn, connector)
}

#[tokio::test]
async fn token_users_and_one_page_of_recordings_parse() {
    let Some(live) = live() else { return };
    let (conn, connector) = conn_and_connector(&live).await;
    let client = Client::new().unwrap();
    let via = Via::of(&connector.settings().base_url, &conn);
    let users = client.list_users(&via, None).await.unwrap();
    println!("{} users on the first page", users.users.len());
    let Some(first) = users.users.first() else {
        return;
    };
    let today = conn.now.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
    let from = today - jiff::Span::new().days(7);
    let page = client
        .list_recordings(&via, &first.id, &from.to_string(), &today.to_string(), None)
        .await
        .unwrap();
    println!(
        "{} recorded meetings in the last week for one user",
        page.meetings.len()
    );
}
