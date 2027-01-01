//! The marketplace service (ADR-0115 section 5, PL3b D1, D4, D5, D15): add a git marketplace
//! after the admin approved its signing keys, list and browse it, refresh it against the
//! stored keys and remove it. The official marketplace is there from the start, see `official`.
//!
//! Git and `ssh-keygen` run in `spawn_blocking` (D13). The keys the index proposes are never
//! trusted: the signature is checked with the keys the admin approved (D1, D4), or with those of
//! the build.

use std::collections::BTreeSet;

use async_trait::async_trait;
use serde_json::json;
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;
use wrapt_events::AuditOutcome;
use wrapt_plugin_sdk::PLUGIN_API;
use wrapt_plugin_sdk::git::Source;
use wrapt_plugin_sdk::marketplace::{self as idx, PluginEntry};
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugin_sdk::signing::fingerprint;
use wrapt_plugins_api::{
    AddMarketplace, MarketplaceKey, MarketplaceOwner, MarketplacePlugin, MarketplacePreview,
    MarketplaceSource, MarketplaceTrust, MarketplaceUsage, MarketplaceVersion, MarketplaceView,
    MarketplacesService, PendingBuildItem, PluginState, PluginsError, RefreshMarketplace,
    UsagePlugin,
};

use crate::audit;
use crate::catalog::{PluginCatalog, humanize};
use crate::error::{db, internal, refusal, refusal_with, sqlx_err};
use crate::fetch::{self, FetchedIndex, IndexSource};
use crate::install::build_instructions;
use crate::repo::{self, MarketRow, MarketWrite};
use crate::service::{Plugins, gate};

