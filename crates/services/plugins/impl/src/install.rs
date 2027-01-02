//! Plan, install and upgrade (ADR-0115 sections 4 and 5, PL3b D2 to D8, D13, D14).
//!
//! The order is fixed: read the stored index and the installed state, fetch and verify the
//! pinned version (signature policy, commit pin, archive hash), read and compare the manifest,
//! build the plan, check the admin's approval against the plan the server just computed, publish
//! the verified bytes to the content-addressed store, then change the database in one
//! transaction that takes the install lock and every plugin row lock and checks everything
//! again.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::AuditOutcome;
use wrapt_plugin_sdk::PLUGIN_API;
use wrapt_plugin_sdk::directory::{changed_keys, removed_keys};
use wrapt_plugin_sdk::git::Source;
use wrapt_plugin_sdk::manifest::{self, Manifest, Options, Permissions, Tier};
use wrapt_plugin_sdk::marketplace::{self as idx, PluginEntry, Reading, VersionEntry};
use wrapt_plugin_sdk::package;
use wrapt_plugin_sdk::process::{PROTOCOL, platform};
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugins_api::{
    DataCollectionView, DependencyCheck, EndpointChangeView, InstallOutcome, InstallPlan,
    InstallRequest, PendingBuild, PermissionDiffView, PermissionListDiff, PlanOutcome, PlanRequest,
    PluginInstallService, PluginState, PluginsError, ServiceCredentials, SignatureStatus,
    UpgradeRequest,
};

use crate::audit;
use crate::catalog::PluginCatalog;
use crate::content::{self, Effective};
use crate::error::{db, internal, refusal, refusal_with, sqlx_err};
use crate::fetch::{self, Pins, Release, Staged, Verified};
use crate::process::repo::{self as programs, Before, Step};
use crate::process::{Fetched, to_the_end};
use crate::repo::{self, MarketRow, PluginRow, VersionWrite};
use crate::service::{Plugins, gate};
use crate::service_tier::repo as tier_repo;

pub(crate) const FIRST_PARTY: &str = "first-party";

/// Which entry point asked.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Plan,
    Install,
    Upgrade,
}

/// Everything one run learned before it touches the database for writing.
pub(crate) struct Resolved {
    market: String,
    /// The approved signer keys the verification above used (empty for an unsigned marketplace).
    keys: BTreeSet<String>,
    entry: PluginEntry,
    version: VersionEntry,
    manifest: Manifest,
    manifest_json: serde_json::Value,
    release: Release,
    /// The checked archive of a process plugin; unpacked after approval.
    package: Option<Arc<Fetched>>,
    /// The validated content extracted to staging (content tier only); published after approval.
    staged: Option<Arc<Staged>>,
    /// The installed version when the plugin already exists (an upgrade).
    pub(crate) installed: Option<String>,
    plan: InstallPlan,
}

/// A plugin in the stored index, next to what else the index says.
struct Offered {
    index: Reading,
    entry: PluginEntry,
}

impl Offered {
    /// The version to install: the one that is asked for, or the newest for this Wrapt.
    fn choose(
        &self,
        core: &semver::Version,
        requested: Option<&str>,
    ) -> Result<&VersionEntry, PluginsError> {
        self.index
            .choose_version(&self.entry, core, PLUGIN_API, requested)
            .map_err(|r| refusal(&r))
    }
}

fn kebab<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Whether the index pins these bytes for the version: one hash, or one for each platform.
pub(crate) fn pins(v: &VersionEntry, sha256: &str) -> bool {
    v.sha256 == sha256 || v.archives.iter().any(|a| a.sha256 == sha256)
}

/// The oldest version that can run on the schema once `r` is installed. A schema never becomes
/// older: a repair may install an older program on it.
fn oldest_program(r: &Resolved, now: Option<&programs::ProgramRow>) -> String {
    let new = r.manifest.database.as_ref().map(|d| &d.oldest_program);
    let now = now.and_then(|p| semver::Version::parse(&p.oldest_program).ok());
    now.as_ref()
        .max(new)
        .map_or_else(|| r.plan.version.clone(), ToString::to_string)
}

/// The manifest must say what the index says (D8), naming the first field that differs.
fn compare_manifest(entry: &PluginEntry, v: &VersionEntry, m: &Manifest) -> Result<(), Refusal> {
    let mismatch = |field: &str| Err(Refusal::ManifestMismatch(field.to_owned()));
    if m.plugin.id != entry.id {
        return mismatch("plugin.id");
    }
    if m.plugin.version != v.version {
        return mismatch("plugin.version");
    }
    if m.plugin.kind != entry.kind {
        return mismatch("plugin.kind");
    }
    if m.plugin.tier != entry.tier {
        return mismatch("plugin.tier");
    }
    if m.compat.wrapt != v.compat.wrapt {
        return mismatch("compat.workplace");
    }
    if m.compat.plugin_api != v.compat.plugin_api {
        return mismatch("compat.plugin_api");
    }
    let declared: BTreeSet<&String> = m.key_prefixes().iter().collect();
    let listed: BTreeSet<&String> = entry.prefixes.iter().collect();
    if declared != listed {
        return mismatch(if m.database.is_some() {
            "database.key_prefixes"
        } else {
            "native.key_prefixes"
        });
    }
    Ok(())
}

fn diff_view(d: &idx::PermissionDiff) -> PermissionDiffView {
    PermissionDiffView {
        lists: d
            .lists
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    PermissionListDiff {
                        added: v.added.clone(),
                        removed: v.removed.clone(),
                    },
                )
            })
            .collect(),
        endpoint: d.endpoint.as_ref().map(|e| EndpointChangeView {
            from: e.from.clone(),
            to: e.to.clone(),
        }),
    }
}

