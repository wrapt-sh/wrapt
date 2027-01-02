//! The official marketplace, which is part of Wrapt: a build brings its address and its keys. The
//! database has a row for it, because installed plugins refer to their marketplace, but nothing in
//! that row makes an index official.

use std::collections::BTreeSet;

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_plugin_sdk::marketplace::{self as idx, Reading};
use wrapt_plugin_sdk::official::{Checkpoint, OfficialMarketplace};
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugins_api::{
    MarketplaceTrust, MarketplaceUnavailable, MarketplaceView, PluginState, PluginsError,
};

use crate::error::{db, refusal, refusal_with, sqlx_err};
use crate::marketplace::{fingerprints, key_views};
use crate::repo::{self, MarketRow};
use crate::service::Plugins;
use crate::updates::last_check;

/// The file as it was compiled in.
pub const OFFICIAL_MARKETPLACE: &str =
    include_str!(concat!(env!("OUT_DIR"), "/official-marketplace.json"));

/// The official marketplace of this build.
///
/// # Errors
/// What is wrong with the file it was built with.
pub fn official_marketplace() -> Result<OfficialMarketplace, String> {
    OfficialMarketplace::parse(OFFICIAL_MARKETPLACE)
        .map_err(|e| format!("the official marketplace of this build: {e}"))
}