fn invalid(pointer: &str, code: &str, message: &str) -> PluginsError {
    PluginsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn clean(s: Option<&String>) -> Option<String> {
    s.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// A `plugins.refused` audit record is written for every refusal, in its own transaction.
fn refused_code<T>(r: &Result<T, PluginsError>) -> Option<&'static str> {
    match r {
        Err(PluginsError::Refused { code, .. }) => Some(code),
        _ => None,
    }
}

/// Fingerprints of `keys`, as a set.
pub(crate) fn fingerprints(keys: &[String]) -> Result<BTreeSet<String>, Refusal> {
    keys.iter().map(|k| fingerprint(k)).collect()
}

pub(crate) fn key_views(keys: &[String]) -> Vec<MarketplaceKey> {
    keys.iter()
        .filter_map(|k| {
            fingerprint(k).ok().map(|f| MarketplaceKey {
                fingerprint: f,
                key: k.clone(),
            })
        })
        .collect()
}

/// The approved fingerprints, as the set to compare with the index's.
fn approved(list: &[String]) -> BTreeSet<String> {
    list.iter().map(|s| s.trim().to_owned()).collect()
}

/// Whether the source is on this machine.
pub(crate) fn is_local(url: &str) -> bool {
    Source::parse(url, true).is_ok_and(|s| s.is_local())
}

pub(crate) fn owner_dto(o: &idx::Owner) -> MarketplaceOwner {
    MarketplaceOwner {
        name: o.name.clone(),
        url: o.url.clone(),
    }
}

fn plugin_dto(
    p: &PluginEntry,
    core: &semver::Version,
    installed: Option<&str>,
    catalog: &PluginCatalog,
) -> MarketplacePlugin {
    let mut versions: Vec<&idx::VersionEntry> = p.versions.iter().collect();
    versions.sort_by(|a, b| b.version.cmp(&a.version));
    let compatible = |v: &idx::VersionEntry| {
        v.compat.fits_wrapt(core) && v.compat.plugin_api.parse::<u64>().ok() == Some(PLUGIN_API)
    };
    MarketplacePlugin {
        id: p.id.clone(),
        name: catalog.display_name(&p.id),
        repository: p.repository.clone(),
        subdir: p.subdir.clone(),
        description: p.description.clone(),
        kind: serde_json::to_value(p.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
        tier: serde_json::to_value(p.tier)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
        license: p.license.clone(),
        publisher: p.publisher.clone(),
        prefixes: p.prefixes.clone(),
        latest_version: idx::choose_version(p, core, PLUGIN_API, None)
            .ok()
            .map(|v| v.version.to_string()),
        installed_version: installed.map(str::to_owned),
        versions: versions
            .into_iter()
            .map(|v| MarketplaceVersion {
                version: v.version.to_string(),
                tag: v.tag.clone(),
                commit: v.commit.clone(),
                sha256: v.sha256.clone(),
                yanked: v.yanked,
                compatible: compatible(v),
            })
            .collect(),
    }
}

impl Plugins {
    /// A marketplace as people see it.
    fn market_view(&self, row: &MarketRow) -> MarketplaceView {
        if self.is_official(&row.id) {
            return self.official_view(Some(row));
        }
        let index = self.stored_index(row);
        MarketplaceView {
            id: row.id.clone(),
            name: row.name.clone().unwrap_or_else(|| row.id.clone()),
            description: row.description.clone(),
            owner: row
                .owner
                .as_ref()
                .and_then(|v| serde_json::from_value::<idx::Owner>(v.clone()).ok())
                .map(|o| owner_dto(&o)),
            url: row.url.clone(),
            ref_name: row.ref_name.clone(),
            subdir: row.subdir.clone(),
            trust: MarketplaceTrust::parse(&row.trust).unwrap_or(MarketplaceTrust::Unverified),
            local: is_local(&row.url),
            signed: row.signed,
            keys: key_views(&self.keys_of(row)),
            plugin_count: index.map_or(0, |i| i.plugins.len()),
            index_commit: row.index_commit.clone(),
            refreshed_at: row.refreshed_at,
            added_at: Some(row.added_at),
            unavailable: None,
        }
    }

    /// The row of marketplace `id`, which must be there. The official marketplace is there without
    /// a row too.
    async fn market_row(&self, tx: &mut Tx, id: &str) -> Result<Option<MarketRow>, PluginsError> {
        let row = repo::market(tx, id).await.map_err(sqlx_err)?;
        let row = row.filter(|r| r.removed_at.is_none());
        if row.is_none() && !self.is_official(id) {
            return Err(PluginsError::NotFound);
        }
        Ok(row)
    }

    /// Checks a source against the instance policy and the URL rules (D5, D12).
    fn index_source(&self, source: &MarketplaceSource) -> Result<IndexSource, PluginsError> {
        let subdir = clean(source.subdir.as_ref()).unwrap_or_default();
        if !idx::valid_subdir(&subdir) {
            return Err(invalid(
                "/subdir",
                "subdir_invalid",
                "Use plain path segments without '..', '.' or a leading '/'.",
            ));
        }
        let ref_name = clean(source.ref_name.as_ref());
        let parsed = Source::parse(source.url.trim(), self.deps.policy.allow_local_sources())
            .map_err(|r| refusal(&r))?;
        Ok(IndexSource {
            source: parsed,
            ref_name,
            subdir,
        })
    }

    async fn fetch_index(&self, from: IndexSource) -> Result<FetchedIndex, PluginsError> {
        tokio::task::spawn_blocking(move || fetch::fetch_index(&from))
            .await
            .map_err(|e| internal(&e))?
            .map_err(|r| refusal(&r))
    }

    async fn verify_index(
        &self,
        fetched: FetchedIndex,
        keys: Vec<String>,
    ) -> Result<FetchedIndex, PluginsError> {
        tokio::task::spawn_blocking(move || fetch::verify(&fetched, &keys).map(|()| fetched))
            .await
            .map_err(|e| internal(&e))?
            .map_err(|r| refusal(&r))
    }

    /// Writes `plugins.refused` with the code when `result` is a typed refusal, in a transaction
    /// of its own (the failed operation's transaction is gone).
    pub(crate) async fn audited<T>(
        &self,
        cx: &Ctx,
        what: &str,
        result: Result<T, PluginsError>,
    ) -> Result<T, PluginsError> {
        if let Some(code) = refused_code(&result) {
            self.record_refusal(cx, what, code).await;
        }
        result
    }

    pub(crate) async fn record_refusal(&self, cx: &Ctx, what: &str, code: &str) {
        let written = async {
            let mut tx = self.begin(cx).await?;
            audit::record_details(
                &mut tx,
                cx,
                "refused",
                AuditOutcome::Denied,
                json!({"action": what, "code": code}),
            )
            .await?;
            tx.commit().await.map_err(|e| db(&e))
        }
        .await;
        if let Err(e) = written {
            tracing::error!(error = %e, "the refusal audit record failed");
        }
    }

    /// Replaces nothing yet: reads the new index of `row`'s source and decides what it may do.
    async fn refresh_inner(
        &self,
        cx: &Ctx,
        id: &str,
        input: &RefreshMarketplace,
    ) -> Result<MarketplaceView, PluginsError> {
        let official = self.is_official(id);
        // The network read happens outside any transaction; the row is read again under the lock.
        let mut tx = self.begin(cx).await?;
        let mut row = self.market_row(&mut tx, id).await?;
        self.must_be_available(id, row.as_ref())?;
        tx.rollback().await.map_err(|e| db(&e))?;
        if official {
            // The start may not have written it, or the database came from another server.
            self.write_official(cx).await?;
            let mut tx = self.begin(cx).await?;
            row = self.market_row(&mut tx, id).await?;
            tx.rollback().await.map_err(|e| db(&e))?;
        }
        let row = row.ok_or(PluginsError::NotFound)?;
        // What the build has is not read from anywhere.
        if row.id == crate::install::FIRST_PARTY {
            return Err(refusal(&Refusal::FirstPartyManaged));
        }
        let source = self.index_source(&MarketplaceSource {
            url: row.url.clone(),
            ref_name: row.ref_name.clone(),
            subdir: Some(row.subdir.clone()),
        })?;
        let fetched = self.fetch_index(source).await?;
        if fetched.index.marketplace.id != row.id {
            return Err(refusal(&Refusal::IndexInvalid {
                pointer: "/marketplace/id".into(),
                message: format!(
                    "the id changed from {:?} to {:?}",
                    row.id, fetched.index.marketplace.id
                ),
            }));
        }
        let stored = self.keys_of(&row);
        let proposed = fetched.index.marketplace.keys.clone();
        let new_set = fingerprints(&proposed).map_err(|r| refusal(&r))?;
        let old_set = fingerprints(&stored).map_err(|r| refusal(&r))?;
        let mut keys_changed = false;
        let fetched = if official {
            // Whatever keys its index lists: only a release of Wrapt changes them.
            self.verify_index(fetched, stored.clone()).await?
        } else if stored.is_empty() {
            // An unsigned marketplace stays unsigned unless the admin approves the keys the
            // index now lists, and then the index must be signed by them.
            if proposed.is_empty() {
                fetched
            } else {
                keys_changed = true;
                if approved(&input.approved_fingerprints) != new_set {
                    return Err(keys_changed_refusal(&new_set));
                }
                self.verify_index(fetched, proposed.clone()).await?
            }
        } else {
            // A signed marketplace is verified with the stored keys, whatever the index says.
            let fetched = self.verify_index(fetched, stored.clone()).await?;
            if new_set != old_set {
                keys_changed = true;
                if proposed.is_empty() || approved(&input.approved_fingerprints) != new_set {
                    return Err(keys_changed_refusal(&new_set));
                }
            }
            fetched
        };
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        let current = repo::market(&mut tx, id)
            .await
            .map_err(sqlx_err)?
            .filter(|r| r.removed_at.is_none())
            .ok_or(PluginsError::NotFound)?;
        if current.keys != row.keys || current.url != row.url {
            // Another change landed while the index was fetched: the verification above no
            // longer applies.
            return Err(PluginsError::InvalidState("changed"));
        }
        // Immutable versions (D6): recorded bytes never change.
        let recorded = repo::recorded_versions(&mut tx, id)
            .await
            .map_err(sqlx_err)?;
        for (plugin, version, sha256) in recorded {
            let Some(entry) = fetched.index.plugin(&plugin) else {
                continue;
            };
            if let Some(v) = entry
                .versions
                .iter()
                .find(|v| v.version.to_string() == version)
                && !crate::install::pins(v, &sha256)
            {
                return Err(refusal(&Refusal::VersionRepublished(format!(
                    "{plugin} {version}"
                ))));
            }
        }
        let keys = if keys_changed { proposed } else { stored };
        let signed = !keys.is_empty();
        let trust = if official {
            MarketplaceTrust::FirstParty
        } else if signed {
            MarketplaceTrust::Verified
        } else {
            MarketplaceTrust::Unverified
        };
        let meta = &fetched.index.marketplace;
        let updated = repo::refresh_market(
            &mut tx,
            &MarketWrite {
                id,
                url: &row.url,
                subdir: &row.subdir,
                ref_name: row.ref_name.as_deref(),
                name: if official {
                    &self.deps.official.name
                } else {
                    &meta.name
                },
                description: meta.description.as_deref(),
                owner: owner_json(meta.owner.as_ref()),
                keys: json!(keys),
                trust: trust.as_str(),
                signed,
                index: serde_json::to_value(&fetched.index).map_err(|e| internal(&e))?,
                index_commit: &fetched.commit,
            },
        )
        .await
        .map_err(sqlx_err)?;
        audit::record_details(
            &mut tx,
            cx,
            "marketplace_refresh",
            AuditOutcome::Success,
            json!({
                "marketplace": id,
                "trust": trust.as_str(),
                "keys_changed": keys_changed,
                "plugins": fetched.index.plugins.len(),
            }),
        )
        .await?;
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(self.market_view(&updated))
    }

    async fn add_inner(
        &self,
        cx: &Ctx,
        input: &AddMarketplace,
    ) -> Result<MarketplaceView, PluginsError> {
        let source = self.index_source(&input.source())?;
        let fetched = self.fetch_index(source.clone()).await?;
        let keys = fetched.index.marketplace.keys.clone();
        let proposed = fingerprints(&keys).map_err(|r| refusal(&r))?;
        let fetched = if keys.is_empty() {
            if !input.accept_unsigned || !input.approved_fingerprints.is_empty() {
                return Err(refusal(&Refusal::MarketplaceKeysNotApproved));
            }
            fetched
        } else {
            if approved(&input.approved_fingerprints) != proposed {
                return Err(refusal_with(
                    &Refusal::MarketplaceKeysNotApproved,
                    json!({"fingerprints": proposed}),
                ));
            }
            self.verify_index(fetched, keys.clone()).await?
        };
        let signed = !keys.is_empty();
        let trust = if signed {
            MarketplaceTrust::Verified
        } else {
            MarketplaceTrust::Unverified
        };
        let meta = &fetched.index.marketplace;
        if self.is_official(&meta.id) {
            return Err(refusal(&Refusal::MarketplaceIdTaken(meta.id.clone())));
        }
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        if let Some(existing) = repo::market(&mut tx, &meta.id).await.map_err(sqlx_err)? {
            // Only a hidden row of the same source comes back (D15).
            let same = existing.removed_at.is_some() && existing.url == source.source_text();
            if !same {
                return Err(refusal(&Refusal::MarketplaceIdTaken(meta.id.clone())));
            }
        }
        let url = source.source_text();
        let row = repo::upsert_market(
            &mut tx,
            &MarketWrite {
                id: &meta.id,
                url: &url,
                subdir: &source.subdir,
                ref_name: source.ref_name.as_deref(),
                name: &meta.name,
                description: meta.description.as_deref(),
                owner: owner_json(meta.owner.as_ref()),
                keys: json!(keys),
                trust: trust.as_str(),
                signed,
                index: serde_json::to_value(&fetched.index).map_err(|e| internal(&e))?,
                index_commit: &fetched.commit,
            },
            cx.principal().user_id,
        )
        .await
        .map_err(sqlx_err)?;
        audit::record_details(
            &mut tx,
            cx,
            "marketplace_add",
            AuditOutcome::Success,
            json!({
                "marketplace": meta.id,
                "trust": trust.as_str(),
                "signed": signed,
                "plugins": fetched.index.plugins.len(),
            }),
        )
        .await?;
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(self.market_view(&row))
    }

    async fn remove_inner(&self, cx: &Ctx, id: &str) -> Result<(), PluginsError> {
        if self.is_official(id) {
            return Err(refusal(&Refusal::FirstPartyManaged));
        }
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        let row = repo::market(&mut tx, id)
            .await
            .map_err(sqlx_err)?
            .filter(|r| r.removed_at.is_none())
            .ok_or(PluginsError::NotFound)?;
        if row.id == crate::install::FIRST_PARTY {
            return Err(refusal(&Refusal::FirstPartyManaged));
        }
        let plugins = repo::plugins_of(&mut tx, id).await.map_err(sqlx_err)?;
        if plugins.iter().any(|(_, state, _)| state != "purged") {
            return Err(refusal(&Refusal::MarketplaceInUse(id.to_owned())));
        }
        let builds = repo::delete_pending_builds(&mut tx, id)
            .await
            .map_err(sqlx_err)?;
        let kept = !plugins.is_empty();
        if kept {
            repo::hide_market(&mut tx, id).await.map_err(sqlx_err)?;
        } else {
            repo::delete_market(&mut tx, id).await.map_err(sqlx_err)?;
        }
        audit::record_details(
            &mut tx,
            cx,
            "marketplace_remove",
            AuditOutcome::Success,
            json!({"marketplace": id, "pending_builds_deleted": builds, "row_kept": kept}),
        )
        .await?;
        tx.commit().await.map_err(|e| db(&e))
    }
}

fn owner_json(owner: Option<&idx::Owner>) -> Option<serde_json::Value> {
    owner.and_then(|o| serde_json::to_value(o).ok())
}

fn keys_changed_refusal(new_set: &BTreeSet<String>) -> PluginsError {
    refusal_with(
        &Refusal::MarketplaceKeysChanged,
        json!({"fingerprints": new_set}),
    )
}

trait SourceText {
    fn source_text(&self) -> String;
}

impl SourceText for IndexSource {
    /// The URL as stored: a local path as typed by the admin, a remote URL as is.
    fn source_text(&self) -> String {
        match &self.source {
            Source::Remote(url) => url.clone(),
            Source::Local(path) => path.to_string_lossy().into_owned(),
        }
    }
}

#[async_trait]
impl MarketplacesService for Plugins {
    async fn marketplace_preview(
        &self,
        cx: &Ctx,
        source: MarketplaceSource,
    ) -> Result<MarketplacePreview, PluginsError> {
        gate(cx, true)?;
        let result = async {
            let from = self.index_source(&source)?;
            let local = from.source.is_local();
            let url = from.source_text();
            let fetched = self.fetch_index(from).await?;
            let meta = &fetched.index.marketplace;
            let core = self.deps.policy.core_version();
            let mut tx = self.begin(cx).await?;
            let catalog = self.catalog(&mut tx).await?;
            tx.rollback().await.map_err(|e| db(&e))?;
            Ok(MarketplacePreview {
                id: meta.id.clone(),
                name: meta.name.clone(),
                description: meta.description.clone(),
                owner: meta.owner.as_ref().map(owner_dto),
                url,
                local,
                index_commit: fetched.commit.clone(),
                signed: !meta.keys.is_empty(),
                keys: key_views(&meta.keys),
                plugins: fetched
                    .index
                    .plugins
                    .iter()
                    .map(|p| plugin_dto(p, &core, None, &catalog))
                    .collect(),
            })
        }
        .await;
        self.audited(cx, "marketplace_preview", result).await
    }

    async fn marketplace_add(
        &self,
        cx: &Ctx,
        input: AddMarketplace,
    ) -> Result<MarketplaceView, PluginsError> {
        gate(cx, true)?;
        let result = self.add_inner(cx, &input).await;
        self.audited(cx, "marketplace_add", result).await
    }

    async fn marketplace_list(&self, cx: &Ctx) -> Result<Vec<MarketplaceView>, PluginsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let rows = repo::markets(&mut tx).await.map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let rows: Vec<MarketRow> = rows
            .into_iter()
            .filter(|r| r.removed_at.is_none())
            .collect();
        let official = rows.iter().find(|r| self.is_official(&r.id));
        // A release has no plugins linked in, so there is nothing to show about them.
        let bundled = self.deps.catalog.has_plugins();
        let others = rows.iter().filter(|r| {
            !self.is_official(&r.id) && (bundled || r.id != crate::install::FIRST_PARTY)
        });
        Ok(std::iter::once(self.official_view(official))
            .chain(others.map(|r| self.market_view(r)))
            .collect())
    }

    async fn marketplace_get(&self, cx: &Ctx, id: &str) -> Result<MarketplaceView, PluginsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let row = self.market_row(&mut tx, id).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        Ok(row.map_or_else(|| self.official_view(None), |r| self.market_view(&r)))
    }

    async fn marketplace_plugins(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<Vec<MarketplacePlugin>, PluginsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let row = self.market_row(&mut tx, id).await?;
        let installed = repo::plugins_of(&mut tx, id).await.map_err(sqlx_err)?;
        let catalog = self.catalog(&mut tx).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let core = self.deps.policy.core_version();
        let Some(index) = row.and_then(|r| self.stored_index(&r)) else {
            return Ok(Vec::new());
        };
        Ok(index
            .plugins
            .iter()
            .map(|p| {
                let version = installed
                    .iter()
                    .find(|(pid, _, _)| *pid == p.id)
                    .map(|(_, _, v)| v.as_str());
                plugin_dto(p, &core, version, &catalog)
            })
            .collect())
    }

    async fn marketplace_pending_builds(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<Vec<PendingBuildItem>, PluginsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        let row = self.market_row(&mut tx, id).await?;
        let pending = repo::pending_builds(&mut tx, id).await.map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let index = row.and_then(|r| self.stored_index(&r));
        Ok(pending
            .into_iter()
            .map(|p| {
                let instructions = match &p.instructions {
                    Some(v) => serde_json::from_value(v.clone()).unwrap_or_default(),
                    // A request from before the steps were stored: the current index entry.
                    None => index
                        .as_ref()
                        .and_then(|i| i.plugin(&p.plugin_id))
                        .map(|e| {
                            build_instructions(
                                &p.plugin_id,
                                &p.commit,
                                &p.sha256,
                                &e.repository,
                                &e.subdir,
                            )
                        })
                        .unwrap_or_default(),
                };
                PendingBuildItem {
                    name: p.name.clone().unwrap_or_else(|| humanize(&p.plugin_id)),
                    plugin_id: p.plugin_id,
                    version: p.version,
                    marketplace: p.marketplace_id,
                    commit: p.commit,
                    sha256: p.sha256,
                    requested_at: p.requested_at,
                    instructions,
                }
            })
            .collect())
    }

    async fn marketplace_usage(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<MarketplaceUsage, PluginsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        self.market_row(&mut tx, id).await?;
        let plugins = repo::plugins_of(&mut tx, id).await.map_err(sqlx_err)?;
        let pending = repo::pending_builds(&mut tx, id).await.map_err(sqlx_err)?;
        let catalog = self.catalog(&mut tx).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let first_party = self.is_official(id) || id == crate::install::FIRST_PARTY;
        let plugins: Vec<UsagePlugin> = plugins
            .into_iter()
            .filter_map(|(plugin_id, state, version)| {
                let state = PluginState::parse(&state).filter(|s| *s != PluginState::Purged)?;
                Some(UsagePlugin {
                    name: catalog.display_name(&plugin_id),
                    plugin_id,
                    version,
                    state,
                })
            })
            .collect();
        Ok(MarketplaceUsage {
            first_party,
            removable: !first_party && plugins.is_empty(),
            plugins,
            pending_builds: u32::try_from(pending.len()).unwrap_or(u32::MAX),
        })
    }

    async fn marketplace_refresh(
        &self,
        cx: &Ctx,
        id: &str,
        input: RefreshMarketplace,
    ) -> Result<MarketplaceView, PluginsError> {
        gate(cx, true)?;
        let result = self.refresh_inner(cx, id, &input).await;
        self.audited(cx, "marketplace_refresh", result).await
    }

    async fn marketplace_remove(&self, cx: &Ctx, id: &str) -> Result<(), PluginsError> {
        gate(cx, true)?;
        let result = self.remove_inner(cx, id).await;
        self.audited(cx, "marketplace_remove", result).await
    }
}