/// The `requires` of `m` against the installed plugins.
fn dependency_plan(
    m: &Manifest,
    rows: &[PluginRow],
    catalog: &PluginCatalog,
) -> Vec<DependencyCheck> {
    m.dependencies
        .requires
        .iter()
        .map(|(id, range)| {
            let row = rows.iter().find(|r| r.id == *id);
            let installed = row.map(|r| r.installed_version.clone());
            let satisfied = row.is_some_and(|r| {
                r.state == PluginState::Enabled.as_str()
                    && semver::Version::parse(&r.installed_version).is_ok_and(|v| range.matches(&v))
            });
            DependencyCheck {
                id: id.clone(),
                name: catalog.display_name(id),
                required: range.to_string(),
                installed,
                satisfied,
            }
        })
        .collect()
}

/// The path of a dependency cycle through `m`, if the installed graph with `m` in place of its
/// installed version has one (a plugin requiring itself included). The candidate graph holds
/// every installed, not purged plugin's `requires` from the catalog, except `m`'s own edges,
/// which are the manifest's.
fn dependency_cycle(m: &Manifest, rows: &[PluginRow], catalog: &PluginCatalog) -> Option<String> {
    let id = &m.plugin.id;
    let edges = |node: &str| -> Vec<String> {
        if node == id {
            return m.dependencies.requires.keys().cloned().collect();
        }
        if rows
            .iter()
            .any(|r| r.id == node && r.state != PluginState::Purged.as_str())
        {
            return catalog.entry(node).requires.into_iter().collect();
        }
        Vec::new()
    };
    // Depth-first from the plugin's own requirements; reaching the plugin again is a cycle.
    let mut stack: Vec<Vec<String>> = vec![vec![id.clone()]];
    let mut seen: BTreeSet<String> = BTreeSet::new();
    while let Some(path) = stack.pop() {
        let Some(last) = path.last() else { continue };
        for next in edges(last) {
            if next == *id {
                let mut shown = path.clone();
                shown.push(next);
                return Some(shown.join(" -> "));
            }
            if seen.insert(next.clone()) {
                let mut longer = path.clone();
                longer.push(next);
                stack.push(longer);
            }
        }
    }
    None
}

/// The checks that depend on what is installed (D6, D8): collisions, dependencies and, on an
/// upgrade, the ranges other plugins hold on this one. `enforce_deps` is false while planning.
fn check_state(
    m: &Manifest,
    tier: Tier,
    existing: bool,
    first_party_ids: &[String],
    rows: &[PluginRow],
    catalog: &PluginCatalog,
    enforce_deps: bool,
) -> Result<(), Refusal> {
    let id = &m.plugin.id;
    if !existing && (rows.iter().any(|r| r.id == *id) || first_party_ids.contains(id)) {
        return Err(Refusal::PluginIdTaken(id.clone()));
    }
    for prefix in m.key_prefixes() {
        if catalog
            .entries()
            .any(|e| e.id != *id && e.key_prefixes.contains(prefix))
        {
            return Err(Refusal::KeyPrefixTaken(prefix.clone()));
        }
    }
    if let Some(path) = dependency_cycle(m, rows, catalog) {
        return Err(Refusal::PluginDependencyCycle(path));
    }
    if enforce_deps && tier != Tier::Native {
        let deps = dependency_plan(m, rows, catalog);
        let missing: Vec<String> = deps
            .iter()
            .filter(|d| {
                d.installed.is_none()
                    || rows
                        .iter()
                        .any(|r| r.id == d.id && r.state != PluginState::Enabled.as_str())
            })
            .map(|d| d.id.clone())
            .collect();
        if !missing.is_empty() {
            return Err(Refusal::PluginDependencyMissing(missing.join(", ")));
        }
        let outside: Vec<String> = deps
            .iter()
            .filter(|d| !d.satisfied)
            .map(|d| {
                format!(
                    "{} {} (installed {})",
                    d.id,
                    d.required,
                    d.installed.as_deref().unwrap_or("none")
                )
            })
            .collect();
        if !outside.is_empty() {
            return Err(Refusal::PluginDependencyIncompatible(outside.join(", ")));
        }
    }
    if existing {
        let broken: Vec<String> = rows
            .iter()
            .filter(|r| r.id != *id && r.state != PluginState::Purged.as_str())
            .filter_map(|r| {
                catalog
                    .entry(&r.id)
                    .ranges
                    .get(id)
                    .filter(|range| !range.matches(&m.plugin.version))
                    .map(|range| format!("{} requires {id} {range}", r.id))
            })
            .collect();
        if !broken.is_empty() {
            return Err(Refusal::PluginDependentIncompatible(broken.join(", ")));
        }
    }
    Ok(())
}

/// What an admin does to build a native plugin in (D6): only steps that exist in the repository.
pub(crate) fn build_instructions(
    plugin_id: &str,
    commit: &str,
    sha256: &str,
    repository: &str,
    subdir: &str,
) -> Vec<String> {
    let from = if subdir.is_empty() {
        "the whole repository".to_owned()
    } else {
        format!("its `{subdir}` directory")
    };
    let path = if subdir.is_empty() { "." } else { subdir };
    vec![
        format!("Check out {repository} at commit {commit} and copy {from} to crates/modules/{plugin_id}/ in the Wrapt source tree."),
        format!("Verify the content hash: `git -c tar.umask=0002 archive --format=tar {commit} -- {path}` piped to `sha256sum` must print {sha256}."),
        "Read the plugin's permissions and the reviewed plan once more; the build grants what the manifest declares.".to_owned(),
        "Run `cargo xtask plugin-lock` to add it to plugins.lock, then `cargo xtask plugin-wiring` to regenerate the wiring, then `cargo xtask plugin-check`.".to_owned(),
        "Build the images and deploy them; the plugin appears as a first-party build plugin after the migration runs.".to_owned(),
    ]
}

