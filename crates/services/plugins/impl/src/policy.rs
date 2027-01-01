//! The instance settings the marketplace flow reads (PL3b D5, D6, D7): the composition root
//! implements [`PluginsPolicy`] over the settings registry, so this crate does not depend on it.

use std::path::PathBuf;

/// What the marketplace flow takes from the instance settings and the build.
pub trait PluginsPolicy: Send + Sync {
    /// `plugins.allow_local_sources` (default false): a local path or `file://` source.
    fn allow_local_sources(&self) -> bool;
    /// `plugins.store_dir`: where installed content lives (`<dir>/by-hash/<sha256>`).
    fn store_dir(&self) -> PathBuf;
    /// `plugins.auto_approve_unwidened_upgrades` (default false): an upgrade that adds no
    /// permission needs no approval.
    fn auto_approve_unwidened_upgrades(&self) -> bool;
    /// `plugins.check_updates` (default true): the server reads the list of each marketplace once
    /// a day.
    fn check_updates(&self) -> bool;
    /// The version of the running core, for `Compat::fits_wrapt`.
    fn core_version(&self) -> semver::Version;
}

/// Fixed values: the defaults of the settings, and what tests set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticPolicy {
    /// See [`PluginsPolicy::allow_local_sources`].
    pub allow_local_sources: bool,
    /// See [`PluginsPolicy::store_dir`].
    pub store_dir: PathBuf,
    /// See [`PluginsPolicy::auto_approve_unwidened_upgrades`].
    pub auto_approve_unwidened_upgrades: bool,
    /// See [`PluginsPolicy::check_updates`].
    pub check_updates: bool,
    /// See [`PluginsPolicy::core_version`].
    pub core_version: semver::Version,
}

impl Default for StaticPolicy {
    fn default() -> Self {
        Self {
            allow_local_sources: false,
            store_dir: PathBuf::from(DEFAULT_STORE_DIR),
            auto_approve_unwidened_upgrades: false,
            check_updates: true,
            core_version: semver::Version::new(0, 1, 0),
        }
    }
}

/// The default of `plugins.store_dir` for a local run.
pub const DEFAULT_STORE_DIR: &str = "var/plugins";

impl PluginsPolicy for StaticPolicy {
    fn allow_local_sources(&self) -> bool {
        self.allow_local_sources
    }
    fn store_dir(&self) -> PathBuf {
        self.store_dir.clone()
    }
    fn auto_approve_unwidened_upgrades(&self) -> bool {
        self.auto_approve_unwidened_upgrades
    }
    fn check_updates(&self) -> bool {
        self.check_updates
    }
    fn core_version(&self) -> semver::Version {
        self.core_version.clone()
    }
}
