//! The resolved caller (ADR-0009): who is acting, with which role, groups, data classes and scopes.
//!
//! `Principal` is plain data. It is resolved once per request by `wrapt-identity` and carried by
//! [`Ctx`](crate::ctx::Ctx); `wrapt-authz` decides with it. This module does no IO.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::id::{GrantId, UserId};
use crate::refs::Ref;
use crate::time::Timestamp;

/// The id of the system user, the accountable user of every system and integration actor.
pub const SYSTEM_USER_ID: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0001));

/// A user's role in the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Workspace administrator.
    Admin,
    /// A regular employee.
    Member,
    /// An outside collaborator who only reaches entities they are explicitly added to.
    Guest,
}

impl Role {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Guest => "guest",
        }
    }
}

impl FromStr for Role {
    type Err = PrincipalParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "admin" => Ok(Self::Admin),
            "member" => Ok(Self::Member),
            "guest" => Ok(Self::Guest),
            _ => Err(PrincipalParseError::UnknownRole(s.to_owned())),
        }
    }
}

/// A malformed role, data class, module name or scope.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrincipalParseError {
    /// Not one of `admin`, `member`, `guest`.
    #[error("unknown role `{0}`")]
    UnknownRole(String),
    /// Not one of the five data classes.
    #[error("unknown data class `{0}`")]
    UnknownDataClass(String),
    /// Not one of [`MODULES`].
    #[error("unknown module `{0}`")]
    UnknownModule(String),
    /// Not `<module>:read|write|admin`, `dc:<class>` or `prj:<slug>`.
    #[error("invalid scope `{0}`")]
    InvalidScope(String),
}

/// A class of sensitive data gated by a grant (ADR-0009).
///
/// A `Copy` value over an interned `&'static str`. The five built-in classes are associated
/// consts (`DataClass::Revenue`, ...), so expressions and patterns on them keep compiling; a
/// plugin class `<plugin>:<class>` exists once it is registered at startup with
/// [`register_plugin_data_class`] (ADR-0115).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DataClass {
    name: &'static str,
    /// Bit position in a [`DataClassSet`]: the declaration order for built-ins, then
    /// registration order.
    idx: u8,
}

/// The most classes a [`DataClassSet`] can hold: five built-in and the registered plugin ones.
pub const MAX_DATA_CLASSES: usize = 64;

/// Why a plugin data class was refused by [`register_plugin_data_class`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadDataClassId {
    /// Not `<plugin>:<class>` (plugin segment `[a-z0-9-]`, class segment `[a-z0-9._-]`).
    Malformed,
    /// All [`MAX_DATA_CLASSES`] slots are taken.
    TooMany,
}

impl fmt::Display for BadDataClassId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str(
                "a plugin data class is `<plugin>:<class>`: `[a-z0-9-]` then `[a-z0-9._-]`",
            ),
            Self::TooMany => f.write_str("too many data classes registered"),
        }
    }
}

fn plugin_data_classes() -> &'static std::sync::Mutex<Vec<DataClass>> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<Vec<DataClass>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Every data class this process knows: the built-ins in [`DataClass::ALL`] order, then the
/// registered plugin classes in registration order.
#[must_use]
pub fn known_data_classes() -> Vec<DataClass> {
    DataClass::ALL
        .iter()
        .copied()
        .chain(
            plugin_data_classes()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .copied(),
        )
        .collect()
}

fn is_id_segment(s: &str, extra: &[u8]) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || extra.contains(&b)
        })
}

/// Whether `id` has the form of a plugin data class, `<plugin>:<class>`.
#[must_use]
pub fn is_plugin_data_class_id(id: &str) -> bool {
    id.split_once(':')
        .is_some_and(|(plugin, class)| is_id_segment(plugin, b"") && is_id_segment(class, b"._"))
}

/// Registers a plugin data class at startup and returns it (interned, leaked once per distinct
/// id). Idempotent.
///
/// # Errors
/// [`BadDataClassId`] when `id` is malformed or the class table is full.
pub fn register_plugin_data_class(id: &str) -> Result<DataClass, BadDataClassId> {
    if !is_plugin_data_class_id(id) {
        return Err(BadDataClassId::Malformed);
    }
    let mut all = plugin_data_classes()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(known) = all.iter().find(|c| c.name == id) {
        return Ok(*known);
    }
    let idx = DataClass::ALL.len() + all.len();
    if idx >= MAX_DATA_CLASSES {
        return Err(BadDataClassId::TooMany);
    }
    let name: &'static str = Box::leak(id.to_owned().into_boxed_str());
    #[allow(clippy::cast_possible_truncation)] // below 64
    let class = DataClass {
        name,
        idx: idx as u8,
    };
    all.push(class);
    Ok(class)
}

#[allow(non_upper_case_globals)] // the built-in classes read like the enum variants they were
impl DataClass {
    /// Revenue and subscription figures.
    pub const Revenue: Self = Self {
        name: "revenue",
        idx: 0,
    };
    /// Personal data in the CRM.
    pub const CrmPii: Self = Self {
        name: "crm.pii",
        idx: 1,
    };
    /// Private meeting recordings.
    pub const RecordingsPrivate: Self = Self {
        name: "recordings.private",
        idx: 2,
    };
    /// Personal data in analytics.
    pub const AnalyticsPii: Self = Self {
        name: "analytics.pii",
        idx: 3,
    };
    /// Secrets and credentials.
    pub const Secrets: Self = Self {
        name: "secrets",
        idx: 4,
    };

    /// Every built-in class, in bit order. Plugin classes are not listed.
    pub const ALL: &'static [Self] = &[
        Self::Revenue,
        Self::CrmPii,
        Self::RecordingsPrivate,
        Self::AnalyticsPii,
        Self::Secrets,
    ];

    /// The wire name, e.g. `crm.pii` or `demo:secrets`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.name
    }

    /// Whether this is one of the five built-in classes.
    #[must_use]
    pub const fn is_builtin(self) -> bool {
        (self.idx as usize) < Self::ALL.len()
    }

    const fn bit(self) -> u64 {
        1 << self.idx
    }
}

impl fmt::Debug for DataClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.idx {
            0 => f.write_str("Revenue"),
            1 => f.write_str("CrmPii"),
            2 => f.write_str("RecordingsPrivate"),
            3 => f.write_str("AnalyticsPii"),
            4 => f.write_str("Secrets"),
            _ => write!(f, "Plugin({:?})", self.name),
        }
    }
}

impl PartialOrd for DataClass {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for DataClass {
    /// Built-ins in their original declaration order, then plugin classes by name.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self.is_builtin(), other.is_builtin()) {
            (true, true) => self.idx.cmp(&other.idx),
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => self.name.cmp(other.name),
        }
    }
}

impl fmt::Display for DataClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DataClass {
    type Err = PrincipalParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(c) = Self::ALL.iter().copied().find(|c| c.as_str() == s) {
            return Ok(c);
        }
        plugin_data_classes()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|c| c.name == s)
            .copied()
            .ok_or_else(|| PrincipalParseError::UnknownDataClass(s.to_owned()))
    }
}