impl Plugins {
    /// Installs an opt-in first-party plugin from the build (CM6a D11): inserts its row as
    /// `enabled` with the manifest the build embeds and its approval; nothing is fetched. A plugin
    /// that has a row in any state is `plugin_id_taken` (a disabled or purged one is enabled
    /// through the ordinary state changes, never re-installed).
    async fn install_opt_in(&self, cx: &Ctx, id: &str) -> Result<InstallOutcome, PluginsError> {
        use sha2::Digest as _;
        let entry = self.deps.catalog.entry(id);
        let manifest = entry
            .manifest
            .clone()
            .filter(|_| entry.opt_in)
            .ok_or_else(|| refusal(&Refusal::FirstPartyManaged))?;
        let text = |pointer: &str| {
            manifest
                .pointer(pointer)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let (Some(version), Some(tier), Some(kind)) = (
            text("/plugin/version"),
            text("/plugin/tier"),
            text("/plugin/kind"),
        ) else {
            return Err(refusal(&Refusal::FirstPartyManaged));
        };
        let compat = manifest.get("compat").cloned().unwrap_or_default();
        let permissions = manifest.get("permissions").cloned().unwrap_or_default();
        let sha256 = format!(
            "{:x}",
            sha2::Sha256::digest(manifest.to_string().as_bytes())
        );
        let w = VersionWrite {
            id,
            version: &version,
            commit: "first-party-build",
            sha256: &sha256,
            manifest: &manifest,
            compat: &compat,
            permissions: &permissions,
        };
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        repo::market(&mut tx, FIRST_PARTY)
            .await
            .map_err(sqlx_err)?
            .filter(|m| m.removed_at.is_none())
            .ok_or(PluginsError::NotFound)?;
        let rows = self.rows(&mut tx, true).await.map_err(sqlx_err)?;
        if rows.iter().any(|r| r.id == id) {
            return Err(refusal(&Refusal::PluginIdTaken(id.to_owned())));
        }
        let by = cx.principal().user_id;
        let row = repo::insert_plugin(&mut tx, FIRST_PARTY, &w, &tier, &kind, by)
            .await
            .map_err(sqlx_err)?;
        repo::record_version(&mut tx, &w, by)
            .await
            .map_err(sqlx_err)?;
        audit::record_details(
            &mut tx,
            cx,
            "install",
            AuditOutcome::Success,
            json!({
                "plugin": id,
                "version": version,
                "marketplace": FIRST_PARTY,
                "opt_in": true,
            }),
        )
        .await?;
        let catalog = self.catalog(&mut tx).await?;
        let plugin = Self::view(&catalog, &row);
        tx.commit().await.map_err(|e| db(&e))?;
        self.changed(&row).await;
        self.notify_content(cx, id).await;
        Ok(InstallOutcome::Installed { plugin })
    }

    /// The marketplace `id`, which must be there and usable.
    async fn usable_market(&self, tx: &mut Tx, id: &str) -> Result<MarketRow, PluginsError> {
        let row = repo::market(tx, id).await.map_err(sqlx_err)?;
        self.must_be_available(id, row.as_ref())?;
        row.filter(|r| r.removed_at.is_none())
            .ok_or(PluginsError::NotFound)
    }

    /// What the stored index of `row` says about plugin `id`.
    fn offered(&self, row: &MarketRow, id: &str) -> Result<Option<Offered>, PluginsError> {
        let Some(index) = self.stored_index(row) else {
            return Ok(None);
        };
        let entry = index.find(id).map_err(|r| refusal(&r))?.cloned();
        Ok(entry.map(|entry| Offered { index, entry }))
    }

    /// An id of ours stays ours. Only a marketplace of ours may offer it, as a package, to a build
    /// without the plugin. What the build itself has comes from no marketplace.
    fn may_offer(
        &self,
        market: &repo::MarketRow,
        id: &str,
        entry: Option<&PluginEntry>,
        installed: Option<&PluginRow>,
    ) -> Result<(), PluginsError> {
        let absent = self.deps.catalog.is_absent(id);
        let ours = absent || manifest::RESERVED_IDS.contains(&id);
        let package = entry.is_some_and(|e| e.tier == Tier::Process);
        if market.id == FIRST_PARTY
            || installed.is_some_and(|r| r.marketplace_id == FIRST_PARTY)
            || (ours && !(absent && package && market.trust == FIRST_PARTY))
        {
            return Err(refusal(&Refusal::FirstPartyManaged));
        }
        Ok(())
    }

    /// Reads, fetches, verifies and plans. Nothing is written.
    async fn resolve(
        &self,
        cx: &Ctx,
        market_id: &str,
        id: &str,
        requested: Option<&str>,
        mode: Mode,
    ) -> Result<Resolved, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let market = self.usable_market(&mut tx, market_id).await?;
        let mut rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        rows.retain(|r| !(r.id == id && r.is_purged_program()));
        let catalog = self.catalog(&mut tx).await?;
        let program = programs::one(&mut tx, id).await.map_err(sqlx_err)?;
        let existing = rows.iter().find(|r| r.id == id).cloned();
        let old_manifest = match &existing {
            Some(row) => repo::version_manifest(&mut tx, id, &row.installed_version)
                .await
                .map_err(sqlx_err)?
                .and_then(|v| serde_json::from_value::<Manifest>(v).ok()),
            None => None,
        };
        let old_endpoint = old_manifest
            .as_ref()
            .and_then(|m| m.service.as_ref().map(|s| s.endpoint.clone()));
        let old_directory_keys = old_manifest
            .as_ref()
            .map(|m| m.provides.directory.key_types())
            .unwrap_or_default();
        let old_permissions = old_manifest.map(|m| m.permissions);
        tx.rollback().await.map_err(|e| db(&e))?;

        let offered = self.offered(&market, id)?;
        let entry = offered.as_ref().map(|o| &o.entry);
        self.may_offer(&market, id, entry, existing.as_ref())?;
        match (mode, &existing) {
            (Mode::Install, Some(_)) => {
                return Err(refusal(&Refusal::PluginIdTaken(id.to_owned())));
            }
            (Mode::Upgrade, None) => return Err(PluginsError::NotFound),
            (_, Some(row)) if row.marketplace_id != market_id => {
                return Err(refusal(&Refusal::PluginIdTaken(id.to_owned())));
            }
            _ => {}
        }
        if let Some(row) = &existing {
            match PluginState::parse(&row.state) {
                // The way out when the program that is kept for privacy work does not start: a
                // version that works.
                Some(PluginState::Maintenance) if row.tier != "process" => {
                    return Err(PluginsError::InvalidState("maintenance"));
                }
                Some(PluginState::Purged) => return Err(PluginsError::InvalidState("purged")),
                _ => {}
            }
        }
        let offered = offered.ok_or(PluginsError::NotFound)?;
        let entry = &offered.entry;
        // A runner (kind `runner`, tier `service`) stays as built (PL8 amendment A4): refused
        // here as before. An HTTP service plugin needs identity and the vault.
        if entry.tier == Tier::Service
            && (entry.kind == manifest::Kind::Runner || self.deps.service.is_none())
        {
            return Err(refusal(&Refusal::ServiceTierUnsupported));
        }
        let core = self.deps.policy.core_version();
        let version = offered.choose(&core, requested)?.clone();
        if let Some(row) = &existing
            && semver::Version::parse(&row.installed_version)
                .is_ok_and(|have| version.version <= have)
            && !program
                .as_ref()
                .is_some_and(|p| p.is_repaired_by(&version.version))
        {
            return Err(PluginsError::InvalidState("up_to_date"));
        }
        let mut tx = self.begin(cx).await?;
        let sha = repo::recorded_sha(&mut tx, id, &version.version.to_string())
            .await
            .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        if let Some(sha) = sha
            && !pins(&version, &sha)
        {
            return Err(refusal(&Refusal::VersionRepublished(format!(
                "{id} {}",
                version.version
            ))));
        }
        let keys = self.keys_of(&market);
        let mut package = None;
        let mut verified = None;
        let (release, parsed) = if entry.tier == Tier::Process {
            let ours = market.trust == FIRST_PARTY;
            let (release, fetched) = self.fetch_package(&version, ours).await?;
            let parsed = fetched.manifest.clone();
            package = Some(Arc::new(fetched));
            (release, parsed)
        } else {
            let got = self.fetch_source(entry, &version, &keys).await?;
            let parsed = manifest::parse_with(&got.manifest_text, &Options { first_party: false })
                .map_err(|e| refusal(&Refusal::from_manifest_error(&e)))?;
            let release = Release {
                commit: got.commit.clone(),
                sha256: got.sha256.clone(),
                tag_verified: got.tag_verified,
            };
            verified = Some(got);
            (release, parsed)
        };
        compare_manifest(entry, &version, &parsed).map_err(|r| refusal(&r))?;
        // The values the installed version stored keep their type (ADR-0126 section 7).
        let new_directory_keys = parsed.provides.directory.key_types();
        if let Some((key, _, _)) = changed_keys(&old_directory_keys, &new_directory_keys)
            .into_iter()
            .next()
        {
            return Err(refusal(&Refusal::DirectoryKeyTypeChanged(key)));
        }
        if let Some(key) = removed_keys(&old_directory_keys, &new_directory_keys)
            .into_iter()
            .next()
        {
            return Err(refusal(&Refusal::DirectoryKeyRemoved(key)));
        }
        if !parsed.compat.fits_wrapt(&core)
            || parsed.compat.plugin_api.parse::<u64>().ok() != Some(PLUGIN_API)
        {
            return Err(refusal(&idx::does_not_fit(
                id,
                &version.version,
                &parsed.compat,
                &core,
                PLUGIN_API,
            )));
        }
        check_state(
            &parsed,
            entry.tier,
            existing.is_some(),
            &self.deps.catalog.ids(),
            &rows,
            &catalog,
            mode != Mode::Plan,
        )
        .map_err(|r| refusal(&r))?;
        self.check_paths(&parsed)?;
        if let Some(package) = &package {
            self.check_addresses(package).await?;
        }

        // The endpoint of a service plugin is part of what the admin approves (A6): it is in the
        // diff, so any change widens, and in the digest.
        let new_endpoint = parsed.service.as_ref().map(|s| s.endpoint.as_str());
        // A content plugin is extracted and validated here, before anything is published: a bad
        // file refuses the plan, and what the content brings (hooks in files, MCP servers, the
        // harness block) joins the permissions the admin reviews (PL6, A7, A8).
        let (staged, validated) =
            if let Some(verified) = verified.filter(|_| entry.tier == Tier::Content) {
                let store = self.deps.policy.store_dir();
                let subdir = entry.subdir.clone();
                let manifest = parsed.clone();
                let validator = self.deps.template_validator.clone();
                let (staged, validated) = tokio::task::spawn_blocking(move || {
                    let staged = fetch::stage_content(&verified, &subdir, &store)?;
                    let validated =
                        content::validate_staged(&manifest, &staged.tree, validator.as_ref())?;
                    Ok::<_, Refusal>((staged, validated))
                })
                .await
                .map_err(|e| internal(&e))?
                .map_err(|r| content::content_error(&r))?;
                (Some(Arc::new(staged)), Some(validated))
            } else {
                (None, None)
            };
        let new_eff = content::effective(&parsed, validated.as_ref());
        let old_eff = match &existing {
            Some(row) if row.tier == "content" => {
                let mut tx = self.begin(cx).await?;
                let old = self
                    .validated_of(&mut tx, id, &row.installed_version)
                    .await
                    .ok();
                tx.rollback().await.map_err(|e| db(&e))?;
                match old {
                    Some((m, _, v)) => Some(content::effective(&m, Some(&v))),
                    // Unreadable old files: nothing is known to be approved, so all of it widens.
                    None => old_permissions.map(|permissions| Effective {
                        permissions,
                        extras: std::collections::BTreeMap::new(),
                    }),
                }
            }
            _ => old_permissions.map(|permissions| Effective {
                permissions,
                extras: std::collections::BTreeMap::new(),
            }),
        };
        let mut diff = existing.as_ref().map(|_| new_eff.diff(old_eff.as_ref()));
        if let Some(d) = diff.as_mut() {
            d.endpoint = idx::permission_diff_with_endpoint(
                None,
                old_endpoint.as_deref(),
                &Permissions::default(),
                new_endpoint,
            )
            .endpoint;
        }
        let widened = diff.as_ref().is_some_and(idx::PermissionDiff::widened);
        let requires_approval = if existing.is_some() {
            widened || !self.deps.policy.auto_approve_unwidened_upgrades()
        } else {
            true
        };
        let version_text = version.version.to_string();
        let plan = InstallPlan {
            marketplace: market_id.to_owned(),
            plugin_id: id.to_owned(),
            name: parsed.plugin.name.clone(),
            version: version_text.clone(),
            commit: release.commit.clone(),
            sha256: release.sha256.clone(),
            tier: kebab(&parsed.plugin.tier),
            kind: kebab(&parsed.plugin.kind),
            signature: SignatureStatus {
                marketplace_signed: !keys.is_empty(),
                tag: version.tag.clone(),
                tag_signature_verified: release.tag_verified,
            },
            permissions: new_eff.to_json(),
            dependencies: dependency_plan(&parsed, &rows, &catalog),
            installed_version: existing.as_ref().map(|r| r.installed_version.clone()),
            permission_diff: diff.as_ref().map(diff_view),
            widened,
            requires_approval,
            plan_digest: idx::plan_digest_with_endpoint(
                id,
                &version_text,
                &release.commit,
                &release.sha256,
                &new_eff.digest_permissions(),
                new_endpoint,
            ),
            endpoint: new_endpoint.and_then(idx::normalize_endpoint),
            data_collections: parsed
                .permissions
                .data_collections
                .iter()
                .map(|c| DataCollectionView {
                    name: c.name.clone(),
                    data_class: c.data_class.clone(),
                })
                .collect(),
            outcome: if entry.tier == Tier::Native {
                PlanOutcome::NeedsAdminBuild
            } else {
                PlanOutcome::Installable
            },
            build_steps: if entry.tier == Tier::Native {
                build_instructions(
                    id,
                    &release.commit,
                    &release.sha256,
                    &entry.repository,
                    &entry.subdir,
                )
            } else {
                Vec::new()
            },
        };
        let manifest_json = serde_json::to_value(&parsed).map_err(|e| internal(&e))?;
        Ok(Resolved {
            market: market_id.to_owned(),
            keys: keys.iter().cloned().collect(),
            installed: plan.installed_version.clone(),
            entry: offered.entry,
            version,
            manifest: parsed,
            manifest_json,
            release,
            package,
            staged,
            plan,
        })
    }

