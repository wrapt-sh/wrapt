//! The reconnect list of a moved server (OV4g plan D6, reviews M7 and M8): what still holds the
//! old address after a move, each item with its fix, and where the paired runners stand.
//!
//! The new server cannot compute the list alone: the source's file settings and its provider
//! tests do not move. So the source puts a sanitised **origin inventory** in the bundle manifest
//! ([`Platform::origin_inventory`]) and the new server composes it with its own configuration
//! ([`compose`]): an item only the new server configures is not listed, and an item the source
//! had but this server lacks is `not_configured_here`.

use std::collections::BTreeSet;

use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_identity::IdentityError;
use wrapt_identity::provider_check::{CheckStatus, ProviderCallback, ProviderCheck};
use wrapt_integrations_api::IntegrationsService as _;
use wrapt_integrations_api::dto::{OriginBinding, OriginBindingKind};
use wrapt_relocation::reconnect::{
    CommittedMove, DoneItem, committed_move, mark_reconnect_done, passed_provider_tests,
    reconnect_done,
};
use wrapt_relocation_api::{InventoryBinding, InventorySignIn, OriginInventoryV1};
use wrapt_threads_api::{RunnerFollowState, ThreadsError};

use crate::Platform;

/// How long after the commit the list is answered.
pub const LIST_DAYS: i64 = 30;

/// What kind of registration an item is.
#[derive(Serialize, ToSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ReconnectKind {
    /// A sign-in provider's callback address.
    SignIn,
    /// An integration's OAuth app redirect address.
    OauthApp,
    /// A webhook address at a provider.
    Webhook,
    /// Google Calendar's push address.
    Push,
}

/// Where an item stands.
#[derive(Serialize, ToSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ReconnectState {
    /// The registration still holds the old address.
    NeedsFix,
    /// Fixed (tested at the new address, or marked fixed by an administrator).
    Done,
    /// This server keeps it right by itself.
    Automatic,
    /// The source had it configured and this server does not.
    NotConfiguredHere,
}

/// What the administrator does about an item.
#[derive(Serialize, ToSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ReconnectFix {
    /// Add the new address at the provider, then test it here.
    Test,
    /// Change the address at the provider, then mark it fixed.
    MarkFixed,
    /// Change this server's settings and restart it.
    Settings,
}

/// One registration that held the old address.
#[derive(Serialize, ToSchema, Clone, Debug, PartialEq, Eq)]
pub struct MoveReconnectItem {
    /// A stable key: `sign_in:<id>`, `oauth:<provider>`, `webhook:<connection>`, `push:google`.
    pub key: String,
    /// What kind of registration it is.
    pub kind: ReconnectKind,
    /// The provider's id.
    pub provider: String,
    /// The provider's name.
    pub name: String,
    /// What holds the address, in plain words.
    pub holds: String,
    /// The old address (empty for a webhook or a push address, which are not Wrapt's own).
    pub old_url: Option<String>,
    /// The new address.
    pub new_url: Option<String>,
    /// Where it stands.
    pub state: ReconnectState,
    /// What to do about it.
    pub fix: ReconnectFix,
    /// Why the last test of this provider at the new address failed, in plain words.
    pub detail: Option<String>,
    /// A webhook's path with its endpoint token; for administrators only (this view is), never
    /// logged.
    pub webhook_path: Option<String>,
}

/// Where a paired runner stands after the move.
#[derive(Serialize, ToSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum MoveRunnerState {
    /// The link is up.
    Connected,
    /// Waiting for the runner to dial in or to learn the new address.
    Waiting,
    /// The link is down.
    Unreachable,
    /// The runner's computer cannot reach this server without a relay.
    NeedsRelay,
}

/// One paired runner and whether it followed.
#[derive(Serialize, ToSchema, Clone, Debug, PartialEq, Eq)]
pub struct MoveRunnerFollowView {
    /// The runner's name.
    pub name: String,
    /// `runner_dials` or `wrapt_dials`, empty when the pairing has no link direction.
    pub direction: String,
    /// Where it stands.
    pub state: MoveRunnerState,
    /// Wrapt runs on this runner's machine (a paired machine that became Wrapt's home).
    pub this_machine: bool,
}

/// The reconnect list.
#[derive(Serialize, ToSchema, Clone, Debug, PartialEq, Eq, Default)]
pub struct MoveReconnectView {
    /// The old address; null on a server that never received a move.
    pub moved_from: Option<String>,
    /// When the move committed here (RFC 3339).
    pub moved_at: Option<String>,
    /// What still holds the old address.
    pub items: Vec<MoveReconnectItem>,
    /// The paired runners.
    pub runners: Vec<MoveRunnerFollowView>,
}