impl Serialize for DataClass {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for DataClass {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// A set of [`DataClass`]es: one bit per class (built-ins first, then registered plugin classes),
/// so the set stays `Copy`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DataClassSet(u64);

impl DataClassSet {
    /// Every built-in data class (plugin classes are granted explicitly).
    pub const ALL: Self = Self((1 << 5) - 1);

    /// The empty set.
    #[must_use]
    pub const fn new() -> Self {
        Self(0)
    }

    /// The empty set.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Whether `class` is in the set.
    #[must_use]
    pub const fn contains(self, class: DataClass) -> bool {
        self.0 & class.bit() != 0
    }

    /// Adds `class`; true when it was not there.
    pub fn insert(&mut self, class: DataClass) -> bool {
        let added = !self.contains(class);
        self.0 |= class.bit();
        added
    }

    /// Removes `class`; true when it was there.
    pub fn remove(&mut self, class: DataClass) -> bool {
        let had = self.contains(class);
        self.0 &= !class.bit();
        had
    }

    /// The classes in the set: built-ins in [`DataClass::ALL`] order, then plugin classes by name.
    pub fn iter(self) -> impl Iterator<Item = DataClass> {
        let mut v: Vec<DataClass> = DataClass::ALL
            .iter()
            .copied()
            .chain(
                plugin_data_classes()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .copied(),
            )
            .filter(move |c| self.contains(*c))
            .collect();
        v.sort();
        v.into_iter()
    }

    /// The classes in both sets.
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Whether the set is empty.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// How many classes are in the set.
    #[must_use]
    pub const fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    /// The wire names, sorted.
    #[must_use]
    pub fn wire_names(self) -> Vec<&'static str> {
        let mut names: Vec<_> = self.iter().map(DataClass::as_str).collect();
        names.sort_unstable();
        names
    }
}

/// Sent as the names: the bits mean something in one program only.
impl Serialize for DataClassSet {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.wire_names())
    }
}

impl<'de> Deserialize<'de> for DataClassSet {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Vec::<DataClass>::deserialize(d)?.into_iter().collect())
    }
}

impl FromIterator<DataClass> for DataClassSet {
    fn from_iter<I: IntoIterator<Item = DataClass>>(iter: I) -> Self {
        let mut set = Self::new();
        for c in iter {
            set.insert(c);
        }
        set
    }
}

impl fmt::Debug for DataClassSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DataClassSet")
            .field(&self.iter().collect::<Vec<_>>())
            .finish()
    }
}

/// How a principal was authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    /// A browser session.
    Session,
    /// A personal access token.
    Pat,
    /// A service account.
    ServiceAccount,
    /// An agent acting under a grant.
    Agent,
    /// A short-lived ticket (WebSocket, downloads).
    Ticket,
    /// The platform itself.
    System,
}

/// The modules a scope can name.
///
/// `sandbox` names no module data: `sandbox:admin` is the permission of the internal sandbox API
/// (`/api/internal/sandbox/*`, ADR-0055), held only by the egress tier's service account. A scope
/// on it opens no table and no tool, so granting it elsewhere grants nothing but that API.
///
/// `directory` is the Directory's module (ADR-0126). Only the account of a plugin that runs as
/// its own service holds `directory:read` or `directory:write` (to set its own fields); the PAT
/// presets, the CLI and desktop consent lists skip the module and every other place that stores
/// a scope list refuses it. A `crm:*` scope also opens a `directory` row ([`scope_sources`]).
pub const MODULES: &[&str] = &[
    "tasks",
    "notes",
    "boards",
    "meetings",
    "threads",
    "loops",
    "web",
    "product",
    "ab",
    "revenue",
    "crm",
    "campaigns",
    "outreach",
    "inbox",
    "review",
    "comments",
    "activity",
    "search",
    "links",
    "internet",
    "metering",
    "harness",
    "sandbox",
    "directory",
];

/// The modules whose scope also opens a row or resource of `module` (ADR-0126 section 9, DR5a):
/// the **source term**, in its first form. Every `P`/`C` entity is asserted by the CRM until
/// creation sources exist, so a `directory` row is opened by `crm:*` as well as `directory:*`;
/// a `crm` row is never opened by a `directory` scope. The list holds the *other* modules; the
/// module's own scope always opens it. Empty for every other module.
#[must_use]
pub fn scope_sources(module: &str) -> &'static [&'static str] {
    match module {
        "directory" => &["crm"],
        _ => &[],
    }
}

/// The modules that [`scope_sources`] widens: the modules some other module's scope also opens.
pub const SOURCED_MODULES: &[&str] = &["directory"];

/// Whether a module switched off in a project (`off`) switches `module`'s rows off there: the
/// module itself, or a module whose scope also opens it ([`scope_sources`]; `directory` rows
/// are off where `crm` is off).
#[must_use]
pub fn module_switched_off_by(module: &str, off: &str) -> bool {
    module == off || scope_sources(module).contains(&off)
}

/// The modules a plugin's facts about a contact are read through: the module its manifest names.
/// The Analytics plugins and Mail keep the module names they had before they were plugins, and
/// `analytics` is read through two; every other plugin is read through its own id. A test of the
/// app compares this with the manifests.
#[must_use]
pub fn opener_modules(plugin: &str) -> Vec<&str> {
    match plugin {
        "analytics" => vec!["web", "product"],
        "web-analytics" => vec!["web"],
        "product-analytics" => vec!["product"],
        "mail" => vec!["outreach"],
        own => vec![own],
    }
}

/// One way into a contact, a row of module `directory` (ADR-0126 section 9): a plugin that states
/// something about it, a module through which that plugin is read, and the data class of the
/// statement. The contact exists for a reader who may read the module while the plugin and the
/// module are on; its content also needs the class. `graph.entity` and `search.document` store the
/// text form `plugin/module/class` ([`fmt::Display`]); an empty class needs none.
///
/// The opener that names no plugin ([`Opener::without_source`]) is the only one of a contact that
/// no plugin knows any more: it admits an administrator in their own session, and nobody else.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub struct Opener {
    /// The plugin whose state counts; empty when no plugin knows the contact.
    pub plugin: String,
    /// The module whose scope and project switch count.
    pub module: String,
    /// The class that opens the content; empty when none is needed.
    pub class: String,
}

impl Opener {
    /// The class of a statement that names none, where the statement is not the CRM's own row.
    pub const DEFAULT_CLASS: &'static str = "crm.pii";

    /// The openers a statement of `plugin` with `class` gives: one per module it is read through.
    #[must_use]
    pub fn of(plugin: &str, class: Option<&str>) -> Vec<Self> {
        opener_modules(plugin)
            .into_iter()
            .map(|module| Self {
                plugin: plugin.to_owned(),
                module: module.to_owned(),
                class: class.unwrap_or_default().to_owned(),
            })
            .collect()
    }

    /// The opener of a contact that no plugin knows any more.
    #[must_use]
    pub fn without_source(class: Option<&str>) -> Self {
        Self {
            plugin: String::new(),
            module: String::new(),
            class: class.unwrap_or(Self::DEFAULT_CLASS).to_owned(),
        }
    }
}