    /// Whether `approve` covers the plan; the refusal carries the plan.
    fn approval(plan: &InstallPlan, approve: Option<&str>) -> Result<bool, PluginsError> {
        let given = approve.is_some_and(|a| a == plan.plan_digest);
        if plan.requires_approval && !given {
            let details = serde_json::to_value(plan).map_err(|e| internal(&e))?;
            return Err(refusal_with(&Refusal::PermissionReviewRequired, details));
        }
        Ok(given)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        cx: &Ctx,
        market_id: &str,
        id: &str,
        requested: Option<&str>,
        approve: Option<&str>,
        mode: Mode,
        projects: &[uuid::Uuid],
    ) -> Result<InstallOutcome, PluginsError> {
        let r = Box::pin(self.resolve(cx, market_id, id, requested, mode)).await?;
        let approved = Self::approval(&r.plan, approve)?;
        if let Some(package) = r.package.clone() {
            // Taking a change back halfway is worse than finishing it, so it does not end with
            // the request.
            let hold = self.hold_change()?;
            let (plugins, cx) = (self.clone(), cx.clone());
            return to_the_end(hold, async move {
                plugins.change_program(&cx, &r, &package, approved).await
            })
            .await;
        }
        if r.plan.outcome == PlanOutcome::Installable {
            let store = self.deps.policy.store_dir();
            let sha = r.release.sha256.clone();
            if let Some(staged) = r.staged.clone() {
                tokio::task::spawn_blocking(move || fetch::publish_staged(&staged, &sha, &store))
                    .await
                    .map_err(|e| internal(&e))?
                    .map_err(|e| refusal(&e))?;
            }
            let mut done = self.commit_install(cx, &r, approved, projects, None).await;
            if let Ok(InstallOutcome::Installed { plugin }) = &mut done {
                self.complete(cx, plugin).await;
            }
            return done;
        }
        self.commit_build(cx, &r, approved).await
    }