fn stored_keys(row: &MarketRow) -> Vec<String> {
    row.keys
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the program wrote the row. An administrator's marketplace never gets this trust.
fn is_ours(row: &MarketRow) -> bool {
    row.trust == MarketplaceTrust::FirstParty.as_str()
}

/// Refuses an index that is older than `known`, or another one with its number.
fn not_before(known: &Checkpoint, serial: u64, sha256: &str) -> Result<(), PluginsError> {
    let known_serial = known.serial;
    if serial < known_serial {
        return Err(refusal_with(
            &Refusal::IndexOlder {
                found: serial,
                known: known_serial,
            },
            json!({"found": serial, "known": known_serial}),
        ));
    }
    if serial == known_serial && sha256 != known.sha256 {
        return Err(refusal_with(
            &Refusal::IndexNumberReused(serial),
            json!({"serial": serial}),
        ));
    }
    Ok(())
}

/// The number of the stored index, with the hash of its file.
fn stored_number(row: &MarketRow) -> Option<Checkpoint> {
    Some(Checkpoint {
        serial: u64::try_from(row.serial?).ok()?,
        sha256: row.index_sha256.clone()?,
    })
}

/// The index in a row that just arrived from another server, as that server accepted it. This build
/// may have other keys for the official marketplace or know of a later index. What the index says
/// is still what was approved: it came with the row of the plugin, and is as good as that. For the
/// packages that come with the same move and for nothing else: see [`Plugins::stored_index`].
pub(crate) fn arrived_index(row: &MarketRow) -> Option<Reading> {
    idx::read(&row.index).ok()
}

impl Plugins {
    pub(crate) fn is_official(&self, id: &str) -> bool {
        self.deps.official.id == id
    }

    /// Why the official marketplace cannot be used: the build has no keys, or the row with its id
    /// belongs to another marketplace.
    pub(crate) fn unavailable(&self, row: Option<&MarketRow>) -> Option<MarketplaceUnavailable> {
        if self.deps.official.keys.is_empty() {
            return Some(MarketplaceUnavailable::NoKeys);
        }
        row.filter(|r| !is_ours(r) && r.removed_at.is_none())
            .map(|_| MarketplaceUnavailable::IdTaken)
    }

    /// Refuses whatever reads or installs from the official marketplace when it cannot be used.
    pub(crate) fn must_be_available(
        &self,
        id: &str,
        row: Option<&MarketRow>,
    ) -> Result<(), PluginsError> {
        if !self.is_official(id) {
            return Ok(());
        }
        let why = match self.unavailable(row) {
            None => return Ok(()),
            Some(MarketplaceUnavailable::NoKeys) => {
                "plugins from Wrapt come with a later version; this one cannot read their list yet"
            }
            Some(MarketplaceUnavailable::IdTaken) => {
                "plugins are installed from another marketplace that has the id of the official one"
            }
        };
        Err(refusal(&Refusal::MarketplaceUnavailable(why)))
    }

    /// The keys that must have signed what comes from a marketplace: those of the build for the
    /// official one, else those that an administrator approved.
    pub(crate) fn keys_of(&self, row: &MarketRow) -> Vec<String> {
        if self.is_official(&row.id) {
            self.deps.official.keys.clone()
        } else {
            stored_keys(row)
        }
    }

    /// Whether the stored index of the official marketplace was checked with keys that this build
    /// has, and is not older than its checkpoint. The row says which keys those were, and only the
    /// program writes such a row.
    fn vouches_for(&self, row: &MarketRow) -> bool {
        let (Ok(ours), Ok(theirs)) = (
            self.deps.official.fingerprints(),
            fingerprints(&stored_keys(row)),
        ) else {
            return false;
        };
        let counts = self.deps.official.checkpoint.as_ref().is_none_or(|c| {
            stored_number(row).is_some_and(|n| not_before(c, n.serial, &n.sha256).is_ok())
        });
        is_ours(row) && row.signed && !theirs.is_empty() && theirs.is_subset(&ours) && counts
    }

    /// Refuses a signed index that is older than what is known already: for the official
    /// marketplace its checkpoint, and for everybody the stored index. In an added marketplace the
    /// stored number belongs to its address and its keys: it says nothing when an administrator
    /// approved `keys` without one of the old ones, whose holder may have signed any number.
    pub(crate) fn must_be_newer(
        &self,
        row: Option<&MarketRow>,
        from: (&str, &BTreeSet<String>),
        index: &Checkpoint,
    ) -> Result<(), PluginsError> {
        let Some(row) = row else { return Ok(()) };
        let (url, keys) = from;
        let counts = if self.is_official(&row.id) {
            if let Some(checkpoint) = &self.deps.official.checkpoint {
                not_before(checkpoint, index.serial, &index.sha256)?;
            }
            self.vouches_for(row)
        } else {
            row.signed
                && row.url == url
                && fingerprints(&stored_keys(row)).is_ok_and(|old| old.is_subset(keys))
        };
        match stored_number(row).filter(|_| counts) {
            Some(known) => not_before(&known, index.serial, &index.sha256),
            None => Ok(()),
        }
    }

    /// The stored index of a marketplace, as far as this Wrapt understands it. This is the only way
    /// to it, for everything that shows, plans or installs: whatever changes the row, an index that
    /// this build would not accept offers nothing. Only a move reads what came with it
    /// ([`arrived_index`]).
    pub(crate) fn stored_index(&self, row: &MarketRow) -> Option<Reading> {
        if self.is_official(&row.id) && !self.vouches_for(row) {
            return None;
        }
        idx::read(&row.index).ok()
    }

    /// The official marketplace as people see it. It is there without a row too.
    pub(crate) fn official_view(&self, row: Option<&MarketRow>, admin: bool) -> MarketplaceView {
        let official = &self.deps.official;
        let unavailable = self.unavailable(row);
        let row = row.filter(|_| unavailable.is_none());
        let index = row.and_then(|r| self.stored_index(r));
        let read = row.filter(|_| index.is_some());
        let index = index.as_ref().map(|i| &i.index);
        let meta = index.map(|i| &i.marketplace);
        MarketplaceView {
            id: official.id.clone(),
            name: official.name.clone(),
            description: meta.and_then(|m| m.description.clone()),
            owner: meta
                .and_then(|m| m.owner.as_ref())
                .map(crate::marketplace::owner_dto),
            url: official.url.clone(),
            ref_name: None,
            subdir: String::new(),
            trust: MarketplaceTrust::FirstParty,
            local: crate::marketplace::is_local(&official.url),
            signed: read.is_some(),
            keys: key_views(&official.keys),
            plugin_count: index.map_or(0, |i| i.plugins.len()),
            serial: read.and_then(stored_number).map(|n| n.serial),
            index_commit: read.and_then(|r| r.index_commit.clone()),
            refreshed_at: read.and_then(|r| r.refreshed_at),
            added_at: row.map(|r| r.added_at),
            unavailable,
            last_check: row.and_then(|r| last_check(r, admin)),
        }
    }

    /// Writes the row of the official marketplace: at every start, without contacting anybody.
    /// An index that was checked with keys this build does not have is forgotten, and so is
    /// everything that a row with this id from before says. A row that plugins were installed from
    /// stays as it is: a stranger's plugin must not become one of ours.
    ///
    /// # Errors
    /// A database failure.
    pub async fn write_official(&self, cx: &Ctx) -> Result<(), PluginsError> {
        let official = &self.deps.official;
        if official.keys.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        let row = repo::market(&mut tx, &official.id)
            .await
            .map_err(sqlx_err)?;
        if row.as_ref().is_some_and(|r| !is_ours(r)) {
            let plugins = repo::plugins_of(&mut tx, &official.id)
                .await
                .map_err(sqlx_err)?;
            let theirs: Vec<String> = plugins
                .into_iter()
                .filter(|(_, state, _)| state != PluginState::Purged.as_str())
                .map(|(id, _, _)| id)
                .collect();
            if !theirs.is_empty() {
                tracing::error!(
                    marketplace = official.id,
                    plugins = ?theirs,
                    "these plugins came from another marketplace that has the id of the official \
                     one, so the official one is not available: remove and purge them, then start \
                     Wrapt again"
                );
                return tx.rollback().await.map_err(|e| db(&e));
            }
        }
        let keep = row.as_ref().is_some_and(|r| self.vouches_for(r));
        repo::write_official(
            &mut tx,
            &official.id,
            &official.name,
            &official.url,
            &json!(official.keys),
            keep,
        )
        .await
        .map_err(sqlx_err)?;
        tx.commit().await.map_err(|e| db(&e))
    }
}