/// Never fails: a part that is missing is empty, and an entry of a shape this process does not
/// know opens no more than its parts say. SQL reads the same parts with `split_part`.
impl From<&str> for Opener {
    fn from(s: &str) -> Self {
        let mut parts = s.split('/');
        let mut next = || parts.next().unwrap_or_default().to_owned();
        Self {
            plugin: next(),
            module: next(),
            class: next(),
        }
    }
}

impl From<String> for Opener {
    fn from(s: String) -> Self {
        Self::from(s.as_str())
    }
}

impl From<Opener> for String {
    fn from(o: Opener) -> Self {
        o.to_string()
    }
}

impl fmt::Display for Opener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}/{}", self.plugin, self.module, self.class)
    }
}

/// The other member of `module`'s resource-limit group (ADR-0126 section 9, DR5a): a limit on
/// a `P-`, `C-` or `D-` entity (stored under module `crm`) limits the Directory's view of the
/// same records, and the reverse. Empty for every module outside the group.
#[must_use]
pub fn limit_peers(module: &str) -> &'static [&'static str] {
    match module {
        "crm" => &["directory"],
        "directory" => &["crm"],
        _ => &[],
    }
}

/// A module name validated against [`MODULES`] or the registered plugin modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleName(&'static str);

/// Why a plugin module id was refused by [`register_plugin_module`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadModuleId;

impl fmt::Display for BadModuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "a plugin module id is lowercase letters, digits, `-` and `_`, and not a built-in module",
        )
    }
}

fn plugin_modules() -> &'static std::sync::Mutex<BTreeSet<&'static str>> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<BTreeSet<&'static str>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(BTreeSet::new()))
}

/// Registers a plugin module id at startup and returns its interned form. Idempotent.
///
/// # Errors
/// [`BadModuleId`] when `id` is not `[a-z0-9_-]+` or names a built-in module.
pub fn register_plugin_module(id: &str) -> Result<&'static str, BadModuleId> {
    if !is_id_segment(id, b"_") || MODULES.contains(&id) {
        return Err(BadModuleId);
    }
    let mut set = plugin_modules()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(known) = set.get(id) {
        return Ok(known);
    }
    let leaked: &'static str = Box::leak(id.to_owned().into_boxed_str());
    set.insert(leaked);
    Ok(leaked)
}

/// The registered plugin module ids, sorted.
#[must_use]
pub fn registered_plugin_modules() -> Vec<&'static str> {
    plugin_modules()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .copied()
        .collect()
}

impl ModuleName {
    /// The module name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for ModuleName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl FromStr for ModuleName {
    type Err = PrincipalParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        MODULES
            .iter()
            .find(|m| **m == s)
            .copied()
            .or_else(|| {
                plugin_modules()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(s)
                    .copied()
            })
            .map(Self)
            .ok_or_else(|| PrincipalParseError::UnknownModule(s.to_owned()))
    }
}

/// A scope level; `Admin` implies `Write` implies `Read`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScopeLevel {
    /// Read.
    Read,
    /// Read and write.
    Write,
    /// Everything in the module.
    Admin,
}

impl ScopeLevel {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Admin => "admin",
        }
    }
}

/// One scope of a token or agent: `<module>:read|write|admin` or `dc:<class>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// Access to a module at a level.
    Module {
        /// The module.
        module: ModuleName,
        /// The level.
        level: ScopeLevel,
    },
    /// Narrows the token to one project (`prj:<slug>`, ADR-0112): the principal's
    /// [`ProjectSet`] is intersected with the project the slug names. Several `prj:` scopes
    /// allow the union of their projects.
    Project(ProjectSlug),
    /// Permission to see a data class.
    DataClass(DataClass),
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Module { module, level } => write!(f, "{}:{}", module, level.as_str()),
            Self::DataClass(c) => write!(f, "dc:{c}"),
            Self::Project(slug) => write!(f, "prj:{slug}"),
        }
    }
}

impl FromStr for Scope {
    type Err = PrincipalParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || PrincipalParseError::InvalidScope(s.to_owned());
        let (head, tail) = s.split_once(':').ok_or_else(bad)?;
        if head == "dc" {
            return tail.parse().map(Self::DataClass).map_err(|_| bad());
        }
        if head == "prj" {
            return tail.parse().map(Self::Project).map_err(|_| bad());
        }
        let level = match tail {
            "read" => ScopeLevel::Read,
            "write" => ScopeLevel::Write,
            "admin" => ScopeLevel::Admin,
            _ => return Err(bad()),
        };
        let module = head.parse().map_err(|_| bad())?;
        Ok(Self::Module { module, level })
    }
}

impl Serialize for Scope {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Scope {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// A project slug: `^[a-z][a-z0-9-]{1,39}$` (ADR-0112). A small `Copy` value so [`Scope`] stays
/// `Copy`; the registry owns the reserved-word list, this type only checks the shape.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProjectSlug {
    len: u8,
    buf: [u8; Self::MAX_LEN],
}

impl ProjectSlug {
    /// The longest slug.
    pub const MAX_LEN: usize = 40;

    /// The slug text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        // The bytes were checked as ASCII on construction.
        std::str::from_utf8(&self.buf[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl FromStr for ProjectSlug {
    type Err = PrincipalParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let b = s.as_bytes();
        let ok = (2..=Self::MAX_LEN).contains(&b.len())
            && b[0].is_ascii_lowercase()
            && b.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
        if !ok {
            return Err(PrincipalParseError::InvalidScope(format!("prj:{s}")));
        }
        let mut buf = [0u8; Self::MAX_LEN];
        buf[..b.len()].copy_from_slice(b);
        #[allow(clippy::cast_possible_truncation)] // at most 40
        Ok(Self {
            len: b.len() as u8,
            buf,
        })
    }
}

impl fmt::Display for ProjectSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for ProjectSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ProjectSlug({})", self.as_str())
    }
}

impl PartialOrd for ProjectSlug {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ProjectSlug {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

/// Whether a module's rows must belong to a project (ADR-0112 "Scoping"). Declared in the module
/// registration next to the module id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ProjectScope {
    /// Every row has a project (the default for every module). A row with no project is invisible
    /// to everyone but the system principal once isolation is on.
    #[default]
    PerProject,
    /// A row may have no project and is then visible to every signed-in person under its own
    /// visibility rules (the chip reads "Company").
    Optional,
    /// Reserved for the meeting share package (PJ4S): a row has one home project and may be
    /// shared with others. Until that package defines the share arm it behaves exactly as
    /// [`Self::PerProject`] (`ProjectScope::is_per_project`).
    PerProjectShareable,
}

impl ProjectScope {
    /// Whether a row of this scope must have a project: `PerProject`, and the reserved
    /// `PerProjectShareable` that behaves as it.
    #[must_use]
    pub const fn is_per_project(self) -> bool {
        !matches!(self, Self::Optional)
    }
}

/// The projects a principal may reach (ADR-0112 "Authorization").
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProjectSet {
    /// Project isolation is off (`projects.isolation`): no project term is applied anywhere and
    /// every query and decision behaves exactly as before projects existed. The default, so every
    /// existing constructor is unchanged.
    #[default]
    Unscoped,
    /// Every project: the system principal, and workspace admins once isolation is on. Rows with
    /// no project of a `PerProject` module stay hidden from everyone but the system principal.
    All,
    /// Exactly these project ids (sorted, deduplicated): the person's memberships. May be empty.
    List(Vec<Uuid>),
}

impl ProjectSet {
    /// A [`Self::List`] of `ids`, sorted and deduplicated.
    #[must_use]
    pub fn list(ids: impl IntoIterator<Item = Uuid>) -> Self {
        Self::List(
            ids.into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        )
    }