    /// Opens the install transaction: the advisory lock, then every plugin row (D13), and checks
    /// that the marketplace and the installed state still say what the plan was made from.
    async fn locked(
        &self,
        cx: &Ctx,
        r: &Resolved,
    ) -> Result<(Tx, Vec<PluginRow>, PluginCatalog), PluginsError> {
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        let id = &r.plan.plugin_id;
        let mut rows = self.rows(&mut tx, true).await.map_err(sqlx_err)?;
        rows.retain(|p| !(p.id == *id && p.is_purged_program()));
        let market = self.usable_market(&mut tx, &r.market).await?;
        // The marketplace may have been refreshed since the plan (D13): verification used the
        // keys and the index read then, so what they decided must still hold now.
        if self.keys_of(&market).into_iter().collect::<BTreeSet<_>>() != r.keys {
            return Err(refusal(&Refusal::MarketplaceKeysChanged));
        }
        let offered = self
            .offered(&market, id)?
            .ok_or(PluginsError::InvalidState("changed"))?;
        let fresh = &offered.entry;
        let now = rows.iter().find(|p| p.id == *id);
        self.may_offer(&market, id, Some(fresh), now)?;
        // Re-resolve against the index as it is now, whatever revision it is at: the version
        // must still be installable (not yanked, compatible).
        let requested = r.version.version.to_string();
        offered.choose(&self.deps.policy.core_version(), Some(&requested))?;
        // The verified bytes must still be what the index pins, from where it says.
        let same = fresh
            .versions
            .iter()
            .find(|v| v.version == r.version.version)
            .is_some_and(|v| {
                v.commit == r.version.commit
                    && pins(v, &r.release.sha256)
                    && v.tag == r.version.tag
                    && !v.yanked
            })
            && fresh.repository == r.entry.repository
            && fresh.subdir == r.entry.subdir;
        if !same {
            return Err(PluginsError::InvalidState("changed"));
        }
        if let Some(sha) = repo::recorded_sha(&mut tx, id, &r.plan.version)
            .await
            .map_err(sqlx_err)?
            && !pins(&r.version, &sha)
        {
            return Err(refusal(&Refusal::VersionRepublished(format!(
                "{id} {}",
                r.plan.version
            ))));
        }
        let unchanged = match (&r.installed, now) {
            (None, None) => true,
            (Some(v), Some(p)) => {
                p.installed_version == *v
                    && p.marketplace_id == r.market
                    && (p.state != "maintenance" || p.tier == "process")
                    && p.state != "purged"
            }
            _ => false,
        };
        if !unchanged {
            return Err(if r.installed.is_none() {
                refusal(&Refusal::PluginIdTaken(id.clone()))
            } else {
                PluginsError::InvalidState("changed")
            });
        }
        let catalog = self.catalog(&mut tx).await?;
        check_state(
            &r.manifest,
            r.entry.tier,
            r.installed.is_some(),
            &self.deps.catalog.ids(),
            &rows,
            &catalog,
            true,
        )
        .map_err(|e| refusal(&e))?;
        Ok((tx, rows, catalog))
    }