/// What [`compose`] reads.
pub struct ComposeInput<'a> {
    /// The old address.
    pub old_origin: &'a str,
    /// This server's address.
    pub new_origin: &'a str,
    /// The bundle's inventory.
    pub inventory: &'a OriginInventoryV1,
    /// This server's sign-in providers.
    pub providers: &'a [ProviderCallback],
    /// The provider checks run here.
    pub checks: &'a [ProviderCheck],
    /// This server's registrations at providers.
    pub bindings: &'a [OriginBinding],
    /// Items marked fixed.
    pub done: &'a [DoneItem],
}

fn url(origin: &str, path: &str) -> String {
    format!("{}{path}", origin.trim_end_matches('/'))
}

/// The items of the list: the bundle's inventory composed with this server's own configuration.
#[must_use]
pub fn compose(input: &ComposeInput<'_>) -> Vec<MoveReconnectItem> {
    let marked: BTreeSet<&str> = input.done.iter().map(|d| d.item.as_str()).collect();
    let mut items = Vec::new();
    for entry in input.inventory.sign_in.iter().filter(|p| p.configured) {
        items.push(sign_in_item(input, entry, &marked));
    }
    // A webhook exists because its connection does, whether or not the source still had the
    // provider's app configured; an OAuth app or a push address holds the address only while the
    // source had it configured.
    for entry in input
        .inventory
        .integrations
        .iter()
        .filter(|b| b.configured || b.kind == "webhook")
    {
        items.extend(binding_item(input, entry, &marked));
    }
    items
}

fn sign_in_item(
    input: &ComposeInput<'_>,
    entry: &InventorySignIn,
    marked: &BTreeSet<&str>,
) -> MoveReconnectItem {
    let key = format!("sign_in:{}", entry.id);
    let here = input
        .providers
        .iter()
        .find(|p| p.slug == entry.slug && p.enabled);
    let checked = here.is_some_and(|p| {
        input.checks.iter().any(|c| {
            c.provider_id == p.id
                && c.status == CheckStatus::Passed
                && c.origin.trim_end_matches('/') == input.new_origin.trim_end_matches('/')
        })
    });
    let detail = here.and_then(|p| {
        input
            .checks
            .iter()
            .find(|c| {
                c.provider_id == p.id
                    && c.status == CheckStatus::Failed
                    && c.origin.trim_end_matches('/') == input.new_origin.trim_end_matches('/')
            })
            .and_then(|c| c.reason.clone())
    });
    let (state, fix) = if entry.tested_at_new_origin || checked || marked.contains(key.as_str()) {
        (ReconnectState::Done, ReconnectFix::Test)
    } else if here.is_none() {
        (ReconnectState::NotConfiguredHere, ReconnectFix::Settings)
    } else {
        (ReconnectState::NeedsFix, ReconnectFix::Test)
    };
    MoveReconnectItem {
        key,
        kind: ReconnectKind::SignIn,
        provider: entry.slug.clone(),
        name: entry.name.clone(),
        holds: format!("The sign-in callback address in {}'s console", entry.name),
        old_url: Some(url(input.old_origin, &entry.callback_path)),
        new_url: Some(url(input.new_origin, &entry.callback_path)),
        state,
        fix,
        detail: detail.filter(|_| state != ReconnectState::Done),
        webhook_path: None,
    }
}