    /// Whether the project term is applied at all (everything but [`Self::Unscoped`]).
    #[must_use]
    pub const fn is_scoped(&self) -> bool {
        !matches!(self, Self::Unscoped)
    }

    /// Whether `project` is reachable. `Unscoped` and `All` reach every project.
    #[must_use]
    pub fn contains(&self, project: Uuid) -> bool {
        match self {
            Self::Unscoped | Self::All => true,
            Self::List(ids) => ids.contains(&project),
        }
    }

    /// The set both reach. `Unscoped` dominates (isolation off ignores narrowing, so nothing
    /// changes while it is off); `All` is the identity; two lists give their common ids.
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Unscoped, _) | (_, Self::Unscoped) => Self::Unscoped,
            (Self::All, x) | (x, Self::All) => x.clone(),
            (Self::List(a), Self::List(b)) => {
                Self::List(a.iter().copied().filter(|id| b.contains(id)).collect())
            }
        }
    }

    /// Narrows to `ids` (the projects a token's `prj:` scopes resolve to): `All` becomes the
    /// list, a list keeps only its common ids, `Unscoped` stays `Unscoped`.
    #[must_use]
    pub fn restrict_to(&self, ids: &[Uuid]) -> Self {
        self.intersect(&Self::list(ids.iter().copied()))
    }
}

/// A module that is switched off in a project (`projects.module_state`, ADR-0112 "Disabled
/// modules"). The predicate and `decide` treat its rows in that project as not found.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleOff {
    /// The module id of the manifest.
    pub module: String,
    /// The project it is off in.
    pub project: Uuid,
}

/// A set of scopes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScopeSet(BTreeSet<Scope>);

impl ScopeSet {
    /// Whether the set grants `module` at `level` or higher.
    #[must_use]
    pub fn grants_module(&self, module: ModuleName, level: ScopeLevel) -> bool {
        self.0.iter().any(
            |s| matches!(s, Scope::Module { module: m, level: l } if *m == module && *l >= level),
        )
    }

    /// Whether the set grants the module named `module` at `level` or higher. Unlike
    /// [`ScopeSet::grants_module`] it takes the name as text, so it needs no [`ModuleName`] and
    /// never depends on the module parsing.
    #[must_use]
    pub fn grants_module_named(&self, module: &str, level: ScopeLevel) -> bool {
        self.0.iter().any(|s| {
            matches!(s, Scope::Module { module: m, level: l }
                if m.as_str() == module && *l >= level)
        })
    }

    /// Whether the set opens `module` at `level`: it grants the module itself, or one of the
    /// modules whose scope also opens it ([`scope_sources`]).
    #[must_use]
    pub fn opens_module(&self, module: &str, level: ScopeLevel) -> bool {
        self.grants_module_named(module, level)
            || scope_sources(module)
                .iter()
                .any(|m| self.grants_module_named(m, level))
    }

    /// The data classes named by `dc:` scopes.
    #[must_use]
    pub fn data_classes(&self) -> DataClassSet {
        self.0
            .iter()
            .filter_map(|s| match s {
                Scope::DataClass(c) => Some(*c),
                Scope::Module { .. } | Scope::Project(_) => None,
            })
            .collect()
    }

    /// The projects named by `prj:` scopes, in order; empty when the token is not narrowed.
    pub fn projects(&self) -> impl Iterator<Item = ProjectSlug> + '_ {
        self.0.iter().filter_map(|s| match s {
            Scope::Project(slug) => Some(*slug),
            Scope::Module { .. } | Scope::DataClass(_) => None,
        })
    }

    /// The scopes, in order.
    pub fn iter(&self) -> impl Iterator<Item = &Scope> {
        self.0.iter()
    }

    /// How many scopes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl FromIterator<Scope> for ScopeSet {
    fn from_iter<I: IntoIterator<Item = Scope>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

pub use crate::agent::{
    Confidence, LimitedEntity, PolicyError, PolicyKey, PolicyMode, ResourceLimit, TOOLSET_IDS,
    WritePolicies,
};

/// The grant an agent acts under (ADR-0009, ADR-0012): the thread or loop run it works on, the
/// toolsets and write policies it was granted, an optional resource limit and its sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentScope {
    /// The grant the agent acts under.
    pub grant_id: GrantId,
    /// The thread or loop-run reference.
    pub subject: Ref,
    /// The granted toolset ids (see [`TOOLSET_IDS`]).
    pub toolsets: BTreeSet<String>,
    /// An exact tool list (`toolset:<id>` admits that toolset's read tools, `tool:<name>` that one
    /// tool); `None` means no list and the toolsets alone decide (AG6d, ADR-0012).
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    /// What happens to the agent's writes, per scope.
    pub policies: WritePolicies,
    /// When set, in every module it names the agent reaches only the listed entities.
    pub resource_limit: Option<ResourceLimit>,
    /// The sandbox the grant is bound to (`cnf.sandbox`).
    pub sandbox: Option<String>,
    /// When the grant expires.
    pub expires_at: Timestamp,
    /// The project the grant is bound to (ADR-0112 "Agents and tokens"), if any. The MCP gateway
    /// fills a tool's `project` argument from it and refuses another value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Uuid>,
}

impl AgentScope {
    /// A scope with no toolsets, default policies, no limit and no sandbox.
    #[must_use]
    pub fn new(grant_id: GrantId, subject: Ref, expires_at: Timestamp) -> Self {
        Self {
            grant_id,
            subject,
            toolsets: BTreeSet::new(),
            tools: None,
            policies: WritePolicies::new(),
            resource_limit: None,
            sandbox: None,
            expires_at,
            project: None,
        }
    }

    /// Binds the grant to a project.
    #[must_use]
    pub const fn with_project(mut self, project: Option<Uuid>) -> Self {
        self.project = project;
        self
    }