    fn write_of<'a>(r: &'a Resolved, compat: &'a serde_json::Value) -> VersionWrite<'a> {
        VersionWrite {
            id: &r.plan.plugin_id,
            version: &r.plan.version,
            commit: &r.release.commit,
            sha256: &r.release.sha256,
            manifest: &r.manifest_json,
            compat,
            permissions: &r.plan.permissions,
        }
    }

    /// Downloads and checks the package of a process plugin for the platform of this server.
    /// Nothing is unpacked.
    /// `first_party`: from a marketplace of ours, so the plugin may be one of ours.
    async fn fetch_package(
        &self,
        version: &VersionEntry,
        first_party: bool,
    ) -> Result<(Release, Fetched), PluginsError> {
        let archive = version.archive(platform()).map_err(|r| refusal(&r))?;
        let folder =
            crate::process::staging(&self.deps.policy.store_dir()).map_err(|r| refusal(&r))?;
        let path = fetch::fetch_archive(
            archive,
            self.deps.policy.allow_local_sources(),
            folder.path(),
        )
        .await
        .map_err(|r| refusal(&r))?;
        let read = path.clone();
        let (manifest, web) = tokio::task::spawn_blocking(move || {
            let manifest = package::read_manifest(&read, &Options { first_party })?;
            package::check_migrations(&read, &manifest)?;
            Ok((manifest, package::read_web(&read)?))
        })
        .await
        .map_err(|e| internal(&e))?
        .map_err(|r| refusal(&r))?;
        if let Some(process) = &manifest.process
            && process.protocol != PROTOCOL
        {
            return Err(refusal(&Refusal::ProtocolUnsupported {
                plugin: process.protocol,
                wrapt: PROTOCOL,
            }));
        }
        Ok((
            Release {
                commit: version.commit.clone(),
                sha256: archive.sha256.clone(),
                tag_verified: false,
            },
            Fetched {
                manifest,
                web,
                archive: path,
                _folder: folder,
            },
        ))
    }

    async fn fetch_source(
        &self,
        entry: &PluginEntry,
        version: &VersionEntry,
        keys: &[String],
    ) -> Result<Arc<Verified>, PluginsError> {
        let source = Source::parse(&entry.repository, self.deps.policy.allow_local_sources())
            .map_err(|r| refusal(&r))?;
        let pins = Pins {
            subdir: entry.subdir.clone(),
            tag: version.tag.clone(),
            commit: version.commit.clone(),
            sha256: version.sha256.clone(),
        };
        let keys = keys.to_vec();
        tokio::task::spawn_blocking(move || fetch::fetch_release(&source, &pins, &keys))
            .await
            .map_err(|e| internal(&e))?
            .map(Arc::new)
            .map_err(|r| refusal(&r))
    }

    /// The public paths of a process plugin must be free: neither the server's own nor those of
    /// another plugin.
    fn check_paths(&self, m: &Manifest) -> Result<(), PluginsError> {
        let Some(process) = &m.process else {
            return Ok(());
        };
        let core = self.core_paths.get().cloned().unwrap_or_default();
        let others = self
            .programs
            .get()
            .map(crate::process::Programs::offers)
            .unwrap_or_default();
        let id = &m.plugin.id;
        let taken = process.paths.iter().find(|path| {
            core.iter()
                .any(|own| own.path == **path && own.kept_for.as_ref() != Some(id))
                || others
                    .iter()
                    .filter(|o| o.id != *id)
                    .filter_map(|o| o.manifest.process.as_ref())
                    .any(|p| p.paths.contains(path))
        });
        match taken {
            Some(path) => Err(refusal(&Refusal::PathTaken(path.clone()))),
            None => Ok(()),
        }
    }

