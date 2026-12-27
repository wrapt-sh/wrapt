//! Web Push, the server's side that holds data (OS3f, ADR-0116): the instance's VAPID key
//! ([`keys`]), each person's browser subscriptions and the push preferences ([`store`]), and the
//! privacy-safe payload ([`payload`]). Sending and the HTTP API live elsewhere.

mod deliver;
mod keys;
mod payload;
mod send;
mod store;

pub use deliver::{
    PUSH_CONSUMER, PUSH_KIND, PUSH_QUEUE, WebPushChannel, push_consumer, push_job, push_queue_spec,
};
pub use keys::{Rotated, VapidKey, active_key, rotate};
pub(crate) use payload::notification_title_for;
pub use payload::{PayloadOutcome, PushPayload, payload_for};
pub use send::{
    BadEndpoint, CryptoError, MAX_ENDPOINT, MAX_PLAINTEXT, PushPolicy, PushSender, Resolver,
    SendOutcome, SystemResolver, address_allowed, encrypt, encrypt_with, validate_endpoint,
    vapid_authorization,
};
pub use store::{
    NewSubscription, PushError, SUBSCRIPTION_IDLE_DAYS, Subscription, Upserted, delete_by_id,
    get_subscription, list_subscriptions, push_enabled, push_title, record_success, remove,
    set_push_enabled, set_push_title, sweep_idle, upsert,
};
pub(crate) use store::{push_enabled_in, push_title_in};