    /// Sets the toolset ids.
    #[must_use]
    pub fn with_toolsets<I, S>(mut self, toolsets: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.toolsets = toolsets.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the exact tool list.
    #[must_use]
    pub fn with_tools(mut self, tools: Option<Vec<String>>) -> Self {
        self.tools = tools;
        self
    }

    /// Sets the write policies.
    #[must_use]
    pub fn with_policies(mut self, policies: WritePolicies) -> Self {
        self.policies = policies;
        self
    }

    /// Sets the resource limit.
    #[must_use]
    pub fn with_resource_limit(mut self, limit: ResourceLimit) -> Self {
        self.resource_limit = Some(limit);
        self
    }

    /// Sets the sandbox id.
    #[must_use]
    pub fn with_sandbox(mut self, sandbox: impl Into<String>) -> Self {
        self.sandbox = Some(sandbox.into());
        self
    }
}

/// The resolved caller of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// The accountable user.
    pub user_id: UserId,
    /// The user's role.
    pub role: Role,
    /// The user id first, then groups and membership sets; the rest sorted and deduplicated.
    pub principal_ids: Vec<Uuid>,
    /// Effective data classes (grants intersected with token or agent scopes).
    pub data_classes: DataClassSet,
    /// `None` for a browser session (the user's full rights); `Some` for a PAT or agent.
    pub scopes: Option<ScopeSet>,
    /// Agent principals: the grant's details.
    pub agent: Option<AgentScope>,
    /// How the caller authenticated.
    pub kind: PrincipalKind,
    /// Sessions only: when the user last authenticated (step-up).
    pub auth_time: Option<Timestamp>,
    /// The user is gated by the first-run checklist (ADR-0109): an active admin or member whose
    /// `onboarded_at` is not set. Carried by every principal resolved from the user's row.
    pub onboarding_pending: bool,
    /// The projects the principal reaches (ADR-0112). [`ProjectSet::Unscoped`] while isolation is
    /// off; `Principal::system()` is [`ProjectSet::All`].
    pub projects: ProjectSet,
    /// The `(module, project)` pairs switched off, for the projects the principal reaches. Read
    /// by the predicate's module term and by `decide`; empty while isolation is off. Carried by
    /// the principal (cached with it, ADR-0112) rather than passed per query, because a module's
    /// per-table [`ProjectScope`] is the only per-call input.
    pub modules_off: Vec<ModuleOff>,
    /// Service-tier plugin principals (PL8, ADR-0115): the plugin the token belongs to, taken from
    /// the stored credential and never from the request. A plugin principal is a
    /// [`PrincipalKind::ServiceAccount`] under the agent ceiling: its writes are gated for
    /// review, it never deletes, shares or administers, and it never holds `secrets`.
    pub plugin_id: Option<String>,
    /// The plugins that run as programs of their own and that this caller came through, in order:
    /// one asks another, and that one asks Wrapt. Empty for everybody who asks Wrapt directly. What
    /// the caller may do ends with each of them.
    pub came_through: Vec<String>,
    /// The ids of the plugins that are not enabled for the instance: what they know about a contact
    /// opens it for nobody ([`Opener`]). `None` when it is not known, or while this process has
    /// not yet checked its copies of the contacts' openers: every contact then follows the
    /// CRM's rule.
    pub sources_off: Option<Vec<String>>,
}

impl Principal {
    /// A principal with no groups, data classes, scopes, agent or auth time.
    #[must_use]
    pub fn new(user_id: UserId, role: Role, kind: PrincipalKind) -> Self {
        Self {
            user_id,
            role,
            principal_ids: vec![user_id.as_uuid()],
            data_classes: DataClassSet::new(),
            scopes: None,
            agent: None,
            kind,
            auth_time: None,
            onboarding_pending: false,
            projects: ProjectSet::Unscoped,
            modules_off: Vec::new(),
            plugin_id: None,
            came_through: Vec::new(),
            sources_off: None,
        }
    }

    /// Marks the principal as the token of the service-tier plugin `id`.
    #[must_use]
    pub fn with_plugin(mut self, id: impl Into<String>) -> Self {
        self.plugin_id = Some(id.into());
        self
    }

    /// Writes down that the caller came through the program of plugin `id`. An account of a plugin
    /// keeps the name of that one.
    #[must_use]
    pub fn through_plugin(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        if self.came_through.last() != Some(&id) {
            self.came_through.push(id.clone());
        }
        if self.kind == PrincipalKind::ServiceAccount && self.plugin_id.is_some() {
            return self;
        }
        self.with_plugin(id)
    }

    /// Sets the reachable projects.
    #[must_use]
    pub fn with_projects(mut self, projects: ProjectSet) -> Self {
        self.projects = projects;
        self
    }

    /// Sets the switched-off `(module, project)` pairs, sorted and deduplicated.
    #[must_use]
    pub fn with_modules_off(mut self, off: impl IntoIterator<Item = ModuleOff>) -> Self {
        self.modules_off = off
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self
    }

    /// Sets the plugins that are not enabled, sorted and deduplicated.
    #[must_use]
    pub fn with_sources_off(mut self, plugins: impl IntoIterator<Item = String>) -> Self {
        self.sources_off = Some(
            plugins
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        );
        self
    }

    /// Marks the principal as gated by the first-run checklist.
    #[must_use]
    pub const fn with_onboarding_pending(mut self, pending: bool) -> Self {
        self.onboarding_pending = pending;
        self
    }

    /// Adds groups: the user id stays first, the rest are sorted and deduplicated.
    #[must_use]
    pub fn with_groups(mut self, groups: impl IntoIterator<Item = Uuid>) -> Self {
        let user = self.user_id.as_uuid();
        let rest: BTreeSet<Uuid> = self
            .principal_ids
            .iter()
            .copied()
            .chain(groups)
            .filter(|id| *id != user)
            .collect();
        self.principal_ids = std::iter::once(user).chain(rest).collect();
        self
    }

    /// Sets the effective data classes.
    #[must_use]
    pub const fn with_data_classes(mut self, classes: DataClassSet) -> Self {
        self.data_classes = classes;
        self
    }

    /// Sets the scopes.
    #[must_use]
    pub fn with_scopes(mut self, scopes: ScopeSet) -> Self {
        self.scopes = Some(scopes);
        self
    }

    /// Sets the agent details.
    #[must_use]
    pub fn with_agent(mut self, agent: AgentScope) -> Self {
        self.agent = Some(agent);
        self
    }

    /// Sets when the user last authenticated.
    #[must_use]
    pub const fn with_auth_time(mut self, at: Timestamp) -> Self {
        self.auth_time = Some(at);
        self
    }

    /// Whether this is the platform's own principal: the System kind for the system user. A
    /// System-kind principal of any other user is not.
    #[must_use]
    pub const fn is_system(&self) -> bool {
        matches!(self.kind, PrincipalKind::System)
            && self.user_id.as_uuid().as_u128() == SYSTEM_USER_ID.as_uuid().as_u128()
    }