    /// The pages of a plugin begin with its name (`/counters`), and so do those of a project
    /// (`/halcyon/tasks`): no project may have the plugin's address.
    async fn check_addresses(&self, package: &Fetched) -> Result<(), PluginsError> {
        let Some(projects) = self.projects.get() else {
            return Ok(());
        };
        let id = &package.manifest.plugin.id;
        for address in crate::process::addresses(id, package.web.as_ref()) {
            let found = projects.find(&address).await.map_err(|e| internal(&e))?;
            // An address that a project had before only leads to the new one.
            if let Some(found) = found.filter(|f| f.renamed_from.is_none()) {
                return Err(refusal(&Refusal::AddressTaken {
                    address,
                    project: found.project.name,
                }));
            }
        }
        Ok(())
    }

    /// Checks everything again and writes down that the change of a process plugin begins.
    pub(crate) async fn begin_program(&self, cx: &Ctx, r: &Resolved) -> Result<(), PluginsError> {
        let (mut tx, _rows, _catalog) = self.locked(cx, r).await?;
        let id = &r.plan.plugin_id;
        let row = programs::one(&mut tx, id).await.map_err(sqlx_err)?;
        if row.as_ref().is_some_and(|p| p.step() != Step::Ready) {
            return Err(PluginsError::InvalidState("being changed"));
        }
        // Another plugin with the same path may be on its way since the plan was made.
        let paths = programs::paths(&r.manifest);
        if let Some(path) = programs::taken_path(&mut tx, id, paths)
            .await
            .map_err(sqlx_err)?
        {
            return Err(refusal(&Refusal::PathTaken(path)));
        }
        let step = if r.installed.is_some() {
            Step::Updating
        } else {
            Step::Installing
        };
        programs::begin(
            &mut tx,
            id,
            step,
            Some(&r.plan.version),
            paths,
            &oldest_program(r, row.as_ref()),
        )
        .await
        .map_err(sqlx_err)?;
        tx.commit().await.map_err(|e| db(&e))
    }

    pub(crate) async fn commit_install(
        &self,
        cx: &Ctx,
        r: &Resolved,
        approved: bool,
        projects: &[uuid::Uuid],
        described: Option<&serde_json::Value>,
    ) -> Result<InstallOutcome, PluginsError> {
        let (mut tx, rows, _catalog) = self.locked(cx, r).await?;
        let by = cx.principal().user_id;
        let compat = serde_json::to_value(&r.manifest.compat).map_err(|e| internal(&e))?;
        let w = Self::write_of(r, &compat);
        let id = &r.plan.plugin_id;
        let row = if let Some(from) = &r.installed {
            repo::record_version(&mut tx, &w, by)
                .await
                .map_err(sqlx_err)?;
            let row = repo::set_installed_version(&mut tx, id, &r.plan.version)
                .await
                .map_err(sqlx_err)?;
            audit::record(&mut tx, cx, "upgrade", id, from, &r.plan.version).await?;
            row
        } else {
            if self.deps.catalog.is_absent(id) {
                repo::give_up_row(&mut tx, id).await.map_err(sqlx_err)?;
            }
            let row = repo::insert_plugin(&mut tx, &r.market, &w, &r.plan.tier, &r.plan.kind, by)
                .await
                .map_err(sqlx_err)?;
            repo::record_version(&mut tx, &w, by)
                .await
                .map_err(sqlx_err)?;
            audit::record_details(
                &mut tx,
                cx,
                "install",
                AuditOutcome::Success,
                json!({
                    "plugin": id,
                    "version": r.plan.version,
                    "marketplace": r.market,
                    "tag_signature_verified": r.plan.signature.tag_signature_verified,
                }),
            )
            .await?;
            row
        };
        if approved {
            audit::record_details(
                &mut tx,
                cx,
                "approve",
                AuditOutcome::Success,
                json!({
                    "plugin": id,
                    "version": r.plan.version,
                    "widened": r.plan.widened,
                }),
            )
            .await?;
        }
        if let Some(described) = described {
            let program = programs::one(&mut tx, id).await.map_err(sqlx_err)?;
            let oldest = oldest_program(r, program.as_ref());
            let before = r.installed.clone().zip(program).map(|(version, p)| Before {
                version,
                oldest_program: p.oldest_program,
                described: p.described,
            });
            programs::installed(&mut tx, id, &oldest, described, before.as_ref())
                .await
                .map_err(sqlx_err)?;
        }
        let catalog = self.catalog(&mut tx).await?;
        let mut plugin = Self::view(&catalog, &row);
        // The service branch (PL8): the token and the signing secret, last, so that only the
        // commit itself can fail after a token was minted.
        let minted = if Self::is_http_service(r) {
            let enabled = rows
                .iter()
                .find(|p| p.id == *id)
                .is_none_or(|p| p.state == PluginState::Enabled.as_str());
            self.service_install_step(cx, &mut tx, r, enabled, projects)
                .await?
        } else {
            None
        };
        if let Err(e) = tx.commit().await {
            if let Some((_, account)) = &minted {
                self.unmint(cx, *account).await;
            }
            return Err(db(&e));
        }
        if r.installed.is_none() {
            self.changed(&row).await;
        }
        if Self::is_http_service(r) {
            // The first health check, best effort: an unreachable service shows as unhealthy and
            // never fails the install (D8).
            self.health_after_commit(cx, id).await;
        }
        plugin.credentials = minted.map(|(creds, _)| creds);
        self.notify_content(cx, id).await;
        Ok(InstallOutcome::Installed { plugin })
    }

    /// Whether the plan is an HTTP service plugin (a runner is not, A4).
    fn is_http_service(r: &Resolved) -> bool {
        r.entry.tier == Tier::Service && r.entry.kind != manifest::Kind::Runner
    }

