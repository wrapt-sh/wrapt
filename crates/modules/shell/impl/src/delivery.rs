//! Notification delivery (plan D11): the [`DeliveryChannel`] trait with the in-app channel, and
//! the channels a type reaches for a user: the registry's defaults, overridden by the user's
//! `shell.notification_pref` rows, per class and then per type. In-app cannot be switched off.
//! The in-app channel notifies open screens. The email channels are sent by `crate::email`
//! (plan SV8c): an immediate email when the item is still unseen 15 minutes after it was created
//! and outside the person's quiet hours, and a digest; both read the channels through
//! [`channels_in`].

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::{Db, Tx};
use wrapt_realtime::broadcast::BroadcastMessage;
use wrapt_shell_api::events::INBOX_ITEM_CREATED;
use wrapt_shell_api::{Channel, InboxClass, ShellError};

use crate::inbox::internal;
use crate::notify::{PgPublisher, Publisher};
use crate::{SCHEMA, ShellDeps, ShellRegistry};

/// An Inbox item to be delivered: what a channel needs to know without the content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// The item.
    pub item_id: Uuid,
    /// Its registered type.
    pub type_id: String,
    /// Its class.
    pub class: InboxClass,
}

/// What a delivery did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delivered {
    /// How many items the channel took over.
    pub items: usize,
}

/// A delivery failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeliveryError {
    /// The channel is unavailable now; the caller retries.
    #[error("delivery failed for now: {0}")]
    Transient(String),
    /// The channel refuses these items; retrying will not help.
    #[error("delivery refused: {0}")]
    Rejected(String),
}

/// A way to reach a person: in the app, by email, by push.
#[async_trait]
pub trait DeliveryChannel: Send + Sync {
    /// Which channel this is.
    fn channel(&self) -> Channel;

    /// Delivers `items` to `user` on behalf of `cx`.
    ///
    /// # Errors
    /// [`DeliveryError::Transient`] when the channel is down, [`DeliveryError::Rejected`] when it
    /// will never take them.
    async fn deliver(
        &self,
        cx: &Ctx,
        user: UserId,
        items: &[Notice],
    ) -> Result<Delivered, DeliveryError>;
}

/// The in-app channel: a kind-only `user:me` notice, after which the client refetches its Inbox
/// (plan D9). One notice covers a whole batch.
pub struct InAppChannel {
    db: Db,
    publisher: Arc<dyn Publisher>,
}

impl std::fmt::Debug for InAppChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InAppChannel").finish_non_exhaustive()
    }
}

impl InAppChannel {
    /// A channel sending through `publisher`.
    #[must_use]
    pub fn new(db: Db, publisher: Arc<dyn Publisher>) -> Self {
        Self { db, publisher }
    }

    /// A channel sending through Postgres.
    #[must_use]
    pub fn pg(db: Db) -> Self {
        Self::new(db, Arc::new(PgPublisher))
    }
}

#[async_trait]
impl DeliveryChannel for InAppChannel {
    fn channel(&self) -> Channel {
        Channel::InApp
    }

    async fn deliver(
        &self,
        _cx: &Ctx,
        user: UserId,
        items: &[Notice],
    ) -> Result<Delivered, DeliveryError> {
        if items.is_empty() {
            return Ok(Delivered { items: 0 });
        }
        let notice = BroadcastMessage::User {
            user_id: user,
            kind: INBOX_ITEM_CREATED.to_owned(),
            reference: None,
            id: None,
            acl: None,
            entity_id: None,
        };
        self.publisher
            .publish(&self.db, &[notice])
            .await
            .map_err(|e| DeliveryError::Transient(e.to_string()))?;
        Ok(Delivered { items: items.len() })
    }
}

/// The channels a type reaches: `defaults`, then the user's class choices, then the user's
/// choices for the type itself. In-app is always among them; the result is in the channels'
/// declaration order.
#[must_use]
pub fn resolve_channels(
    defaults: &[Channel],
    class_prefs: &HashMap<Channel, bool>,
    type_prefs: &HashMap<Channel, bool>,
) -> Vec<Channel> {
    Channel::ALL
        .iter()
        .copied()
        .filter(|channel| {
            if *channel == Channel::InApp {
                return true;
            }
            type_prefs
                .get(channel)
                .or_else(|| class_prefs.get(channel))
                .copied()
                .unwrap_or_else(|| defaults.contains(channel))
        })
        .collect()
}

/// [`resolve_channels`] with the person's push opt-in (plan "Opt-in routing"): when
/// `push_enabled`, push joins every type unless the person has an explicit push choice for the
/// type or its class, which wins in both directions.
#[must_use]
pub fn resolve_channels_with_push(
    defaults: &[Channel],
    class_prefs: &HashMap<Channel, bool>,
    type_prefs: &HashMap<Channel, bool>,
    push_enabled: bool,
) -> Vec<Channel> {
    let mut channels = resolve_channels(defaults, class_prefs, type_prefs);
    let explicit =
        type_prefs.contains_key(&Channel::Push) || class_prefs.contains_key(&Channel::Push);
    if push_enabled && !explicit && !channels.contains(&Channel::Push) {
        channels.push(Channel::Push);
        channels.sort_by_key(|c| Channel::ALL.iter().position(|a| a == c));
    }
    channels
}

/// The channels `type_id` reaches for `user` now.
///
/// # Errors
/// [`ShellError::UnknownType`] for a type nobody registered; [`ShellError::Internal`] for a
/// storage failure.
pub async fn effective_channels(
    deps: &ShellDeps,
    user: UserId,
    type_id: &str,
) -> Result<Vec<Channel>, ShellError> {
    let cx = Ctx::system("shell.delivery", deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx).await.map_err(internal)?;
    let channels = channels_in(&mut tx, &deps.registry, user, type_id).await;
    tx.rollback().await.map_err(internal)?;
    channels
}

/// The transaction form of [`effective_channels`]: the channels `type_id` reaches for `user`,
/// read in `tx` so a decision and what follows from it see the same preferences.
///
/// # Errors
/// [`ShellError::UnknownType`] for a type nobody registered; [`ShellError::Internal`] for a
/// storage failure.
pub(crate) async fn channels_in(
    tx: &mut Tx,
    registry: &ShellRegistry,
    user: UserId,
    type_id: &str,
) -> Result<Vec<Channel>, ShellError> {
    let spec = registry
        .spec(type_id)
        .ok_or_else(|| ShellError::UnknownType(type_id.to_owned()))?;
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT type_or_class, channel, enabled FROM shell.notification_pref \
         WHERE user_id = $1 AND type_or_class = ANY($2)",
    )
    .bind(user.as_uuid())
    .bind(vec![type_id.to_owned(), spec.class.as_str().to_owned()])
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)?;
    let mut class_prefs = HashMap::new();
    let mut type_prefs = HashMap::new();
    for (key, channel, enabled) in rows {
        let Ok(channel) = channel.parse::<Channel>() else {
            continue;
        };
        if key == type_id {
            type_prefs.insert(channel, enabled);
        } else {
            class_prefs.insert(channel, enabled);
        }
    }
    let push_enabled = crate::push::push_enabled_in(tx, user).await?;
    Ok(resolve_channels_with_push(
        spec.default_channels,
        &class_prefs,
        &type_prefs,
        push_enabled,
    ))
}