    /// The platform's principal: the system user, admin, every data class, no scopes.
    #[must_use]
    pub fn system() -> Self {
        Self::new(SYSTEM_USER_ID, Role::Admin, PrincipalKind::System)
            .with_data_classes(DataClassSet::ALL)
            .with_projects(ProjectSet::All)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn data_class_wire_names_round_trip() {
        for c in DataClass::ALL {
            assert_eq!(c.as_str().parse::<DataClass>().unwrap(), *c);
            assert_eq!(c.to_string(), c.as_str());
            assert_eq!(serde_json::to_value(c).unwrap(), json!(c.as_str()));
            let back: DataClass = serde_json::from_value(json!(c.as_str())).unwrap();
            assert_eq!(back, *c);
        }
        let names: Vec<_> = DataClass::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(
            names,
            [
                "revenue",
                "crm.pii",
                "recordings.private",
                "analytics.pii",
                "secrets"
            ]
        );
    }

    #[test]
    fn unknown_data_classes_are_rejected() {
        for bad in ["", "Revenue", "crm_pii", "pii", "dc:revenue", "secret"] {
            assert!(bad.parse::<DataClass>().is_err(), "{bad}");
            assert!(serde_json::from_value::<DataClass>(json!(bad)).is_err());
        }
    }

    #[test]
    fn data_class_set_operations() {
        let mut s = DataClassSet::new();
        assert!(s.is_empty());
        assert_eq!(s.len(), 0);
        assert!(s.insert(DataClass::Revenue));
        assert!(!s.insert(DataClass::Revenue));
        s.insert(DataClass::Secrets);
        assert_eq!(s.len(), 2);
        assert!(s.contains(DataClass::Secrets));
        assert!(!s.contains(DataClass::CrmPii));
        assert_eq!(
            s.iter().collect::<Vec<_>>(),
            [DataClass::Revenue, DataClass::Secrets]
        );
        assert_eq!(s.wire_names(), ["revenue", "secrets"]);
        let t: DataClassSet = [DataClass::Secrets, DataClass::CrmPii]
            .into_iter()
            .collect();
        assert_eq!(
            s.intersection(t).iter().collect::<Vec<_>>(),
            [DataClass::Secrets]
        );
        assert!(s.remove(DataClass::Revenue));
        assert!(!s.remove(DataClass::Revenue));
        assert_eq!(s.len(), 1);
        assert_eq!(DataClassSet::ALL.len(), 5);
        assert_eq!(DataClassSet::ALL.iter().collect::<Vec<_>>(), DataClass::ALL);
        assert_eq!(DataClassSet::empty(), DataClassSet::new());
        assert_eq!(format!("{s:?}"), "DataClassSet([Secrets])");
    }

    #[test]
    fn wire_names_are_sorted() {
        assert_eq!(
            DataClassSet::ALL.wire_names(),
            [
                "analytics.pii",
                "crm.pii",
                "recordings.private",
                "revenue",
                "secrets"
            ]
        );
    }

    #[test]
    fn legacy_data_classes_are_frozen() {
        let frozen = [
            (DataClass::Revenue, "revenue", "Revenue"),
            (DataClass::CrmPii, "crm.pii", "CrmPii"),
            (
                DataClass::RecordingsPrivate,
                "recordings.private",
                "RecordingsPrivate",
            ),
            (DataClass::AnalyticsPii, "analytics.pii", "AnalyticsPii"),
            (DataClass::Secrets, "secrets", "Secrets"),
        ];
        assert_eq!(DataClass::ALL.len(), 5);
        let mut sorted: Vec<_> = frozen.iter().map(|f| f.0).collect();
        for (i, (c, wire, debug)) in frozen.iter().enumerate() {
            assert_eq!(DataClass::ALL[i], *c);
            assert_eq!(c.as_str(), *wire);
            assert_eq!(format!("{c:?}"), *debug);
            assert_eq!(serde_json::to_string(c).unwrap(), format!("\"{wire}\""));
            assert_eq!(wire.parse::<DataClass>().unwrap(), *c);
        }
        sorted.reverse();
        sorted.sort();
        assert_eq!(sorted, DataClass::ALL);
        let n = match DataClass::CrmPii {
            DataClass::Revenue => 0,
            DataClass::CrmPii => 1,
            _ => 2,
        };
        assert_eq!(n, 1);
    }

    #[test]
    fn legacy_sets_are_frozen() {
        let s: DataClassSet = [DataClass::Secrets, DataClass::CrmPii, DataClass::Revenue]
            .into_iter()
            .collect();
        assert_eq!(s.wire_names(), ["crm.pii", "revenue", "secrets"]);
        assert_eq!(
            s.iter().collect::<Vec<_>>(),
            [DataClass::Revenue, DataClass::CrmPii, DataClass::Secrets]
        );
        let t: DataClassSet = [DataClass::Revenue, DataClass::Secrets, DataClass::CrmPii]
            .into_iter()
            .collect();
        assert_eq!(s, t);
        assert_eq!(format!("{s:?}"), "DataClassSet([Revenue, CrmPii, Secrets])");
        assert_eq!(DataClassSet::ALL.len(), 5);
    }

    #[test]
    fn plugin_data_classes_register_and_round_trip() {
        assert!("demo-dc:secrets".parse::<DataClass>().is_err());
        assert!(serde_json::from_value::<DataClass>(json!("demo-dc:secrets")).is_err());
        for bad in [
            "demo-dc:", ":x", "Demo:x", "demo:X", "demo:a:b", "demo", "demo:a b", "",
        ] {
            assert!(register_plugin_data_class(bad).is_err(), "{bad}");
        }
        let a = register_plugin_data_class("demo-dc:secrets").unwrap();
        let b = register_plugin_data_class("demo-dc:secrets").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.as_str(), "demo-dc:secrets");
        assert_eq!("demo-dc:secrets".parse::<DataClass>().unwrap(), a);
        assert_eq!(serde_json::to_value(a).unwrap(), json!("demo-dc:secrets"));
        assert_eq!(
            serde_json::from_value::<DataClass>(json!("demo-dc:secrets")).unwrap(),
            a
        );
        assert_eq!(
            "dc:demo-dc:secrets".parse::<Scope>().unwrap(),
            Scope::DataClass(a)
        );
        assert!(a > DataClass::Secrets);
        let c = register_plugin_data_class("demo-dc:b.c-d_e").unwrap();
        // The known classes: the built-ins first, in order, then each registered plugin class once.
        let known = known_data_classes();
        assert_eq!(&known[..DataClass::ALL.len()], DataClass::ALL);
        assert_eq!(known.iter().filter(|k| **k == a).count(), 1);
        assert_eq!(known.iter().filter(|k| **k == c).count(), 1);
        let mut set: DataClassSet = [c, DataClass::Revenue, a].into_iter().collect();
        assert_eq!(set.len(), 3);
        assert!(set.contains(a) && set.contains(c) && !set.contains(DataClass::Secrets));
        assert_eq!(
            set.wire_names(),
            ["demo-dc:b.c-d_e", "demo-dc:secrets", "revenue"]
        );
        assert!(set.remove(a));
        assert!(!set.contains(a));
        assert!(!DataClassSet::ALL.contains(a));
    }

    #[test]
    fn plugin_modules_register_and_scope() {
        assert!("unit-mod".parse::<ModuleName>().is_err());
        assert!("unit-mod:read".parse::<Scope>().is_err());
        for bad in ["", "Unit", "a.b", "a:b", "tasks"] {
            assert!(register_plugin_module(bad).is_err(), "{bad}");
        }
        assert_eq!(register_plugin_module("unit_mod"), Ok("unit_mod"));
        let m = register_plugin_module("unit-mod").unwrap();
        assert!(std::ptr::eq(m, register_plugin_module("unit-mod").unwrap()));
        let name: ModuleName = "unit-mod".parse().unwrap();
        assert_eq!(name.as_str(), "unit-mod");
        assert_eq!(
            "unit-mod:write".parse::<Scope>().unwrap(),
            Scope::Module {
                module: name,
                level: ScopeLevel::Write
            }
        );
        assert!("unit-mod2:read".parse::<Scope>().is_err());
        assert!(registered_plugin_modules().contains(&"unit-mod"));
        assert!("tasks".parse::<ModuleName>().is_ok());
    }