fn binding_item(
    input: &ComposeInput<'_>,
    entry: &InventoryBinding,
    marked: &BTreeSet<&str>,
) -> Option<MoveReconnectItem> {
    let here = |kind: OriginBindingKind| {
        input
            .bindings
            .iter()
            .find(|b| b.provider == entry.provider && b.kind == kind)
    };
    match entry.kind.as_str() {
        "oauth_redirect" => {
            let key = format!("oauth:{}", entry.provider);
            let configured = here(OriginBindingKind::OauthRedirect).is_some_and(|b| b.configured);
            let (state, fix) = if !configured {
                (ReconnectState::NotConfiguredHere, ReconnectFix::Settings)
            } else if marked.contains(key.as_str()) {
                (ReconnectState::Done, ReconnectFix::MarkFixed)
            } else {
                (ReconnectState::NeedsFix, ReconnectFix::MarkFixed)
            };
            Some(MoveReconnectItem {
                key,
                kind: ReconnectKind::OauthApp,
                provider: entry.provider.clone(),
                name: entry.name.clone(),
                holds: format!("The redirect address of the {} OAuth app", entry.name),
                old_url: Some(url(input.old_origin, &entry.path)),
                new_url: Some(url(input.new_origin, &entry.path)),
                state,
                fix,
                detail: None,
                webhook_path: None,
            })
        }
        "webhook" => {
            let connection = entry.connection.as_deref()?;
            // The connection may have been removed since the move: nothing to change then.
            let live = input.bindings.iter().find(|b| {
                b.kind == OriginBindingKind::Webhook
                    && b.connection
                        .is_some_and(|c| c.as_uuid().to_string() == connection)
            })?;
            let key = format!("webhook:{connection}");
            let state = if marked.contains(key.as_str()) {
                ReconnectState::Done
            } else {
                ReconnectState::NeedsFix
            };
            Some(MoveReconnectItem {
                key,
                kind: ReconnectKind::Webhook,
                provider: entry.provider.clone(),
                name: entry.name.clone(),
                holds: format!(
                    "The webhook address registered at {}, at your hooks address",
                    entry.name
                ),
                old_url: None,
                new_url: None,
                state,
                fix: ReconnectFix::MarkFixed,
                detail: None,
                webhook_path: live.webhook_path.clone(),
            })
        }
        "push" => {
            let key = format!("push:{}", entry.provider);
            let automatic = here(OriginBindingKind::Push).is_some_and(|b| b.configured);
            let (state, fix) = if automatic {
                (ReconnectState::Automatic, ReconnectFix::Settings)
            } else if marked.contains(key.as_str()) {
                (ReconnectState::Done, ReconnectFix::Settings)
            } else {
                (ReconnectState::NeedsFix, ReconnectFix::Settings)
            };
            Some(MoveReconnectItem {
                key,
                kind: ReconnectKind::Push,
                provider: entry.provider.clone(),
                name: entry.name.clone(),
                holds: format!("The push address {} sends calendar changes to", entry.name),
                old_url: None,
                new_url: None,
                state,
                fix,
                detail: None,
                webhook_path: None,
            })
        }
        _ => None,
    }
}

/// Why a reconnect call could not be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReconnectError {
    /// There is no such item, or it is not a sign-in provider that can be tested.
    #[error("no such item")]
    NotFound,
    /// The provider is not configured here, so nothing can be tested.
    #[error("not configured here")]
    NotTestable,
    /// Only an administrator may.
    #[error("refused")]
    Refused,
    /// A service did not answer.
    #[error("a service did not answer")]
    Unavailable,
}

fn unavailable(error: impl std::fmt::Display) -> ReconnectError {
    tracing::warn!(%error, "the reconnect list could not be read");
    ReconnectError::Unavailable
}

impl Platform {
    fn new_origin_text(&self) -> String {
        self.identity
            .config()
            .public_origin
            .as_str()
            .trim_end_matches('/')
            .to_owned()
    }

    /// The origin inventory of the bundle the source is writing for `attempt` (OV4g plan D6,
    /// review M7): the sign-in providers and the integration registrations that hold this
    /// server's address, with whether each passed its test at the new address. No secret, no
    /// client id, no webhook token.
    ///
    /// # Errors
    /// [`ReconnectError::Unavailable`] when identity, integrations or the attempt cannot be read.
    pub(crate) async fn origin_inventory(
        &self,
        cx: &Ctx,
        attempt: Uuid,
        new_origin: Option<&str>,
    ) -> Result<OriginInventoryV1, ReconnectError> {
        let passed = match new_origin {
            Some(origin) => passed_provider_tests(&self.db, cx, attempt, origin)
                .await
                .map_err(unavailable)?,
            None => Vec::new(),
        };
        let sign_in = self
            .identity
            .providers_with_callbacks(cx)
            .await
            .map_err(unavailable)?
            .into_iter()
            .map(|p| InventorySignIn {
                id: p.id.to_string(),
                kind: if p.callback_path == "/auth/callback" {
                    "google"
                } else {
                    "oidc"
                }
                .to_owned(),
                slug: p.slug,
                name: p.display_name,
                callback_path: p.callback_path,
                configured: p.enabled,
                tested_at_new_origin: passed.contains(&p.id),
            })
            .collect();
        let integrations = self
            .integrations
            .origin_bindings(cx)
            .await
            .map_err(unavailable)?
            .into_iter()
            .map(|b| InventoryBinding {
                provider: b.provider,
                name: b.name,
                kind: match b.kind {
                    OriginBindingKind::OauthRedirect => "oauth_redirect",
                    OriginBindingKind::Webhook => "webhook",
                    OriginBindingKind::Push => "push",
                }
                .to_owned(),
                path: b.path,
                connections: b.connections,
                configured: b.configured,
                connection: b.connection.map(|c| c.as_uuid().to_string()),
            })
            .collect();
        Ok(OriginInventoryV1 {
            sign_in,
            integrations,
        })
    }

