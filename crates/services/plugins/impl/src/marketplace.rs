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
use wrapt_plugin_sdk::official::Checkpoint;
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugin_sdk::signing::fingerprint;
use wrapt_plugins_api::{
    AddMarketplace, MarketplaceKey, MarketplaceLeftOut, MarketplaceOwner, MarketplacePlugin,
    MarketplacePluginList, MarketplacePreview, MarketplaceSource, MarketplaceTrust,
    MarketplaceUsage, MarketplaceVersion, MarketplaceView, MarketplacesService, PendingBuildItem,
    PluginState, PluginsError, RefreshMarketplace, UsagePlugin,
};

use crate::audit;
use crate::catalog::{PluginCatalog, humanize};
use crate::error::{db, internal, refusal, refusal_with, sqlx_err};
use crate::fetch::{self, FetchedIndex, IndexSource};
use crate::install::build_instructions;
use crate::repo::{self, MarketRow, MarketWrite};
use crate::service::{Plugins, gate, gate_admin_read};
use crate::updates::last_check;

/// Who reads a marketplace again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadFor {
    /// An administrator, by hand.
    Somebody,
    /// The daily check. A list that did not change is not worth a line in the audit log.
    TheCheck,
}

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
    row: Option<&repo::PluginRow>,
    market: &str,
    catalog: &PluginCatalog,
) -> MarketplacePlugin {
    // A program that was purged can be installed again, from anywhere.
    let row = row.filter(|r| !r.is_purged_program());
    let installed = row.filter(|r| r.marketplace_id == market);
    let latest = idx::choose_version(p, core, PLUGIN_API, None).ok();
    let update = latest.filter(|v| {
        installed
            .filter(|r| !matches!(r.state.as_str(), "maintenance" | "purged"))
            .and_then(|r| r.installed_version.parse::<semver::Version>().ok())
            .is_some_and(|now| v.version > now)
    });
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
        latest_version: latest.map(|v| v.version.to_string()),
        installed_version: installed.map(|r| r.installed_version.clone()),
        update: update.map(|v| v.version.to_string()),
        taken_by: row
            .filter(|r| r.marketplace_id != market)
            .map(|r| r.marketplace_id.clone()),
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
    fn market_view(&self, row: &MarketRow, admin: bool) -> MarketplaceView {
        if self.is_official(&row.id) {
            return self.official_view(Some(row), admin);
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
            plugin_count: index.map_or(0, |i| i.index.plugins.len()),
            serial: row.serial.and_then(|n| u64::try_from(n).ok()),
            index_commit: row.index_commit.clone(),
            refreshed_at: row.refreshed_at,
            added_at: Some(row.added_at),
            unavailable: None,
            last_check: last_check(row, admin),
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

    /// Reads a marketplace again, and notes why when that does not work.
    pub(crate) async fn refresh_inner(
        &self,
        cx: &Ctx,
        id: &str,
        input: &RefreshMarketplace,
        who: ReadFor,
    ) -> Result<MarketplaceView, PluginsError> {
        let row = self.readable(cx, id).await?;
        let result = self.read_again(cx, &row, input, who).await;
        if let Err(error) = &result {
            self.note_failed_check(cx, id, error).await?;
        }
        result
    }

    /// The row of a marketplace that can be read at all.
    async fn readable(&self, cx: &Ctx, id: &str) -> Result<MarketRow, PluginsError> {
        // The network read happens outside any transaction; the row is read again under the lock.
        let mut tx = self.begin(cx).await?;
        let mut row = self.market_row(&mut tx, id).await?;
        self.must_be_available(id, row.as_ref())?;
        tx.rollback().await.map_err(|e| db(&e))?;
        if self.is_official(id) {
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
        Ok(row)
    }

    /// Replaces nothing yet: reads the new index of `row`'s source and decides what it may do.
    async fn read_again(
        &self,
        cx: &Ctx,
        row: &MarketRow,
        input: &RefreshMarketplace,
        who: ReadFor,
    ) -> Result<MarketplaceView, PluginsError> {
        let id = row.id.as_str();
        let official = self.is_official(id);
        let source = self.index_source(&MarketplaceSource {
            url: row.url.clone(),
            ref_name: row.ref_name.clone(),
            subdir: Some(row.subdir.clone()),
        })?;
        let mut fetched = self.fetch_index(source).await?;
        let stored = self.keys_of(row);
        if !stored.is_empty() {
            // Whatever the index says about keys: first it has to be signed by one of these.
            fetched = self.verify_index(fetched, stored.clone()).await?;
        }
        let (document, head) = open(&fetched)?;
        if head.id != row.id {
            return Err(refusal(&Refusal::IndexInvalid {
                pointer: "/marketplace/id".into(),
                message: format!("the id changed from {:?} to {:?}", row.id, head.id),
            }));
        }
        let old_set = fingerprints(&stored).map_err(|r| refusal(&r))?;
        let new_set = fingerprints(&head.keys).map_err(|r| refusal(&r))?;
        // Only a release of Wrapt changes the keys of the official one.
        let keys_changed = !official && new_set != old_set;
        if keys_changed {
            if head.keys.is_empty() || approved(&input.approved_fingerprints) != new_set {
                return Err(keys_changed_refusal(&new_set));
            }
            if stored.is_empty() {
                // An unsigned marketplace becomes a signed one: by the keys that were approved.
                fetched = self.verify_index(fetched, head.keys.clone()).await?;
            }
        }
        let (keys, key_set) = if keys_changed {
            (head.keys.clone(), new_set)
        } else {
            (stored, old_set)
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
        let serial = if keys.is_empty() {
            None
        } else {
            let number = number_of(&head, &fetched)?;
            self.must_be_newer(Some(&current), (&row.url, &key_set), &number)?;
            Some(number.serial)
        };
        let index = idx::read(&document).map_err(|r| refusal(&r))?.index;
        // Immutable versions (D6): recorded bytes never change.
        let recorded = repo::recorded_versions(&mut tx, id)
            .await
            .map_err(sqlx_err)?;
        for (plugin, version, sha256) in recorded {
            let Some(entry) = index.plugin(&plugin) else {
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
        let signed = !keys.is_empty();
        let sha256 = fetched.sha256();
        let news = current.index_sha256.as_ref() != Some(&sha256);
        let trust = if official {
            MarketplaceTrust::FirstParty
        } else if signed {
            MarketplaceTrust::Verified
        } else {
            MarketplaceTrust::Unverified
        };
        let meta = &index.marketplace;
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
                index: &document,
                index_commit: &fetched.commit,
                serial: serial.and_then(|n| i64::try_from(n).ok()),
                index_sha256: &sha256,
                checked_at: cx.now(),
            },
        )
        .await
        .map_err(sqlx_err)?;
        if news || who == ReadFor::Somebody {
            audit::record_details(
                &mut tx,
                cx,
                "marketplace_refresh",
                AuditOutcome::Success,
                json!({
                    "marketplace": id,
                    "trust": trust.as_str(),
                    "keys_changed": keys_changed,
                    "plugins": index.plugins.len(),
                }),
            )
            .await?;
        }
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(self.market_view(&updated, true))
    }

    async fn add_inner(
        &self,
        cx: &Ctx,
        input: &AddMarketplace,
    ) -> Result<MarketplaceView, PluginsError> {
        let source = self.index_source(&input.source())?;
        let fetched = self.fetch_index(source.clone()).await?;
        // The one place where an index is opened before it was checked: the administrator approves
        // the keys that it names.
        let (document, head) = open(&fetched)?;
        let keys = &head.keys;
        let proposed = fingerprints(keys).map_err(|r| refusal(&r))?;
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
        let id = &head.id;
        let taken = || refusal(&Refusal::MarketplaceIdTaken(id.clone()));
        if self.is_official(id) {
            return Err(taken());
        }
        let url = source.source_text();
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        let mut existing = repo::market(&mut tx, id).await.map_err(sqlx_err)?;
        if let Some(row) = &existing {
            if row.removed_at.is_none() {
                return Err(taken());
            }
            // Only a hidden row of the same source comes back (D15). Another source may have the
            // name when no plugin refers to the row any more.
            if row.url != url {
                let plugins = repo::plugins_of(&mut tx, id).await.map_err(sqlx_err)?;
                if !plugins.is_empty() {
                    return Err(taken());
                }
                repo::delete_market(&mut tx, id).await.map_err(sqlx_err)?;
                existing = None;
            }
        }
        let serial = if signed {
            let number = number_of(&head, &fetched)?;
            self.must_be_newer(existing.as_ref(), (&url, &proposed), &number)?;
            Some(number.serial)
        } else {
            None
        };
        let index = idx::read(&document).map_err(|r| refusal(&r))?.index;
        let meta = &index.marketplace;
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
                index: &document,
                index_commit: &fetched.commit,
                serial: serial.and_then(|n| i64::try_from(n).ok()),
                index_sha256: &fetched.sha256(),
                checked_at: cx.now(),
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
                "plugins": index.plugins.len(),
            }),
        )
        .await?;
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(self.market_view(&row, true))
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
        // The number of a signed index stays: when the marketplace comes back with its keys, an
        // older list is still an older list.
        let kept = !plugins.is_empty() || row.serial.is_some();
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

/// The JSON of an index and whose it is. What it offers is read later, after its number.
fn open(fetched: &FetchedIndex) -> Result<(serde_json::Value, idx::Head), PluginsError> {
    let document = fetched.document().map_err(|r| refusal(&r))?;
    let head = idx::read_head(&document).map_err(|r| refusal(&r))?;
    Ok((document, head))
}

/// The number of a signed index, which must have one.
fn number_of(head: &idx::Head, fetched: &FetchedIndex) -> Result<Checkpoint, PluginsError> {
    let serial = head.serial.ok_or_else(|| {
        refusal(&Refusal::IndexInvalid {
            pointer: "/serial".into(),
            message: "a signed index needs a number".into(),
        })
    })?;
    Ok(Checkpoint {
        serial,
        sha256: fetched.sha256(),
    })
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
            let (document, head) = open(&fetched)?;
            if !head.keys.is_empty() {
                number_of(&head, &fetched)?;
            }
            let index = idx::read(&document).map_err(|r| refusal(&r))?.index;
            let meta = &index.marketplace;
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
                plugins: index
                    .plugins
                    .iter()
                    .map(|p| plugin_dto(p, &core, None, &index.marketplace.id, &catalog))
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
        let admin = gate_admin_read(cx).is_ok();
        Ok(std::iter::once(self.official_view(official, admin))
            .chain(others.map(|r| self.market_view(r, admin)))
            .collect())
    }

    async fn marketplace_get(&self, cx: &Ctx, id: &str) -> Result<MarketplaceView, PluginsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let row = self.market_row(&mut tx, id).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let admin = gate_admin_read(cx).is_ok();
        Ok(row.map_or_else(
            || self.official_view(None, admin),
            |r| self.market_view(&r, admin),
        ))
    }

    async fn marketplace_plugins(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<MarketplacePluginList, PluginsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let row = self.market_row(&mut tx, id).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let catalog = self.catalog(&mut tx).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let core = self.deps.policy.core_version();
        let Some(index) = row.and_then(|r| self.stored_index(&r)) else {
            return Ok(MarketplacePluginList::default());
        };
        let items = index.index.plugins.iter().map(|p| {
            let row = rows.iter().find(|r| r.id == p.id);
            plugin_dto(p, &core, row, id, &catalog)
        });
        Ok(MarketplacePluginList {
            items: items.collect(),
            left_out: index
                .left_out
                .into_iter()
                .map(|l| MarketplaceLeftOut {
                    plugin: l.plugin,
                    version: l.version,
                })
                .collect(),
        })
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
                        .and_then(|i| i.index.plugin(&p.plugin_id))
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
        let plugins = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let pending = repo::pending_builds(&mut tx, id).await.map_err(sqlx_err)?;
        let catalog = self.catalog(&mut tx).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let first_party = self.is_official(id) || id == crate::install::FIRST_PARTY;
        let plugins: Vec<UsagePlugin> = plugins
            .into_iter()
            .filter(|p| p.marketplace_id == id)
            .filter_map(|p| {
                let state = PluginState::parse(&p.state).filter(|s| *s != PluginState::Purged)?;
                Some(UsagePlugin {
                    name: catalog.display_name(&p.id),
                    plugin_id: p.id,
                    version: p.installed_version,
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
        let result = self.refresh_inner(cx, id, &input, ReadFor::Somebody).await;
        self.audited(cx, "marketplace_refresh", result).await
    }

    async fn marketplace_remove(&self, cx: &Ctx, id: &str) -> Result<(), PluginsError> {
        gate(cx, true)?;
        let result = self.remove_inner(cx, id).await;
        self.audited(cx, "marketplace_remove", result).await
    }
}