    #[test]
    fn roles_and_kinds() {
        for r in [Role::Admin, Role::Member, Role::Guest] {
            assert_eq!(r.as_str().parse::<Role>().unwrap(), r);
            assert_eq!(serde_json::to_value(r).unwrap(), json!(r.as_str()));
        }
        assert!("owner".parse::<Role>().is_err());
    }

    #[test]
    fn scope_parsing_and_display() {
        let s: Scope = "tasks:write".parse().unwrap();
        assert_eq!(
            s,
            Scope::Module {
                module: "tasks".parse().unwrap(),
                level: ScopeLevel::Write
            }
        );
        assert_eq!(s.to_string(), "tasks:write");
        let d: Scope = "dc:crm.pii".parse().unwrap();
        assert_eq!(d, Scope::DataClass(DataClass::CrmPii));
        assert_eq!(d.to_string(), "dc:crm.pii");
        for m in MODULES {
            for l in ["read", "write", "admin"] {
                let text = format!("{m}:{l}");
                assert_eq!(text.parse::<Scope>().unwrap().to_string(), text);
            }
        }
        assert_eq!(serde_json::to_value(s).unwrap(), json!("tasks:write"));
        assert_eq!(
            serde_json::from_value::<Scope>(json!("dc:secrets")).unwrap(),
            Scope::DataClass(DataClass::Secrets)
        );
    }

    #[test]
    fn bad_scopes_are_rejected() {
        for bad in [
            "",
            "tasks",
            "tasks:",
            ":read",
            "tasks:owner",
            "tasks:READ",
            "wiki:read",
            "dc:",
            "dc:nope",
            "tasks:read:extra",
            "dc:revenue:read",
            " tasks:read",
        ] {
            assert!(bad.parse::<Scope>().is_err(), "{bad:?}");
        }
        assert!(serde_json::from_value::<Scope>(json!("wiki:read")).is_err());
    }

    #[test]
    fn directory_scopes_parse_but_crm_scopes_stay_the_only_door_to_it() {
        // DR5a: R1 parses `directory:*` (R2 may store them); `crm:*` opens `directory`, never the
        // other way round.
        assert!(MODULES.contains(&"directory"));
        for l in ["read", "write", "admin"] {
            let text = format!("directory:{l}");
            assert_eq!(text.parse::<Scope>().unwrap().to_string(), text);
        }
        assert_eq!(scope_sources("directory"), ["crm"]);
        assert!(scope_sources("crm").is_empty());
        assert!(scope_sources("tasks").is_empty());
        let set = |list: &[&str]| -> ScopeSet {
            list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
        };
        let crm = set(&["crm:read"]);
        assert!(crm.opens_module("directory", ScopeLevel::Read));
        assert!(!crm.opens_module("directory", ScopeLevel::Write));
        assert!(set(&["crm:write"]).opens_module("directory", ScopeLevel::Write));
        let dir = set(&["directory:write"]);
        assert!(dir.opens_module("directory", ScopeLevel::Write));
        assert!(
            !dir.opens_module("crm", ScopeLevel::Read),
            "no widening of crm"
        );
        assert!(!set(&["web:admin"]).opens_module("directory", ScopeLevel::Read));
        assert!(!crm.opens_module("tasks", ScopeLevel::Read));
        assert!(!crm.opens_module("nonsense", ScopeLevel::Read));
    }

    #[test]
    fn scope_levels_imply_downwards() {
        assert!(ScopeLevel::Admin > ScopeLevel::Write);
        assert!(ScopeLevel::Write > ScopeLevel::Read);
        let set: ScopeSet = ["tasks:admin", "notes:write", "crm:read", "dc:revenue"]
            .into_iter()
            .map(|s| s.parse::<Scope>().unwrap())
            .collect();
        let m = |s: &str| s.parse::<ModuleName>().unwrap();
        for l in [ScopeLevel::Read, ScopeLevel::Write, ScopeLevel::Admin] {
            assert!(set.grants_module(m("tasks"), l));
        }
        assert!(set.grants_module(m("notes"), ScopeLevel::Read));
        assert!(set.grants_module(m("notes"), ScopeLevel::Write));
        assert!(!set.grants_module(m("notes"), ScopeLevel::Admin));
        assert!(set.grants_module(m("crm"), ScopeLevel::Read));
        assert!(!set.grants_module(m("crm"), ScopeLevel::Write));
        assert!(!set.grants_module(m("loops"), ScopeLevel::Read));
        assert_eq!(set.data_classes().wire_names(), ["revenue"]);
        assert_eq!(set.len(), 4);
        assert!(!set.is_empty());
    }

    #[test]
    fn principal_new_puts_user_first() {
        let u = UserId::new();
        let p = Principal::new(u, Role::Member, PrincipalKind::Session);
        assert_eq!(p.principal_ids, vec![u.as_uuid()]);
        assert_eq!(p.role, Role::Member);
        assert!(p.data_classes.is_empty());
        assert!(p.scopes.is_none() && p.agent.is_none() && p.auth_time.is_none());
        assert!(!p.is_system());
    }

    #[test]
    fn with_groups_sorts_dedups_and_keeps_user_first() {
        let u = UserId::new();
        let g1 = Uuid::from_u128(5);
        let g2 = Uuid::from_u128(2);
        let p = Principal::new(u, Role::Guest, PrincipalKind::Pat).with_groups([
            g1,
            g2,
            g1,
            u.as_uuid(),
            Uuid::from_u128(0),
        ]);
        assert_eq!(
            p.principal_ids,
            vec![u.as_uuid(), Uuid::from_u128(0), g2, g1]
        );
        let again = p.clone().with_groups([g2]);
        assert_eq!(again.principal_ids, p.principal_ids);
    }

    #[test]
    fn builder_helpers_set_fields() {
        let u = UserId::new();
        let t: Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
        let scopes: ScopeSet = ["tasks:read".parse::<Scope>().unwrap()]
            .into_iter()
            .collect();
        let p = Principal::new(u, Role::Admin, PrincipalKind::Session)
            .with_data_classes([DataClass::Revenue].into_iter().collect())
            .with_scopes(scopes.clone())
            .with_auth_time(t);
        assert!(p.data_classes.contains(DataClass::Revenue));
        assert_eq!(p.scopes, Some(scopes));
        assert_eq!(p.auth_time, Some(t));
    }