    async fn committed_in_window(&self, cx: &Ctx) -> Result<Option<CommittedMove>, ReconnectError> {
        let moved = committed_move(&self.db, &self.clock)
            .await
            .map_err(unavailable)?;
        let window = jiff::SignedDuration::from_hours(24 * LIST_DAYS);
        let now: Timestamp = cx.now();
        Ok(moved.filter(|m| now.as_jiff() < m.committed_at.as_jiff() + window))
    }

    /// The reconnect list on the new server (OV4g plan D6). Empty on a server that never
    /// received a committed move, and 30 days after the commit.
    ///
    /// # Errors
    /// [`ReconnectError::Refused`] for anyone but an admin; [`ReconnectError::Unavailable`].
    pub async fn move_reconnect(&self, cx: &Ctx) -> Result<MoveReconnectView, ReconnectError> {
        wrapt_authz::require_admin(cx.principal()).map_err(|_| ReconnectError::Refused)?;
        let Some(moved) = self.committed_in_window(cx).await? else {
            return Ok(MoveReconnectView::default());
        };
        let new_origin = self.new_origin_text();
        let items = match moved
            .manifest
            .as_ref()
            .and_then(|m| m.origin_inventory.as_ref())
        {
            Some(inventory) => {
                let providers = self
                    .identity
                    .providers_with_callbacks(cx)
                    .await
                    .map_err(unavailable)?;
                let checks = self
                    .identity
                    .provider_checks(cx)
                    .await
                    .map_err(unavailable)?;
                let bindings = self
                    .integrations
                    .origin_bindings(cx)
                    .await
                    .map_err(unavailable)?;
                let done = reconnect_done(&self.db, cx).await.map_err(unavailable)?;
                compose(&ComposeInput {
                    old_origin: &moved.source_origin,
                    new_origin: &new_origin,
                    inventory,
                    providers: &providers,
                    checks: &checks,
                    bindings: &bindings,
                    done: &done,
                })
            }
            None => Vec::new(),
        };
        let runners = match self.threads_service().runner_follow(cx).await {
            Ok(list) => list
                .into_iter()
                .map(|r| MoveRunnerFollowView {
                    name: r.name,
                    direction: r.direction,
                    this_machine: r.this_machine,
                    state: match r.state {
                        RunnerFollowState::Connected => MoveRunnerState::Connected,
                        RunnerFollowState::Waiting => MoveRunnerState::Waiting,
                        RunnerFollowState::Unreachable => MoveRunnerState::Unreachable,
                        RunnerFollowState::NeedsRelay => MoveRunnerState::NeedsRelay,
                    },
                })
                .collect(),
            Err(ThreadsError::Disabled) => Vec::new(),
            Err(error) => return Err(unavailable(error)),
        };
        Ok(MoveReconnectView {
            moved_from: Some(moved.source_origin),
            moved_at: Some(moved.committed_at.to_string()),
            items,
            runners,
        })
    }

    /// The item with `key`, from the list as it stands now.
    async fn reconnect_item(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<MoveReconnectItem, ReconnectError> {
        self.move_reconnect(cx)
            .await?
            .items
            .into_iter()
            .find(|i| i.key == key)
            .ok_or(ReconnectError::NotFound)
    }

    /// Marks an item of the list fixed. Returns the item.
    ///
    /// # Errors
    /// [`ReconnectError::NotFound`] for a key not in the list.
    pub async fn move_reconnect_done(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<MoveReconnectItem, ReconnectError> {
        let item = self.reconnect_item(cx, key).await?;
        mark_reconnect_done(&self.db, cx, key, Some(cx.principal().user_id.as_uuid()))
            .await
            .map_err(unavailable)?;
        Ok(item)
    }

    /// Starts the post-move test of a sign-in provider and returns where the browser goes to
    /// approve it (OV4g plan D6).
    ///
    /// # Errors
    /// [`ReconnectError::NotFound`] for anything but a listed sign-in item;
    /// [`ReconnectError::NotTestable`] when the provider is not enabled here.
    pub async fn move_reconnect_test(&self, cx: &Ctx, key: &str) -> Result<String, ReconnectError> {
        let item = self.reconnect_item(cx, key).await?;
        if item.kind != ReconnectKind::SignIn {
            return Err(ReconnectError::NotFound);
        }
        let provider = self
            .identity
            .providers_with_callbacks(cx)
            .await
            .map_err(unavailable)?
            .into_iter()
            .find(|p| p.slug == item.provider && p.enabled)
            .ok_or(ReconnectError::NotTestable)?;
        self.identity
            .start_provider_check(cx, provider.id)
            .await
            .map_err(|e| match e {
                IdentityError::NotFound => ReconnectError::Refused,
                IdentityError::Invalid(_) => ReconnectError::NotTestable,
                other => unavailable(other),
            })
    }
}