    /// The service half of an install or upgrade, inside the install transaction (D2, D8, A1,
    /// A6). A first install mints the token and the signing secret with exactly the approved
    /// scopes, data classes and the admin's projects. An upgrade that widens (any list gained an
    /// entry, or the endpoint changed) revokes the old token and, for an enabled plugin, mints a
    /// new one at approval; one that only narrows keeps the token and re-narrows it. A disabled
    /// plugin has no token: enabling mints it.
    async fn service_install_step(
        &self,
        cx: &Ctx,
        tx: &mut Tx,
        r: &Resolved,
        enabled: bool,
        projects: &[uuid::Uuid],
    ) -> Result<Option<(ServiceCredentials, uuid::Uuid)>, PluginsError> {
        let id = &r.plan.plugin_id;
        let perms = &r.manifest.permissions;
        if r.installed.is_none() {
            return self
                .mint_credentials(cx, tx, id, perms, projects)
                .await
                .map(Some);
        }
        let live = tier_repo::live_credential(tx, id).await.map_err(sqlx_err)?;
        let kept: Vec<uuid::Uuid> = live
            .as_ref()
            .map(|c| c.project_ids.clone())
            .unwrap_or_default();
        if r.plan.widened {
            self.revoke_credentials(cx, tx, id).await?;
            if enabled {
                return self
                    .mint_credentials(cx, tx, id, perms, &kept)
                    .await
                    .map(Some);
            }
            return Ok(None);
        }
        if let Some(live) = live {
            let spec = crate::service_tier::credentials::account_spec(id, perms, &kept);
            self.service_tier()?
                .identity
                .renarrow(cx, live.service_account_id, &spec)
                .await?;
            // A narrowing upgrade also cancels what is queued (A7): the plugin is not told about
            // what it can no longer read, and nothing queued under the old reach is sent.
            tier_repo::cancel_open_deliveries(tx, id, "cancelled_unauthorized", cx.now())
                .await
                .map_err(sqlx_err)?;
        }
        Ok(None)
    }

    async fn commit_build(
        &self,
        cx: &Ctx,
        r: &Resolved,
        approved: bool,
    ) -> Result<InstallOutcome, PluginsError> {
        let (mut tx, _rows, _catalog) = self.locked(cx, r).await?;
        let by = cx.principal().user_id;
        let compat = serde_json::to_value(&r.manifest.compat).map_err(|e| internal(&e))?;
        let w = Self::write_of(r, &compat);
        let instructions = build_instructions(
            &r.plan.plugin_id,
            &r.plan.commit,
            &r.plan.sha256,
            &r.entry.repository,
            &r.entry.subdir,
        );
        let stored = serde_json::to_value(&instructions).map_err(|e| internal(&e))?;
        let requested_at = repo::upsert_pending_build(&mut tx, &r.market, &w, by, &stored)
            .await
            .map_err(sqlx_err)?;
        audit::record_details(
            &mut tx,
            cx,
            "build_requested",
            AuditOutcome::Success,
            json!({
                "plugin": r.plan.plugin_id,
                "version": r.plan.version,
                "marketplace": r.market,
            }),
        )
        .await?;
        if approved {
            audit::record_details(
                &mut tx,
                cx,
                "approve",
                AuditOutcome::Success,
                json!({
                    "plugin": r.plan.plugin_id,
                    "version": r.plan.version,
                    "widened": r.plan.widened,
                }),
            )
            .await?;
        }
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(InstallOutcome::NeedsAdminBuild {
            instructions,
            pending: PendingBuild {
                plugin_id: r.plan.plugin_id.clone(),
                version: r.plan.version.clone(),
                marketplace: r.market.clone(),
                commit: r.plan.commit.clone(),
                sha256: r.plan.sha256.clone(),
                requested_at,
            },
        })
    }
}

#[async_trait]
impl PluginInstallService for Plugins {
    async fn plugin_plan(&self, cx: &Ctx, input: PlanRequest) -> Result<InstallPlan, PluginsError> {
        gate(cx, true)?;
        let result = self
            .resolve(
                cx,
                &input.marketplace,
                &input.id,
                input.version.as_deref(),
                Mode::Plan,
            )
            .await
            .map(|r| r.plan);
        self.audited(cx, "plan", result).await
    }

    async fn plugin_install(
        &self,
        cx: &Ctx,
        input: InstallRequest,
    ) -> Result<InstallOutcome, PluginsError> {
        gate(cx, true)?;
        // An opt-in first-party connector is already in the build: installing it records it
        // (CM6a D11). Everything else of the first-party marketplace stays refused below.
        if input.marketplace == FIRST_PARTY && self.deps.catalog.entry(&input.id).opt_in {
            let result = self.install_opt_in(cx, &input.id).await;
            return self.audited(cx, "install", result).await;
        }
        let result = Box::pin(self.run(
            cx,
            &input.marketplace,
            &input.id,
            input.version.as_deref(),
            input.approve.as_deref(),
            Mode::Install,
            &input.projects,
        ))
        .await;
        self.audited(cx, "install", result).await
    }

    async fn plugin_upgrade(
        &self,
        cx: &Ctx,
        id: &str,
        input: UpgradeRequest,
    ) -> Result<InstallOutcome, PluginsError> {
        gate(cx, true)?;
        let result = async {
            let mut tx = self.begin(cx).await?;
            let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
            tx.rollback().await.map_err(|e| db(&e))?;
            let market = rows
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.marketplace_id.clone())
                .ok_or(PluginsError::NotFound)?;
            Box::pin(self.run(
                cx,
                &market,
                id,
                input.version.as_deref(),
                input.approve.as_deref(),
                Mode::Upgrade,
                &[],
            ))
            .await
        }
        .await;
        self.audited(cx, "upgrade", result).await
    }
}