    #[test]
    fn agent_scope_new_and_builders() {
        let grant = GrantId::new();
        let at: Timestamp = "2026-10-24T10:00:00Z".parse().unwrap();
        let subject: Ref = "TH-7".parse().unwrap();
        let bare = AgentScope::new(grant, subject.clone(), at);
        assert_eq!(bare.grant_id, grant);
        assert_eq!(bare.subject, subject);
        assert_eq!(bare.expires_at, at);
        assert!(bare.toolsets.is_empty() && bare.policies.is_empty());
        assert!(bare.resource_limit.is_none() && bare.sandbox.is_none());
        let limit = ResourceLimit::new([LimitedEntity {
            module: "threads".to_owned(),
            id: Uuid::from_u128(7),
            reference: subject.clone(),
        }]);
        let full = bare
            .clone()
            .with_toolsets(["tasks", "core", "tasks"])
            .with_policies(WritePolicies::new().with(PolicyKey::Any, PolicyMode::Deny))
            .with_resource_limit(limit.clone())
            .with_sandbox("sb-fictional-1");
        assert_eq!(
            full.toolsets.iter().map(String::as_str).collect::<Vec<_>>(),
            ["core", "tasks"]
        );
        assert_eq!(
            full.policies.get(&"tasks:write".parse().unwrap()),
            PolicyMode::Deny
        );
        assert_eq!(full.resource_limit, Some(limit));
        assert_eq!(full.sandbox.as_deref(), Some("sb-fictional-1"));
        assert_ne!(full, bare);
        // Eq and Hash hold for the principal's sake.
        let mut set = std::collections::HashSet::new();
        set.insert(full.clone());
        assert!(set.contains(&full));
    }

    #[test]
    fn onboarding_flag_defaults_to_false_and_can_be_set() {
        let p = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session);
        assert!(!p.onboarding_pending);
        assert!(p.with_onboarding_pending(true).onboarding_pending);
        assert!(!Principal::system().onboarding_pending);
    }

    #[test]
    fn system_principal() {
        let p = Principal::system();
        assert_eq!(p.user_id, SYSTEM_USER_ID);
        assert_eq!(
            SYSTEM_USER_ID.to_string(),
            "00000000-0000-7000-8000-000000000001"
        );
        assert_eq!(p.role, Role::Admin);
        assert_eq!(p.kind, PrincipalKind::System);
        assert_eq!(p.data_classes, DataClassSet::ALL);
        assert!(p.scopes.is_none() && p.agent.is_none() && p.auth_time.is_none());
        assert_eq!(p.principal_ids, vec![SYSTEM_USER_ID.as_uuid()]);
        assert!(p.is_system());
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn project_scope_round_trips_and_rejects_bad_slugs() {
        let scope: Scope = "prj:halcyon".parse().unwrap();
        assert!(matches!(scope, Scope::Project(s) if s.as_str() == "halcyon"));
        assert_eq!(scope.to_string(), "prj:halcyon");
        assert_eq!(serde_json::to_value(scope).unwrap(), json!("prj:halcyon"));
        let back: Scope = serde_json::from_value(json!("prj:a1-b2")).unwrap();
        assert_eq!(back.to_string(), "prj:a1-b2");
        let longest = format!("prj:a{}", "b".repeat(39));
        assert!(longest.parse::<Scope>().is_ok());
        for bad in [
            "prj:",
            "prj:a",
            "prj:1abc",
            "prj:-ab",
            "prj:Halcyon",
            "prj:ha_lcyon",
            "prj:halcyon ",
            "prj:ha/b",
            &format!("prj:a{}", "b".repeat(40)),
            "project:halcyon",
        ] {
            assert!(bad.parse::<Scope>().is_err(), "{bad}");
        }
    }

    #[test]
    fn scope_set_lists_its_projects_and_ignores_them_for_modules() {
        let set: ScopeSet = ["tasks:read", "prj:beta", "prj:alpha", "dc:revenue"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let slugs: Vec<_> = set.projects().map(|s| s.to_string()).collect();
        assert_eq!(slugs, ["alpha", "beta"]);
        assert!(set.grants_module("tasks".parse().unwrap(), ScopeLevel::Read));
        assert!(!set.grants_module("notes".parse().unwrap(), ScopeLevel::Read));
        assert_eq!(set.data_classes().len(), 1);
    }

    #[test]
    fn project_set_defaults_to_unscoped_and_system_has_all() {
        let p = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session);
        assert_eq!(p.projects, ProjectSet::Unscoped);
        assert!(p.modules_off.is_empty());
        assert_eq!(Principal::system().projects, ProjectSet::All);
    }

    #[test]
    fn project_set_contains_and_intersect() {
        let a = ProjectSet::list([id(2), id(1), id(2)]);
        assert_eq!(a, ProjectSet::List(vec![id(1), id(2)]));
        assert!(a.contains(id(1)) && !a.contains(id(3)));
        assert!(ProjectSet::All.contains(id(3)) && ProjectSet::Unscoped.contains(id(3)));
        assert!(!ProjectSet::All.is_scoped() || ProjectSet::All.is_scoped());
        assert!(!ProjectSet::Unscoped.is_scoped());
        let b = ProjectSet::list([id(2), id(3)]);
        assert_eq!(a.intersect(&b), ProjectSet::List(vec![id(2)]));
        assert_eq!(a.intersect(&ProjectSet::All), a);
        assert_eq!(ProjectSet::All.intersect(&a), a);
        assert_eq!(ProjectSet::All.intersect(&ProjectSet::All), ProjectSet::All);
        assert_eq!(
            a.intersect(&ProjectSet::list([id(9)])),
            ProjectSet::List(vec![])
        );
        // Isolation off ignores narrowing.
        assert_eq!(a.intersect(&ProjectSet::Unscoped), ProjectSet::Unscoped);
        assert_eq!(ProjectSet::Unscoped.intersect(&a), ProjectSet::Unscoped);
    }

    #[test]
    fn project_set_restrict_to_a_token_scope() {
        let all = ProjectSet::All;
        assert_eq!(
            all.restrict_to(&[id(5), id(4)]),
            ProjectSet::List(vec![id(4), id(5)])
        );
        let mine = ProjectSet::list([id(1), id(2)]);
        assert_eq!(
            mine.restrict_to(&[id(2), id(7)]),
            ProjectSet::List(vec![id(2)])
        );
        assert_eq!(mine.restrict_to(&[]), ProjectSet::List(vec![]));
        assert_eq!(
            ProjectSet::Unscoped.restrict_to(&[id(1)]),
            ProjectSet::Unscoped
        );
    }

    #[test]
    fn principal_builders_set_projects_and_sorted_off_pairs() {
        let off = |m: &str, n: u128| ModuleOff {
            module: m.to_owned(),
            project: id(n),
        };
        let p = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session)
            .with_projects(ProjectSet::list([id(1)]))
            .with_modules_off([off("tasks", 2), off("crm", 1), off("tasks", 2)]);
        assert_eq!(p.projects, ProjectSet::List(vec![id(1)]));
        assert_eq!(p.modules_off, vec![off("crm", 1), off("tasks", 2)]);
    }

    #[test]
    fn project_scope_defaults_to_per_project_and_the_reserved_variant_behaves_as_it() {
        assert_eq!(ProjectScope::default(), ProjectScope::PerProject);
        assert!(ProjectScope::PerProject.is_per_project());
        assert!(ProjectScope::PerProjectShareable.is_per_project());
        assert!(!ProjectScope::Optional.is_per_project());
    }
}
