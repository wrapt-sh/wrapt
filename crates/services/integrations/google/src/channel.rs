//! Push channels (SV3b D8): `events.watch` after a run, renewal before expiry, `channels.stop`
//! for the replaced channel. A failure is logged and retried after an hour; polling continues.

use http::Method;
use jiff::SignedDuration;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::ConnCtx;

use crate::client::{Client, Surface, Via};
use crate::connector::GoogleConnector;
use crate::sync::{CALENDAR, Cursor, plus};

/// A channel is renewed when it expires within this long.
const RENEW_WITHIN: SignedDuration = SignedDuration::from_hours(48);
/// After a failed `events.watch` nothing is attempted for this long.
const RETRY_AFTER: SignedDuration = SignedDuration::from_hours(1);
/// The requested lifetime, in seconds (7 days).
const TTL: &str = "604800";

/// The registered channel, as stored in the cursor. Digests only: the secret and the address
/// never reach the cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Channel {
    pub id: String,
    pub resource_id: String,
    pub expires_at: Timestamp,
    pub secret_digest: String,
    pub address_digest: String,
}

/// The first 16 hex characters of the SHA-256 of `text`.
fn digest(text: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(text.as_bytes()).iter().take(8).fold(
        String::with_capacity(16),
        |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        },
    )
}

/// Creates or renews the channel when it is needed. Never fails the run.
pub(crate) async fn ensure(connector: &GoogleConnector, cx: &ConnCtx, state: &mut Cursor) {
    let settings = connector.settings();
    let Some(base) = &settings.push_base_url else {
        return;
    };
    if state.channel_retry_at.is_some_and(|at| at > cx.now) {
        return;
    }
    let endpoint = match cx.tokens.webhook().await {
        Ok(Some(endpoint)) => endpoint,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%error, "the webhook endpoint is unavailable; no push channel");
            return;
        }
    };
    let Some(secret) = endpoint.secret.as_ref() else {
        return;
    };
    let path = if endpoint.path.starts_with('/') {
        endpoint.path.clone()
    } else {
        format!("/{}", endpoint.path)
    };
    let address = format!("{}{path}", base.as_str().trim_end_matches('/'));
    let (secret_digest, address_digest) = (digest(secret.expose_secret()), digest(&address));
    let renew = state.channel.as_ref().is_none_or(|channel| {
        channel
            .expires_at
            .as_jiff()
            .duration_since(cx.now.as_jiff())
            < RENEW_WITHIN
            || channel.secret_digest != secret_digest
            || channel.address_digest != address_digest
    });
    if !renew {
        return;
    }
    let id = Uuid::new_v4().to_string();
    let body = json!({
        "id": id,
        "type": "web_hook",
        "address": address,
        "token": secret.expose_secret(),
        "params": {"ttl": TTL},
    });
    let via = Via {
        gate: cx.gate.as_ref(),
        now: cx.now,
    };
    let url = Client::url(
        &settings.api_base_url,
        &["calendar", "v3", "calendars", CALENDAR, "events", "watch"],
        &[],
    );
    let created = connector
        .client()
        .with_tokens(
            cx.tokens.as_ref(),
            via,
            Surface::Calendar,
            Method::POST,
            &url,
            Some(&body),
        )
        .await
        .and_then(|reply| reply.json::<Value>());
    let answer = match created {
        Ok(answer) => answer,
        Err(error) => {
            tracing::warn!(%error, "registering the Google push channel failed; retrying later");
            state.channel_retry_at = Some(plus(cx.now, RETRY_AFTER));
            return;
        }
    };
    let expires_at = answer
        .get("expiration")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .or_else(|| v.as_i64())
        })
        .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
        .map_or_else(
            || plus(cx.now, SignedDuration::from_secs(604_800)),
            Timestamp::from_jiff,
        );
    let new = Channel {
        id: answer
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_owned(),
        resource_id: answer
            .get("resourceId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        expires_at,
        secret_digest,
        address_digest,
    };
    let old = state.channel.replace(new);
    state.channel_retry_at = None;
    if let Some(old) = old {
        stop(connector, cx, &old).await;
    }
}

/// `channels.stop`, best effort.
async fn stop(connector: &GoogleConnector, cx: &ConnCtx, channel: &Channel) {
    let url = Client::url(
        &connector.settings().api_base_url,
        &["calendar", "v3", "channels", "stop"],
        &[],
    );
    let body = json!({"id": channel.id, "resourceId": channel.resource_id});
    let result = connector
        .client()
        .with_tokens(
            cx.tokens.as_ref(),
            Via {
                gate: cx.gate.as_ref(),
                now: cx.now,
            },
            Surface::Calendar,
            Method::POST,
            &url,
            Some(&body),
        )
        .await;
    if let Err(error) = result {
        tracing::warn!(%error, "stopping the replaced Google push channel failed");
    }
}
