//! Push deliveries (SV3b D11): the channel token is compared with every active webhook secret in
//! constant time; a notification only says "something changed", so `handle` asks for a sync.

use std::collections::BTreeMap;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use subtle::ConstantTimeEq;
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnectorError, Delivery, Handled, LifecycleChange, RawRequest, StoredDelivery,
    Verified, VerifyError, WebhookSource,
};

use crate::connector::{GoogleConnector, STREAM};

const CHANNEL_ID: &str = "x-goog-channel-id";
const RESOURCE_STATE: &str = "x-goog-resource-state";
const MESSAGE_NUMBER: &str = "x-goog-message-number";
const RESOURCE_ID: &str = "x-goog-resource-id";
const CHANNEL_TOKEN: &str = "x-goog-channel-token";

fn header<'a>(req: &'a RawRequest, name: &'static str) -> Option<&'a str> {
    req.headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn required<'a>(req: &'a RawRequest, name: &'static str) -> Result<&'a str, VerifyError> {
    header(req, name).ok_or_else(|| VerifyError::Malformed(format!("missing header `{name}`")))
}

#[async_trait]
impl WebhookSource for GoogleConnector {
    fn verify(&self, req: &RawRequest, secrets: &[SecretString]) -> Result<Verified, VerifyError> {
        let channel = required(req, CHANNEL_ID)?;
        let state = required(req, RESOURCE_STATE)?.to_ascii_lowercase();
        let message = required(req, MESSAGE_NUMBER)?;
        let provided = header(req, CHANNEL_TOKEN).unwrap_or_default();
        // Every secret is checked, none exits early (rotation keeps old ones active).
        let mut matched = 0_u8;
        for secret in secrets {
            matched |= secret
                .expose_secret()
                .as_bytes()
                .ct_eq(provided.as_bytes())
                .unwrap_u8();
        }
        if provided.is_empty() || matched != 1 {
            return Err(VerifyError::BadSignature);
        }
        let resource_id = header(req, RESOURCE_ID).unwrap_or(channel);
        let mut headers = BTreeMap::new();
        headers.insert(CHANNEL_ID.to_owned(), channel.to_owned());
        headers.insert(RESOURCE_STATE.to_owned(), state.clone());
        headers.insert(MESSAGE_NUMBER.to_owned(), message.to_owned());
        headers.insert(RESOURCE_ID.to_owned(), resource_id.to_owned());
        Ok(Verified::Delivery(Delivery {
            dedupe_key: format!("{channel}:{message}"),
            event_type: format!("calendar.{state}"),
            resource_id: resource_id.to_owned(),
            account_id: None,
            headers,
            payload: json!({}),
        }))
    }

    async fn handle(&self, _cx: &ConnCtx, d: &StoredDelivery) -> Result<Handled, ConnectorError> {
        Ok(match d.event_type.as_str() {
            "calendar.sync" => Handled::Ignored("sync"),
            "calendar.exists" | "calendar.not_exists" => {
                Handled::Lifecycle(vec![LifecycleChange::Sync {
                    stream: STREAM.to_owned(),
                }])
            }
            _ => Handled::Ignored("unsupported_state"),
        })
    }
}
