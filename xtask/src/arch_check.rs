//! `xtask arch-check`: ADR-0002 dependency rules over declared Cargo dependencies.
//!
//! The engine is pure: it takes a [`Workspace`] model and returns a [`Report`].
//! Classification and edge tables follow section 5.1 of the KR1 plan.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;

use crate::metadata::{self, DepKind, Member, Workspace};

const CORE: &str = "wrapt-core";
const AUTHZ: &str = "wrapt-authz";
const TESTKIT: &str = "wrapt-testkit";

/// Crates that `-api` crates (and, transitively, core and authz) must not use.
const FORBIDDEN_EXTERNALS: &[&str] = &["sqlx", "axum", "reqwest", "tokio"];

/// A permitted external dependency of an `-api` crate (ADR-0002: "`tokio::sync`
/// where unavoidable"). Every entry needs a reason and an ADR reference.
#[derive(Debug, Clone, Copy)]
pub struct ApiException {
    /// The `-api` crate.
    pub krate: &'static str,
    /// The forbidden crate it may use.
    pub dependency: &'static str,
    /// Why the exception exists.
    pub reason: &'static str,
    /// The ADR that allows it.
    pub adr: &'static str,
}

/// A permitted internal edge that the table forbids (service impl -> module `-api`).
#[derive(Debug, Clone, Copy)]
pub struct EdgeException {
    /// Depending crate.
    pub from: &'static str,
    /// Depended-on crate.
    pub to: &'static str,
    /// Why the exception exists.
    pub reason: &'static str,
    /// The ADR that allows it.
    pub adr: &'static str,
}

/// Exceptions for `-api` crates using forbidden external crates (empty).
pub const API_EXTERNAL_EXCEPTIONS: &[ApiException] = &[
    ApiException {
        krate: "wrapt-tunnel-api",
        dependency: "tokio",
        reason: "The guest-relay byte adapters (ChunkWriter, data_stream) are shared by the control plane and threadd; they need tokio channels and streams",
        adr: "ADR-0117",
    },
    ApiException {
        krate: "wrapt-tunnel-api",
        dependency: "tokio-util",
        reason: "The guest-relay byte adapters (ChunkWriter, data_stream) are shared by the control plane and threadd; they need tokio channels and streams",
        adr: "ADR-0117",
    },
    ApiException {
        krate: "wrapt-tunnel-api",
        dependency: "tokio-stream",
        reason: "The guest-relay byte adapters (ChunkWriter, data_stream) are shared by the control plane and threadd; they need tokio channels and streams",
        adr: "ADR-0117",
    },
];
/// Exceptions for service impl -> module `-api` edges, and for the dev-dependency of a module
/// impl on a foundation's impl (its tests build the handle the composition root issues).
pub const SERVICE_MODULE_EXCEPTIONS: &[EdgeException] = &[
    EdgeException {
        from: "wrapt-plugins",
        to: "wrapt-shell-api",
        reason: "A write tool call of a service plugin is held in the review queue and forwarded by a core ApplyHandler owned by the plugins service (the plugin registers none); the handler trait and the proposal gate are the shell's contract (PL8 amendment A2)",
        adr: "ADR-0115",
    },
    EdgeException {
        from: "wrapt-crm",
        to: "wrapt-directory",
        reason: "The CRM's integration tests build its Directory write handle from a real delegation (`DirectoryWriter::new`), as the composition root does; a dev-dependency only, the CRM's code depends on `wrapt-directory-api`",
        adr: "ADR-0126",
    },
];

/// Exception tables used by [`check`].
#[derive(Debug, Clone, Copy)]
pub struct Rules<'a> {
    /// See [`ApiException`].
    pub api_external_exceptions: &'a [ApiException],
    /// See [`EdgeException`].
    pub service_module_exceptions: &'a [EdgeException],
}

impl Default for Rules<'_> {
    fn default() -> Self {
        Rules {
            api_external_exceptions: API_EXTERNAL_EXCEPTIONS,
            service_module_exceptions: SERVICE_MODULE_EXCEPTIONS,
        }
    }
}

/// Position of a platform crate in the ADR-0002 layering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// Layers 0 to 7.
    Level(u8),
    /// `wrapt-testkit`: dev-dependency only, may depend on anything.
    Testkit,
}

/// What a workspace member is, by path (and the name it must have).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    /// `crates/platform/<p>`
    Platform(Layer),
    /// `crates/services/**` ending in `-api`
    ServiceApi,
    /// Other `crates/services/**`
    ServiceImpl,
    /// `crates/modules/<m>/api`
    ModuleApi(String),
    /// `crates/modules/<m>/impl`
    ModuleImpl(String),
    /// `crates/modules/<m>/<lib>` (neither `api` nor `impl`), named `wrapt-<m>-<lib>`: a pure
    /// library of the module (the A/B statistics engine, ADR-0072). It depends only on
    /// wrapt-core and wrapt-authz, like an `-api` crate, and only the module's own impl
    /// crate and `wrapt-app` may depend on it.
    ModuleLib(String),
    /// `crates/apps/app`
    App,
    /// `crates/apps/{server,worker}`
    AppBinary,
    /// `crates/apps/cli`
    Cli,
    /// `crates/apps/collect`, `crates/sandbox/*`
    OutsideBinary,
    /// `crates/fixtures/<f>`, named `wrapt-fixture-<f>`: test-only crates with real
    /// migrations (KR2 D1). Any edge into one must be a dev-dependency.
    Fixture(String),
    /// `crates/plugins/<p>`, named `wrapt-plugin-<p>`: the runtime library of plugins that are
    /// programs of their own, and such plugins. They use the platform's types and the contracts
    /// of services and modules, and the implementation of the module with their own name, which is
    /// then theirs alone to run; tests may use the whole app.
    Plugin(String),
    /// `sdks/<name>` Rust crates, named `wrapt-<name>`: public, Apache-2.0 SDKs (ADR-0115,
    /// ADR-0114). They may depend only on third-party crates and other SDK crates, never on a
    /// `wrapt-*` platform, service or module crate; anything may depend on them.
    Sdk,
    /// `xtask`, `workspace-hack`
    Exempt,
}

impl Class {
    fn is_api(&self) -> bool {
        matches!(self, Class::ServiceApi | Class::ModuleApi(_))
    }

    /// Pure crates: no IO runtime, so the forbidden externals check applies (`-api` crates and
    /// module libraries).
    fn is_pure(&self) -> bool {
        self.is_api() || matches!(self, Class::ModuleLib(_))
    }

    /// A short name for messages.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Class::Platform(Layer::Level(n)) => format!("platform layer {n}"),
            Class::Platform(Layer::Testkit) => "testkit".to_string(),
            Class::ServiceApi => "service api".to_string(),
            Class::ServiceImpl => "service impl".to_string(),
            Class::ModuleApi(_) => "module api".to_string(),
            Class::ModuleImpl(_) => "module impl".to_string(),
            Class::ModuleLib(_) => "module library".to_string(),
            Class::App => "app".to_string(),
            Class::AppBinary => "app binary".to_string(),
            Class::Cli => "cli".to_string(),
            Class::OutsideBinary => "outside binary".to_string(),
            Class::Fixture(_) => "fixture crate".to_string(),
            Class::Plugin(_) => "plugin".to_string(),
            Class::Sdk => "sdk".to_string(),
            Class::Exempt => "exempt".to_string(),
        }
    }

    fn hint(&self) -> &'static str {
        match self {
            Class::Platform(_) => {
                "Platform crates may depend only on platform crates of the same or a lower \
                 layer; move the code up into a service or module, or invert the dependency."
            }
            Class::ServiceImpl => {
                "Service impl crates may depend on platform crates and service -api crates; \
                 reach modules through events, or add an entry to the xtask exception table \
                 with an ADR reference."
            }
            Class::ServiceApi => {
                "Service -api crates may depend only on wrapt-core, wrapt-authz, wrapt-identifiers \
                 and other service -api crates; move shared types into wrapt-core."
            }
            Class::ModuleApi(_) => {
                "Module -api crates may depend only on wrapt-core, wrapt-authz, wrapt-identifiers \
                 and other module -api crates; move shared types into wrapt-core or depend on the \
                 other crate from the impl crate."
            }
            Class::ModuleImpl(_) => {
                "Module impl crates may depend on platform crates, service -api crates and \
                 module -api crates; wrapt-app wires the implementations."
            }
            Class::ModuleLib(_) => {
                "Module library crates may depend only on wrapt-core and wrapt-authz; \
                 only the module's own impl crate and wrapt-app may depend on a module \
                 library. Call it from the impl crate, or move shared types into wrapt-core."
            }
            Class::AppBinary => {
                "Binaries may depend on platform crates and wrapt-app; wire modules in \
                 wrapt-app."
            }
            Class::Cli => {
                "wrapt-cli may depend on wrapt-core and -api crates only (platform and \
                 service crates as dev-dependencies, for tests); call the server over HTTP \
                 for everything else."
            }
            Class::OutsideBinary => {
                "Binaries outside the monolith may link only wrapt-core, wrapt-config, \
                 wrapt-telemetry, wrapt-clickhouse, -api crates and the analytics module \
                 libraries; reach domain modules over HTTP."
            }
            Class::Fixture(_) => {
                "Fixture crates may depend only on platform crates (and wrapt-testkit as a \
                 dev-dependency); module and service code must not be a dependency of a \
                 fixture. Move what the fixture needs into a platform crate."
            }
            Class::Sdk => {
                "SDK crates may depend only on third-party crates and other SDK crates, never \
                 on a wrapt-* platform, service or module crate; move what the SDK needs \
                 into the SDK, or make the other crate depend on the SDK."
            }
            Class::Plugin(_) => {
                "A plugin that is a program of its own may depend on platform crates, -api crates \
                 and the module with its own name (everything that runs in the server as \
                 dev-dependencies, for tests); reach the server through the link."
            }
            Class::App | Class::Exempt => "",
        }
    }
}

/// Layer of a platform crate directory name (ADR-0002 order).
fn platform_layer(p: &str) -> Option<Layer> {
    let level = match p {
        "contract-macros" | "core" | "authz" | "doc-format" | "identifiers" => 0,
        "config" | "telemetry" | "plugin-link" => 1,
        "db" | "clickhouse" => 2,
        "jobs" | "plugin-db" => 3,
        "events" => 4,
        "graph" | "identity" => 5,
        "realtime" | "settings" => 6,
        "http" | "collab" => 7,
        "testkit" => return Some(Layer::Testkit),
        _ => return None,
    };
    Some(Layer::Level(level))
}

/// Trait name a module's contract exposes: `tasks` -> `TasksService`.
#[must_use]
pub fn service_trait_name(module: &str) -> String {
    let mut chars = module.chars();
    let first: String = chars
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    format!("{first}{}Service", chars.as_str())
}

fn named(dir: &str, name: &str, required: &str, class: Class) -> Result<Class, String> {
    if name == required {
        Ok(class)
    } else {
        Err(format!(
            "({dir}) must be named {required}; rename the package in its Cargo.toml"
        ))
    }
}

/// Classify a member by its directory (relative to the workspace root) and check its name.
///
/// # Errors
/// Returns the message (without the `error: <crate> ` prefix) when the crate is
/// unclassified, an unknown platform crate, or misnamed.
pub fn classify(dir: &str, name: &str) -> Result<Class, String> {
    let segs: Vec<&str> = dir.split('/').collect();
    match segs.as_slice() {
        ["xtask" | "workspace-hack"] => Ok(Class::Exempt),
        ["crates", "platform", p] => match platform_layer(p) {
            Some(layer) => named(dir, name, &format!("wrapt-{p}"), Class::Platform(layer)),
            None => Err(format!(
                "({dir}) is an unknown platform crate; add it to the layer table in xtask \
                 (ADR-0002) or move it"
            )),
        },
        ["crates", "services", svc, "api"] => {
            named(dir, name, &format!("wrapt-{svc}-api"), Class::ServiceApi)
        }
        ["crates", "services", svc, "impl"] => {
            named(dir, name, &format!("wrapt-{svc}"), Class::ServiceImpl)
        }
        ["crates", "services", _, ..] => {
            if !name.starts_with("wrapt-") {
                return Err(format!(
                    "({dir}) must be named wrapt-*; rename the package in its Cargo.toml"
                ));
            }
            Ok(if name.ends_with("-api") {
                Class::ServiceApi
            } else {
                Class::ServiceImpl
            })
        }
        ["crates", "modules", m, "api"] => named(
            dir,
            name,
            &format!("wrapt-{m}-api"),
            Class::ModuleApi((*m).to_string()),
        ),
        ["crates", "modules", m, "impl"] => named(
            dir,
            name,
            &format!("wrapt-{m}"),
            Class::ModuleImpl((*m).to_string()),
        ),
        ["crates", "modules", m, lib] => named(
            dir,
            name,
            &format!("wrapt-{m}-{lib}"),
            Class::ModuleLib((*m).to_string()),
        ),
        ["crates", "fixtures", f] => named(
            dir,
            name,
            &format!("wrapt-fixture-{f}"),
            Class::Fixture((*f).to_string()),
        ),
        ["crates", "plugins", p] => named(
            dir,
            name,
            &format!("wrapt-plugin-{p}"),
            Class::Plugin((*p).to_string()),
        ),
        ["sdks", s] => named(dir, name, &format!("wrapt-{s}"), Class::Sdk),
        ["crates", "apps", "app"] => named(dir, name, "wrapt-app", Class::App),
        ["crates", "apps", "server"] => named(dir, name, "wrapt-server", Class::AppBinary),
        ["crates", "apps", "worker"] => named(dir, name, "wrapt-worker", Class::AppBinary),
        ["crates", "apps", "cli"] => named(dir, name, "wrapt-cli", Class::Cli),
        ["crates", "apps", "collect"] => named(dir, name, "wrapt-collect", Class::OutsideBinary),
        // The std-only toolchain lookup the app shares with the sandbox control plane: it plays
        // the SDK role (third-party crates only; anything may depend on it), so the app need not
        // link the sandbox stack for it.
        ["crates", "sandbox", "host-toolchain"] => {
            named(dir, name, "wrapt-host-toolchain", Class::Sdk)
        }
        // The Lima VM setup steps the CLI and the app share (OV4i, ADR-0002 amendment): third-party
        // crates only, so neither needs the sandbox stack for them.
        ["crates", "sandbox", "lima"] => named(dir, name, "wrapt-lima", Class::Sdk),
        // The OV4b pairing protocol: shared by wrapt-threads and wrapt-sandbox,
        // so it plays the SDK role (third-party crates only; anything may depend on it).
        ["crates", "sandbox", "pairing"] => named(dir, name, "wrapt-runner-pairing", Class::Sdk),
        // The OV4c runner link: pinned TLS, preface, streams; same SDK role.
        ["crates", "sandbox", "link"] => named(dir, name, "wrapt-runner-link", Class::Sdk),
        ["crates", "sandbox", _] => {
            if name.starts_with("wrapt-") {
                Ok(Class::OutsideBinary)
            } else {
                Err(format!(
                    "({dir}) must be named wrapt-*; rename the package in its Cargo.toml"
                ))
            }
        }
        _ => Err(format!(
            "({dir}) is an unclassified crate; place it per ADR-0002 or add a rule to xtask"
        )),
    }
}

/// Result of a run: sorted violation lines, notes and the number of crates checked.
#[derive(Debug, Clone)]
pub struct Report {
    /// One `error: ...` line per violation, sorted and deduplicated.
    pub violations: Vec<String>,
    /// One `note: ...` line per exception that has to go one day. A note is not a violation.
    pub notes: Vec<String>,
    /// Number of workspace members examined.
    pub crates_checked: usize,
}

impl Report {
    /// The final summary line.
    #[must_use]
    pub fn summary(&self) -> String {
        if self.violations.is_empty() {
            format!("arch-check: ok, {} crates checked", self.crates_checked)
        } else {
            format!("arch-check: {} violation(s)", self.violations.len())
        }
    }
}

fn is_forbidden_external(name: &str) -> bool {
    FORBIDDEN_EXTERNALS.iter().any(|f| {
        name == *f
            || name
                .strip_prefix(f)
                .is_some_and(|rest| rest.starts_with('-'))
    })
}

/// Is the internal edge `from -> to` allowed by the table (testkit handled by the caller)?
fn edge_allowed(
    from: &Class,
    to: &Class,
    from_name: &str,
    to_name: &str,
    kind: DepKind,
    rules: &Rules<'_>,
) -> bool {
    let is_core_or_authz =
        |c: &Class, n: &str| matches!(c, Class::Platform(_)) && (n == CORE || n == AUTHZ);
    match (from, to) {
        (Class::Sdk, _) => matches!(to, Class::Sdk),
        (Class::App | Class::Exempt, _) | (_, Class::Exempt) => true,
        (_, Class::Sdk) => true,
        (Class::Platform(Layer::Testkit), _) => true,
        (Class::Fixture(_), Class::Platform(_)) => true,
        (
            Class::Plugin(_),
            Class::Platform(_) | Class::ServiceApi | Class::ModuleApi(_) | Class::Plugin(_),
        ) => true,
        // The same module runs in the server of the default build and in the program.
        (Class::Plugin(own), Class::ModuleImpl(module)) if own == module => true,
        // The tests run a real server.
        (
            Class::Plugin(_),
            Class::App | Class::ServiceImpl | Class::ModuleImpl(_) | Class::ModuleLib(_),
        ) => kind == DepKind::Dev,
        (Class::Platform(Layer::Level(n)), Class::Platform(Layer::Level(m))) => m <= n,
        (Class::Platform(_), _) => false,
        (Class::ServiceImpl, Class::Platform(_) | Class::ServiceApi) => true,
        (Class::ServiceImpl, Class::ModuleApi(_)) => rules
            .service_module_exceptions
            .iter()
            .any(|e| e.from == from_name && e.to == to_name),
        (Class::ServiceApi, Class::ServiceApi) | (Class::ModuleApi(_), Class::ModuleApi(_)) => true,
        // `wrapt-identifiers` is pure (no schema, no I/O): -api crates may use it (ADR-0126, DR2a).
        (Class::ServiceApi | Class::ModuleApi(_), _) => {
            is_core_or_authz(to, to_name)
                || (matches!(to, Class::Platform(_)) && to_name == "wrapt-identifiers")
        }
        (Class::ModuleImpl(_), Class::Platform(_) | Class::ServiceApi | Class::ModuleApi(_)) => {
            true
        }
        // Tests only: a listed foundation impl as a dev-dependency (never a normal edge).
        (Class::ModuleImpl(_), Class::ModuleImpl(_)) => {
            kind == DepKind::Dev
                && rules
                    .service_module_exceptions
                    .iter()
                    .any(|e| e.from == from_name && e.to == to_name)
        }
        (Class::ModuleLib(_), Class::Platform(_)) => is_core_or_authz(to, to_name),
        (Class::ModuleImpl(a), Class::ModuleLib(b)) => a == b,
        (Class::AppBinary, Class::Platform(_) | Class::App) => true,
        // Normal and build edges: wrapt-core and -api crates. Dev edges (the in-process server
        // of the command tests, ADR-0012 plan D16) may also name platform and service crates;
        // never module impl crates or wrapt-app (fixture and testkit edges are handled by the
        // caller).
        (Class::Cli, _) => {
            (matches!(to, Class::Platform(_)) && to_name == CORE)
                || matches!(to, Class::ServiceApi | Class::ModuleApi(_))
                || (kind == DepKind::Dev && matches!(to, Class::Platform(_) | Class::ServiceImpl))
        }
        // DT3a: the ingestion edge also links the ClickHouse client and the analytics module
        // libraries (pure code shared with the module's impl); never Postgres (ADR-0002 note).
        (Class::OutsideBinary, _) => {
            (matches!(to, Class::Platform(_))
                && matches!(
                    to_name,
                    "wrapt-core" | "wrapt-config" | "wrapt-telemetry" | "wrapt-clickhouse"
                ))
                || matches!(to, Class::ServiceApi | Class::ModuleApi(_))
                || matches!(to, Class::ModuleLib(m) if m == "analytics")
        }
        _ => false,
    }
}

fn edge_message(from: &Member, from_class: &Class, to: &Member, to_class: &Class) -> String {
    if let (Class::ServiceImpl, Class::ServiceImpl) = (from_class, to_class) {
        return format!(
            "error: {} depends on {} (service impl). Depend on that service's -api crate \
             instead (e.g. {}-api).",
            from.name, to.name, to.name
        );
    }
    if let (Class::ModuleImpl(_), Class::ModuleImpl(target)) = (from_class, to_class) {
        return format!(
            "error: {} depends on {} (impl). Depend on {}-api and call {} instead.",
            from.name,
            to.name,
            to.name,
            service_trait_name(target)
        );
    }
    if let (Class::OutsideBinary, Class::ModuleLib(_)) = (from_class, to_class) {
        return format!(
            "error: {} depends on {} (module library). Outside binaries may link only the \
             analytics module libraries (ADR-0002, DT3a); reach other modules over HTTP.",
            from.name, to.name
        );
    }
    if let Class::ModuleLib(m) = to_class {
        return format!(
            "error: {} depends on {} (module library). Only wrapt-{m} (its own impl crate) \
             and wrapt-app may depend on a module library; call it from wrapt-{m}, or move \
             shared types into wrapt-core.",
            from.name, to.name
        );
    }
    format!(
        "error: {} depends on {} ({}). {}",
        from.name,
        to.name,
        to_class.describe(),
        from_class.hint()
    )
}

/// A feature activation: (member name, feature). The feature `""` means "the member is
/// part of the build" and stands for its non-optional dependencies and edge features.
type Act = (String, String);

/// Feature-activation closure from one root (see [`forbidden_reachable`]).
struct Closure<'a> {
    ws: &'a Workspace,
    /// Activated features with the activation that caused them (`None` for roots).
    acts: BTreeMap<Act, Option<Act>>,
    /// Enabled dependencies: (member, alias) with the causing activation. Every
    /// declaration of the alias (any kind, any target) is switched on together.
    enabled: BTreeMap<(String, String), Act>,
    /// Forbidden external crates that are switched on:
    /// (member, crate) -> (causing activation, normal and non-optional).
    forbidden: BTreeMap<(String, String), (Act, bool)>,
    /// The root member whose own `[dev-dependencies]` count, set only when the root is an
    /// `-api` crate: its tests build with those declarations merged into the normal ones.
    /// Dev dependencies of every other member are never followed (Cargo ignores them when
    /// the member is built as a dependency).
    dev_root: Option<&'a str>,
    changed: bool,
}

fn follows(dev_root: Option<&str>, m: &Member, d: &metadata::Dep) -> bool {
    d.kind != DepKind::Dev || dev_root == Some(m.name.as_str())
}

fn is_core_like(name: &str) -> bool {
    name == CORE || name == AUTHZ
}

impl<'a> Closure<'a> {
    fn add_act(&mut self, act: Act, pred: Option<&Act>) {
        if let std::collections::btree_map::Entry::Vacant(v) = self.acts.entry(act) {
            v.insert(pred.cloned());
            self.changed = true;
        }
    }

    /// Does the closure follow this declaration of `m`? Normal, build and target-specific ones
    /// always; dev ones only for the root `-api` crate.
    fn follows(&self, m: &Member, d: &metadata::Dep) -> bool {
        follows(self.dev_root, m, d)
    }

    fn is_enabled(&self, m: &Member, d: &metadata::Dep) -> bool {
        !d.optional
            || self
                .enabled
                .contains_key(&(m.name.clone(), d.alias().to_string()))
    }

    /// Switch a dependency of `m` on and follow it. Cargo merges every declaration of a
    /// dependency (normal, build, any `[target.*]` table): features are unioned and
    /// default features are on if any declaration leaves them on, so all of them apply.
    fn enable(&mut self, m: &Member, alias: &str, cause: &Act) {
        let key = (m.name.clone(), alias.to_string());
        if self.enabled.contains_key(&key) {
            return;
        }
        self.enabled.insert(key, cause.clone());
        self.changed = true;
        let dev_root = self.dev_root;
        for d in m
            .deps
            .iter()
            .filter(|d| follows(dev_root, m, d) && d.alias() == alias)
        {
            if self.ws.member(&d.name).is_some() {
                if is_core_like(&d.name) {
                    self.add_act((d.name.clone(), String::new()), Some(cause));
                    for f in &d.features {
                        self.add_act((d.name.clone(), f.clone()), Some(cause));
                    }
                    if d.uses_default_features {
                        self.add_act((d.name.clone(), "default".to_string()), Some(cause));
                    }
                }
            } else if is_forbidden_external(&d.name) {
                let plain = d.kind == DepKind::Normal && !d.optional;
                self.forbidden
                    .entry((m.name.clone(), d.name.clone()))
                    .and_modify(|(_, p)| *p |= plain)
                    .or_insert_with(|| (cause.clone(), plain));
            }
        }
    }

    fn enable_alias(&mut self, m: &Member, alias: &str, cause: &Act) {
        if m.deps
            .iter()
            .any(|d| self.follows(m, d) && d.alias() == alias)
        {
            self.enable(m, alias, cause);
        }
    }

    /// One `[features]` entry of `m` fired by `cause`.
    fn entry(&mut self, m: &Member, entry: &str, cause: &Act) {
        if let Some(alias) = entry.strip_prefix("dep:") {
            self.enable_alias(m, alias, cause);
        } else if let Some((dep, feat)) = entry.split_once('/') {
            let (alias, weak) = dep
                .strip_suffix('?')
                .map_or((dep, false), |alias| (alias, true));
            let dev_root = self.dev_root;
            let deps: Vec<&metadata::Dep> = m
                .deps
                .iter()
                .filter(|d| follows(dev_root, m, d) && d.alias() == alias)
                .collect();
            for d in deps {
                if !weak {
                    self.enable(m, d.alias(), cause);
                }
                if is_core_like(&d.name)
                    && self.ws.member(&d.name).is_some()
                    && self.is_enabled(m, d)
                {
                    self.add_act((d.name.clone(), feat.to_string()), Some(cause));
                }
            }
        } else if m.features.contains_key(entry) {
            self.add_act((m.name.clone(), entry.to_string()), Some(cause));
        } else {
            self.enable_alias(m, entry, cause);
        }
    }

    fn process(&mut self, act: &Act) {
        let ws = self.ws;
        let Some(m) = ws.member(&act.0) else { return };
        let dev_root = self.dev_root;
        if act.1.is_empty() {
            for d in m
                .deps
                .iter()
                .filter(|d| follows(dev_root, m, d) && !d.optional)
            {
                self.enable(m, d.alias(), act);
            }
        } else if let Some(items) = m.features.get(&act.1) {
            for item in items {
                self.entry(m, item, act);
            }
        } else {
            // Implicit feature of an optional dependency.
            self.enable_alias(m, &act.1, act);
        }
    }

    fn path(&self, cause: &Act) -> Vec<Act> {
        let mut path = vec![cause.clone()];
        let mut cur = cause;
        while let Some(Some(prev)) = self.acts.get(cur) {
            path.push(prev.clone());
            cur = prev;
        }
        path.reverse();
        path
    }
}

/// Describe the activation chain that reaches `dep` from `root`.
fn chain_message(root: &str, path: &[Act], cause: &Act, dep: &str) -> Option<String> {
    let root_core_like = is_core_like(root);
    let hops: Vec<(&Act, &Act)> = path
        .windows(2)
        .filter(|w| w[0].0 != w[1].0)
        .map(|w| (&w[0], &w[1]))
        .collect();
    let tail = format!("Keep {dep} behind a feature that -api crates never enable (ADR-0002).");
    let Some(((from, to), rest)) = hops.split_first() else {
        // The forbidden crate belongs to the root member itself.
        return if !root_core_like {
            None // an -api crate's own dependency: the direct rule reports it
        } else if cause.1.is_empty() {
            Some(format!(
                "error: {root} depends on {dep} unconditionally. -api crates use {root}, so it \
                 must not pull in sqlx, axum, reqwest or tokio; make the dependency optional \
                 behind a non-default feature."
            ))
        } else {
            Some(format!(
                "error: {root} depends on {dep} through the default feature. Remove it from \
                 the default features; -api crates use {root} and must not pull it in."
            ))
        };
    };
    if !root_core_like && rest.is_empty() && !to.1.is_empty() {
        return Some(format!(
            "error: {root} enables feature `{}` of {}, which pulls in {dep}. -api crates must \
             not depend on sqlx, axum, reqwest or tokio; drop that feature from the \
             dependency on {} and keep the code that needs it in the impl crate.",
            to.1, to.0, to.0
        ));
    }
    let with = |t: &Act| {
        if t.1.is_empty() || t.1 == "default" {
            String::new()
        } else {
            format!(" with feature `{}`", t.1)
        }
    };
    let mut msg = if from.1.is_empty() {
        format!("error: {root} depends on {}{}", to.0, with(to))
    } else {
        format!(
            "error: {root} has feature `{}` enabling `{}/{}`",
            from.1, to.0, to.1
        )
    };
    for (from, to) in rest {
        if from.1.is_empty() {
            msg.push_str(&format!(
                ", whose dependency on `{}` enables feature `{}`",
                to.0, to.1
            ));
        } else {
            msg.push_str(&format!(
                ", whose feature `{}` enables `{}/{}`",
                from.1, to.0, to.1
            ));
        }
    }
    Some(format!("{msg}, which pulls in {dep}. {tail}"))
}

/// Follow feature activations from `root_member` with `root_features` switched on,
/// through `wrapt-core` and `wrapt-authz` (never into other `-api` crates), and
/// report every forbidden external crate that ends up enabled.
///
/// Feature entries follow Cargo: `dep:x`, a bare name (a feature, else an optional
/// dependency), `x/feat` (enables `x`) and `x?/feat` (only when `x` is already enabled).
/// Non-optional dependencies are always enabled. Renamed dependencies resolve through
/// their alias. Non-optional normal dependencies of core and authz are left to the
/// direct rule.
///
/// With `root_is_api`, the root's own `[dev-dependencies]` count like its normal ones (a test
/// build of an `-api` crate sees them); no other member's dev dependencies are followed.
#[must_use]
pub fn forbidden_reachable(
    ws: &Workspace,
    rules: &Rules<'_>,
    root_member: &str,
    root_features: &[String],
    root_is_api: bool,
) -> Vec<String> {
    let mut c = Closure {
        ws,
        acts: BTreeMap::new(),
        enabled: BTreeMap::new(),
        forbidden: BTreeMap::new(),
        dev_root: root_is_api.then_some(root_member),
        changed: false,
    };
    c.add_act((root_member.to_string(), String::new()), None);
    for f in root_features {
        c.add_act((root_member.to_string(), f.clone()), None);
    }
    loop {
        c.changed = false;
        let snapshot: Vec<Act> = c.acts.keys().cloned().collect();
        for act in &snapshot {
            c.process(act);
        }
        if !c.changed {
            break;
        }
    }

    let mut out = Vec::new();
    for ((member, dep), (cause, plain_normal)) in &c.forbidden {
        if *plain_normal && is_core_like(member) {
            continue; // reported by the direct rule
        }
        if rules
            .api_external_exceptions
            .iter()
            .any(|e| e.krate == root_member && e.dependency == *dep)
        {
            continue;
        }
        let path = c.path(cause);
        debug_assert!(path.last().is_some_and(|a| a.0 == *member));
        out.extend(chain_message(root_member, &path, cause, dep));
    }
    out
}

/// Names of the features of `m` plus `default`: everything a consumer could switch on.
fn all_features(m: &Member) -> Vec<String> {
    let mut features: Vec<String> = m.features.keys().cloned().collect();
    if !m.features.contains_key("default") {
        features.push("default".to_string());
    }
    features
}

/// Run every rule over the workspace model.
#[must_use]
pub fn check(ws: &Workspace, rules: &Rules<'_>) -> Report {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let mut classes: BTreeMap<&str, Class> = BTreeMap::new();

    for m in &ws.members {
        match classify(&m.dir, &m.name) {
            Ok(c) => {
                classes.insert(m.name.as_str(), c);
            }
            Err(msg) => {
                out.insert(format!("error: {} {msg}", m.name));
            }
        }
    }
    let member_dirs: BTreeSet<&str> = ws.members.iter().map(|m| m.dir.as_str()).collect();
    let by_name: BTreeMap<&str, &Member> =
        ws.members.iter().map(|m| (m.name.as_str(), m)).collect();

    for m in &ws.members {
        let Some(from_class) = classes.get(m.name.as_str()) else {
            continue;
        };
        if *from_class == Class::Exempt {
            continue;
        }
        for d in &m.deps {
            // The SDK is published on its own and must not depend on the exempt crates either,
            // so only non-SDK crates skip these two names.
            if (d.name == "workspace-hack" || d.name == "xtask") && *from_class != Class::Sdk {
                continue;
            }
            if let Some(path) = &d.path
                && !member_dirs.contains(path.as_str())
            {
                out.insert(format!(
                    "error: {} depends on {} through a path that is not a workspace member \
                     ({path}). Add the crate to [workspace] members so arch-check classifies \
                     it, or depend on a published crate.",
                    m.name, d.name
                ));
            }
            if let Some(target) = by_name.get(d.name.as_str()) {
                // A dev-dependency on the crate itself only turns on its own test-support
                // features for its integration tests; it crosses no boundary.
                if d.kind == DepKind::Dev && target.name == m.name {
                    continue;
                }
                let Some(to_class) = classes.get(target.name.as_str()) else {
                    continue;
                };
                if target.name == m.name && d.kind == DepKind::Dev {
                    // A crate enabling its own test features through a dev-dependency on
                    // itself is not a boundary crossing.
                    continue;
                }
                if let Class::Fixture(_) = to_class {
                    if d.kind != DepKind::Dev {
                        out.insert(format!(
                            "error: {} depends on {} ({}) as a normal or build dependency. \
                             Move it to [dev-dependencies]; fixture crates are for tests only \
                             and must not be linked into any binary.",
                            m.name,
                            target.name,
                            to_class.describe()
                        ));
                    }
                    continue;
                }
                if *to_class == Class::Platform(Layer::Testkit) {
                    if d.kind != DepKind::Dev && *from_class != Class::Platform(Layer::Testkit) {
                        out.insert(format!(
                            "error: {} depends on {TESTKIT} as a normal or build dependency. \
                             Move it to [dev-dependencies]; {TESTKIT} is for tests only.",
                            m.name
                        ));
                    }
                    continue;
                }
                if !edge_allowed(from_class, to_class, &m.name, &target.name, d.kind, rules) {
                    out.insert(edge_message(m, from_class, target, to_class));
                }
            } else {
                if from_class.is_pure() && is_forbidden_external(&d.name) {
                    let excepted = rules
                        .api_external_exceptions
                        .iter()
                        .any(|e| e.krate == m.name && e.dependency == d.name);
                    if !excepted {
                        out.insert(format!(
                            "error: {} depends on {}. -api crates must not depend on sqlx, axum, \
                             reqwest or tokio; keep that code in the impl crate (or add an entry \
                             to the xtask exception table with an ADR reference).",
                            m.name, d.name
                        ));
                    }
                }
                let core_like_member =
                    matches!(from_class, Class::Platform(_)) && is_core_like(&m.name);
                if core_like_member
                    && d.kind == DepKind::Normal
                    && !d.optional
                    && is_forbidden_external(&d.name)
                {
                    out.insert(format!(
                        "error: {} depends on {}. -api crates use {}, so it must not pull in \
                         sqlx, axum, reqwest or tokio; make the dependency optional behind a \
                         non-default feature.",
                        m.name, d.name, m.name
                    ));
                }
            }
        }
    }

    // Roots of the feature-activation closure: every -api crate with all of its own
    // features on (a consumer may enable any of them), and core and authz with their
    // default features (every -api crate gets those).
    for m in &ws.members {
        match classes.get(m.name.as_str()) {
            Some(c) if c.is_pure() => {
                out.extend(forbidden_reachable(
                    ws,
                    rules,
                    &m.name,
                    &all_features(m),
                    true,
                ));
            }
            Some(Class::Platform(_)) if is_core_like(&m.name) => {
                out.extend(forbidden_reachable(
                    ws,
                    rules,
                    &m.name,
                    &["default".to_string()],
                    false,
                ));
            }
            _ => {}
        }
    }

    for cycle in api_cycles(ws, &classes) {
        out.insert(format!(
            "error: dependency cycle among -api crates: {}. Break the cycle: move shared types \
             into wrapt-core, or make one direction an event-maintained projection (ADR-0002).",
            cycle.join(" -> ")
        ));
    }

    for o in &ws.overrides {
        if !member_dirs.contains(o.path.as_str()) {
            out.insert(format!(
                "error: {} points {} at a path that is not a workspace member ({}). Add the \
                 crate to [workspace] members so arch-check classifies it, or patch with a \
                 published crate.",
                o.origin, o.name, o.path
            ));
        }
    }

    for path in &ws.stray_manifests {
        out.insert(format!(
            "error: {path} is not a workspace member. Add it to [workspace] members in the root \
             Cargo.toml (or delete it) so arch-check and CI see it."
        ));
    }

    out.extend(delegation_scope(ws));
    let own_role = crate::own_role::check(ws);
    out.extend(own_role.errors);
    let api_dirs: Vec<&str> = ws
        .members
        .iter()
        .filter(|m| classes.get(m.name.as_str()).is_some_and(Class::is_api))
        .map(|m| m.dir.as_str())
        .collect();
    out.extend(crate::contracts::check(ws, &api_dirs));
    out.extend(crate::migrations::check(ws, &classes));
    out.extend(crate::clickhouse_lint::check(ws));
    out.extend(crate::project_tables::check(ws));

    Report {
        violations: out.into_iter().collect(),
        notes: own_role.notes,
        crates_checked: ws.members.len(),
    }
}

/// Where a `Delegation` may be built (ADR-0126 section 2): the composition root and `wrapt-db`.
const DELEGATION_ISSUE_ROOTS: [&str; 2] = ["crates/apps/app/src/", "crates/platform/db/"];

/// Every `.rs` file under `dir` (relative to `root`, `/`-separated) outside `tests`, `benches`,
/// `target` and hidden directories: test files are exempt from the delegation rules.
pub(crate) fn production_sources(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !matches!(name.as_str(), "tests" | "benches" | "target") && !name.starts_with('.') {
                production_sources(root, &path, out);
            }
        } else if path.extension().is_some_and(|x| x == "rs")
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// The text of a line without its `//` comment.
fn code_of(line: &str) -> &str {
    line.split("//").next().unwrap_or(line)
}

/// The delegated-scope rules (ADR-0126 section 2), on the production sources under `crates/`:
///
/// * `delegated-scope`: `.delegated(` (opening a delegated scope on a `Tx`) appears only in the
///   implementation crate of a plugin whose manifest sets `plugin.foundation`;
/// * `delegation-issue`: `Delegation::issue` appears only under `crates/apps/app/src/` (the
///   composition root, which builds the delegations from the plugin catalog) and in `wrapt-db`.
///
/// Files under any `tests/` directory are exempt from both, as are comment lines.
fn delegation_scope(ws: &Workspace) -> Vec<String> {
    let foundation_impls: BTreeSet<String> = crate::plugin_check::load(&ws.root)
        .map(|(plugins, _)| {
            plugins
                .iter()
                .filter(|p| p.manifest.plugin.foundation)
                .filter_map(|p| p.manifest.native.as_ref()?.impl_crate.clone())
                .map(|c| c.trim_end_matches('/').to_owned())
                .collect()
        })
        .unwrap_or_default();
    let mut files = Vec::new();
    production_sources(&ws.root, &ws.root.join("crates"), &mut files);
    let mut out = Vec::new();
    for rel in files {
        let Ok(text) = std::fs::read_to_string(ws.root.join(&rel)) else {
            continue;
        };
        let in_foundation = foundation_impls
            .iter()
            .any(|dir| rel.starts_with(&format!("{dir}/")));
        let may_issue = DELEGATION_ISSUE_ROOTS.iter().any(|r| rel.starts_with(r));
        for (n, line) in text.lines().enumerate() {
            let code = code_of(line);
            if code.contains(".delegated(") && !in_foundation {
                out.push(format!(
                    "error: {rel}:{}: Tx::delegated is called outside a foundation's \
                     implementation crate (arch rule delegated-scope). Only the impl crate of a \
                     plugin whose manifest sets plugin.foundation may open a delegated scope \
                     (ADR-0126 section 2).",
                    n + 1
                ));
            }
            if code.contains("Delegation::issue") && !may_issue {
                out.push(format!(
                    "error: {rel}:{}: Delegation::issue is called outside the composition root \
                     (arch rule delegation-issue). A Delegation is built only in \
                     crates/apps/app/src/, from the plugin catalog, and in wrapt-db itself \
                     (ADR-0126 section 2).",
                    n + 1
                ));
            }
        }
    }
    out
}

/// Cycles among `-api` crates over all dependency kinds, each as a closed path
/// starting at its smallest crate name.
fn api_cycles(ws: &Workspace, classes: &BTreeMap<&str, Class>) -> Vec<Vec<String>> {
    let api: BTreeSet<&str> = ws
        .members
        .iter()
        .filter(|m| classes.get(m.name.as_str()).is_some_and(Class::is_api))
        .map(|m| m.name.as_str())
        .collect();
    let mut graph: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for m in ws.members.iter().filter(|m| api.contains(m.name.as_str())) {
        let edges = graph.entry(m.name.as_str()).or_default();
        for d in &m.deps {
            if d.name != m.name
                && let Some(t) = api.get(d.name.as_str())
            {
                edges.insert(t);
            }
        }
    }

    fn visit<'a>(
        node: &'a str,
        graph: &BTreeMap<&'a str, BTreeSet<&'a str>>,
        stack: &mut Vec<&'a str>,
        done: &mut BTreeSet<&'a str>,
        found: &mut BTreeSet<Vec<String>>,
    ) {
        if let Some(pos) = stack.iter().position(|n| *n == node) {
            let mut cycle: Vec<&str> = stack[pos..].to_vec();
            let min = cycle
                .iter()
                .enumerate()
                .min_by_key(|(_, n)| **n)
                .map_or(0, |(i, _)| i);
            cycle.rotate_left(min);
            let mut path: Vec<String> = cycle.iter().map(|s| (*s).to_string()).collect();
            path.push(path[0].clone());
            found.insert(path);
            return;
        }
        if done.contains(node) {
            return;
        }
        stack.push(node);
        for next in graph.get(node).into_iter().flatten() {
            visit(next, graph, stack, done, found);
        }
        stack.pop();
        done.insert(node);
    }

    let mut found = BTreeSet::new();
    let mut done = BTreeSet::new();
    for node in graph.keys() {
        visit(node, &graph, &mut Vec::new(), &mut done, &mut found);
    }
    found.into_iter().collect()
}

/// Load the workspace, run the checks, print the report and return the exit code.
///
/// # Errors
/// Fails when the workspace cannot be loaded.
pub fn run(manifest_path: Option<&Path>) -> Result<i32> {
    let ws = metadata::load(manifest_path)?;
    let report = check(&ws, &Rules::default());
    for line in report.notes.iter().chain(&report.violations) {
        println!("{line}");
    }
    println!("{}", report.summary());
    Ok(i32::from(!report.violations.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::{Dep, DepKind, Member, Workspace};
    use rstest::rstest;

    // ---- in-memory model builders ----

    fn member(dir: &str, name: &str) -> Member {
        Member {
            name: name.to_string(),
            dir: dir.to_string(),
            manifest: format!("{dir}/Cargo.toml"),
            ..Member::default()
        }
    }

    fn with_dep(mut m: Member, name: &str, kind: DepKind, optional: bool) -> Member {
        m.deps.push(Dep {
            name: name.to_string(),
            kind,
            rename: None,
            optional,
            features: Vec::new(),
            uses_default_features: true,
            is_member: false,
            path: None,
        });
        m
    }

    /// Add another normal declaration of `name`, next to one already there: what a
    /// `[target.'<cfg>'.dependencies]` table yields. Each declaration stays separate, so the
    /// closure must merge them (features unioned, default features on if any leaves them on).
    fn second_declaration(m: Member, name: &str) -> Member {
        dep(m, name)
    }

    /// Make the last-added dependency a path dependency at `path` (workspace-relative).
    fn at_path(mut m: Member, path: &str) -> Member {
        m.deps.last_mut().expect("a dependency").path = Some(path.to_string());
        m
    }

    /// Give the last-added dependency a manifest alias (`alias = { package = "<name>" }`).
    fn renamed(mut m: Member, alias: &str) -> Member {
        m.deps.last_mut().expect("a dependency").rename = Some(alias.to_string());
        m
    }

    /// Set the explicit features and `default-features` of the last-added dependency.
    fn edge(mut m: Member, features: &[&str], default_features: bool) -> Member {
        let d = m.deps.last_mut().expect("a dependency");
        d.features = features.iter().map(|s| (*s).to_string()).collect();
        d.uses_default_features = default_features;
        m
    }

    fn dep(m: Member, name: &str) -> Member {
        with_dep(m, name, DepKind::Normal, false)
    }

    fn dev(m: Member, name: &str) -> Member {
        with_dep(m, name, DepKind::Dev, false)
    }

    fn feature(mut m: Member, name: &str, items: &[&str]) -> Member {
        m.features.insert(
            name.to_string(),
            items.iter().map(|s| (*s).to_string()).collect(),
        );
        m
    }

    fn ws(members: Vec<Member>) -> Workspace {
        Workspace::new("/ws".into(), members, Vec::new())
    }

    fn errors(ws: &Workspace) -> Vec<String> {
        check(ws, &Rules::default()).violations
    }

    fn base() -> Vec<Member> {
        vec![
            member("crates/platform/core", "wrapt-core"),
            member("crates/modules/tasks/api", "wrapt-tasks-api"),
            member("crates/modules/tasks/impl", "wrapt-tasks"),
            member("crates/modules/meetings/api", "wrapt-meetings-api"),
            member("crates/modules/meetings/impl", "wrapt-meetings"),
        ]
    }

    // ---- classification: one case per row of section 5.1 ----

    #[rstest]
    #[case(
        "crates/platform/core",
        "wrapt-core",
        Ok(Class::Platform(Layer::Level(0)))
    )]
    #[case(
        "crates/platform/authz",
        "wrapt-authz",
        Ok(Class::Platform(Layer::Level(0)))
    )]
    #[case(
        "crates/platform/doc-format",
        "wrapt-doc-format",
        Ok(Class::Platform(Layer::Level(0)))
    )]
    #[case(
        "crates/platform/config",
        "wrapt-config",
        Ok(Class::Platform(Layer::Level(1)))
    )]
    #[case(
        "crates/platform/telemetry",
        "wrapt-telemetry",
        Ok(Class::Platform(Layer::Level(1)))
    )]
    #[case("crates/platform/db", "wrapt-db", Ok(Class::Platform(Layer::Level(2))))]
    #[case(
        "crates/platform/jobs",
        "wrapt-jobs",
        Ok(Class::Platform(Layer::Level(3)))
    )]
    #[case(
        "crates/platform/events",
        "wrapt-events",
        Ok(Class::Platform(Layer::Level(4)))
    )]
    #[case(
        "crates/platform/graph",
        "wrapt-graph",
        Ok(Class::Platform(Layer::Level(5)))
    )]
    #[case(
        "crates/platform/identity",
        "wrapt-identity",
        Ok(Class::Platform(Layer::Level(5)))
    )]
    #[case(
        "crates/platform/realtime",
        "wrapt-realtime",
        Ok(Class::Platform(Layer::Level(6)))
    )]
    #[case(
        "crates/platform/settings",
        "wrapt-settings",
        Ok(Class::Platform(Layer::Level(6)))
    )]
    #[case(
        "crates/platform/http",
        "wrapt-http",
        Ok(Class::Platform(Layer::Level(7)))
    )]
    #[case(
        "crates/platform/testkit",
        "wrapt-testkit",
        Ok(Class::Platform(Layer::Testkit))
    )]
    #[case("crates/platform/bogus", "wrapt-bogus", Err("unknown platform crate"))]
    #[case("crates/platform/core", "wrapt-corez", Err("must be named wrapt-core"))]
    #[case(
        "crates/services/search/api",
        "wrapt-search-api",
        Ok(Class::ServiceApi)
    )]
    #[case("crates/services/search/impl", "wrapt-search", Ok(Class::ServiceImpl))]
    #[case(
        "crates/services/integrations/github",
        "wrapt-integrations-github",
        Ok(Class::ServiceImpl)
    )]
    #[case(
        "crates/services/search/impl",
        "search",
        Err("must be named wrapt-search")
    )]
    #[case(
        "crates/services/search/impl",
        "wrapt-searching",
        Err("must be named wrapt-search")
    )]
    #[case(
        "crates/services/search/api",
        "wrapt-search",
        Err("must be named wrapt-search-api")
    )]
    #[case(
        "crates/services/search/api",
        "wrapt-find-api",
        Err("must be named wrapt-search-api")
    )]
    #[case(
        "crates/services/integrations/github",
        "github",
        Err("must be named wrapt-*")
    )]
    #[case(
        "crates/services/integrations/github",
        "wrapt-integrations-github-api",
        Ok(Class::ServiceApi)
    )]
    #[case("crates/modules/tasks/api", "wrapt-tasks-api", Ok(Class::ModuleApi("tasks".into())))]
    #[case("crates/modules/tasks/impl", "wrapt-tasks", Ok(Class::ModuleImpl("tasks".into())))]
    #[case(
        "crates/modules/tasks/api",
        "wrapt-tasks",
        Err("must be named wrapt-tasks-api")
    )]
    #[case(
        "crates/modules/tasks/impl",
        "wrapt-tasks-impl",
        Err("must be named wrapt-tasks")
    )]
    #[case(
        "crates/modules/tasks/extra",
        "wrapt-tasks-extra",
        Ok(Class::ModuleLib("tasks".into()))
    )]
    #[case("crates/fixtures/foo", "wrapt-fixture-foo", Ok(Class::Fixture("foo".into())))]
    #[case("crates/plugins/foo", "wrapt-plugin-foo", Ok(Class::Plugin("foo".into())))]
    #[case(
        "crates/fixtures/foo",
        "wrapt-foo",
        Err("must be named wrapt-fixture-foo")
    )]
    #[case(
        "crates/fixtures/foo",
        "wrapt-fixture-bar",
        Err("must be named wrapt-fixture-foo")
    )]
    #[case(
        "crates/fixtures/foo/impl",
        "wrapt-fixture-foo",
        Err("unclassified crate")
    )]
    #[case("crates/apps/app", "wrapt-app", Ok(Class::App))]
    #[case("crates/apps/app", "wrapt-application", Err("must be named wrapt-app"))]
    #[case("crates/apps/server", "wrapt-server", Ok(Class::AppBinary))]
    #[case("crates/apps/worker", "wrapt-worker", Ok(Class::AppBinary))]
    #[case(
        "crates/apps/worker",
        "wrapt-server",
        Err("must be named wrapt-worker")
    )]
    #[case("crates/apps/cli", "wrapt-cli", Ok(Class::Cli))]
    #[case("crates/apps/cli", "harness", Err("must be named wrapt-cli"))]
    #[case("crates/apps/collect", "wrapt-collect", Ok(Class::OutsideBinary))]
    #[case("crates/apps/collect", "anything", Err("must be named wrapt-collect"))]
    #[case("crates/sandbox/runner", "wrapt-sandbox", Ok(Class::OutsideBinary))]
    #[case("crates/sandbox/egress", "wrapt-egress", Ok(Class::OutsideBinary))]
    #[case(
        "crates/sandbox/host-toolchain",
        "wrapt-host-toolchain",
        Ok(Class::Sdk)
    )]
    #[case("crates/sandbox/lima", "wrapt-lima", Ok(Class::Sdk))]
    #[case(
        "crates/sandbox/lima",
        "wrapt-sandbox-lima",
        Err("must be named wrapt-lima")
    )]
    #[case("crates/sandbox/runner", "whatever", Err("must be named wrapt-*"))]
    #[case("xtask", "xtask", Ok(Class::Exempt))]
    #[case("workspace-hack", "workspace-hack", Ok(Class::Exempt))]
    #[case(
        "crates/modules/ab/stats",
        "wrapt-ab-stats",
        Ok(Class::ModuleLib("ab".into()))
    )]
    #[case(
        "crates/modules/ab/stats",
        "ab-stats",
        Err("must be named wrapt-ab-stats")
    )]
    #[case("crates/apps/eval", "wrapt-eval", Err("unclassified crate"))]
    #[case("crates/misc/foo", "wrapt-foo", Err("unclassified crate"))]
    fn classification(
        #[case] dir: &str,
        #[case] name: &str,
        #[case] expected: Result<Class, &str>,
    ) {
        let got = classify(dir, name);
        match expected {
            Ok(class) => assert_eq!(got, Ok(class)),
            Err(fragment) => {
                let msg = got.expect_err("should not classify");
                assert!(msg.contains(fragment), "{msg:?} lacks {fragment:?}");
            }
        }
    }

    // ---- plugins that are programs of their own (ADR-0136) ----

    /// A plugin with the module `ab`, and an edge from it: what it runs and what its tests use.
    fn plugin_edge(to: &str, kind: fn(Member, &str) -> Member) -> Vec<String> {
        let mut w = lib_ws(vec![member("crates/plugins/ab", "wrapt-plugin-ab")]);
        for m in &mut w.members {
            if m.name == "wrapt-plugin-ab" {
                *m = kind(m.clone(), to);
            }
        }
        errors(&w)
    }

    #[rstest]
    #[case("wrapt-ab")]
    #[case("wrapt-tasks-api")]
    #[case("wrapt-db")]
    fn a_plugin_runs_its_own_module_and_uses_contracts(#[case] to: &str) {
        assert_eq!(plugin_edge(to, dep), Vec::<String>::new());
    }

    #[rstest]
    #[case("wrapt-tasks")]
    #[case("wrapt-ab-stats")]
    #[case("wrapt-app")]
    fn a_plugin_uses_the_rest_of_the_server_in_tests_only(#[case] to: &str) {
        let errs = plugin_edge(to, dep);
        assert_eq!(errs.len(), 1, "{errs:?}");
        let start = format!("error: wrapt-plugin-ab depends on {to} ");
        assert!(errs[0].starts_with(&start), "{}", errs[0]);
        assert_eq!(plugin_edge(to, dev), Vec::<String>::new());
    }

    // ---- module library crates (DT8, ADR-0072) ----

    fn lib_ws(extra: Vec<Member>) -> Workspace {
        let mut members = base();
        members.push(member("crates/modules/ab/api", "wrapt-ab-api"));
        members.push(member("crates/modules/ab/impl", "wrapt-ab"));
        members.push(member("crates/modules/ab/stats", "wrapt-ab-stats"));
        members.push(member("crates/platform/db", "wrapt-db"));
        members.push(member("crates/apps/app", "wrapt-app"));
        members.push(member("crates/apps/server", "wrapt-server"));
        members.extend(extra);
        ws(members)
    }

    fn with_edge(from: &str, to: &str) -> Vec<String> {
        let mut w = lib_ws(Vec::new());
        for m in &mut w.members {
            if m.name == from {
                *m = dep(m.clone(), to);
            }
        }
        errors(&w)
    }

    #[test]
    fn module_lib_is_allowed_from_its_own_impl_and_app() {
        assert_eq!(
            with_edge("wrapt-ab", "wrapt-ab-stats"),
            Vec::<String>::new()
        );
        assert_eq!(
            with_edge("wrapt-app", "wrapt-ab-stats"),
            Vec::<String>::new()
        );
    }

    #[rstest]
    #[case("wrapt-tasks")]
    #[case("wrapt-ab-api")]
    #[case("wrapt-core")]
    #[case("wrapt-db")]
    #[case("wrapt-server")]
    fn module_lib_is_refused_from_everything_else(#[case] from: &str) {
        let errs = with_edge(from, "wrapt-ab-stats");
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with(&format!(
                "error: {from} depends on wrapt-ab-stats (module library)."
            )),
            "{}",
            errs[0]
        );
        assert!(errs[0].contains("wrapt-ab"), "{}", errs[0]);
    }

    #[test]
    fn module_lib_may_depend_on_core_and_authz_only() {
        let authz = member("crates/platform/authz", "wrapt-authz");
        let mut w = lib_ws(vec![authz]);
        for m in &mut w.members {
            if m.name == "wrapt-ab-stats" {
                *m = dep(m.clone(), "wrapt-core");
                *m = dep(m.clone(), "wrapt-authz");
                *m = dev(m.clone(), "wrapt-core");
            }
        }
        assert_eq!(errors(&w), Vec::<String>::new());
        let errs = with_edge("wrapt-ab-stats", "wrapt-db");
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("error: wrapt-ab-stats depends on wrapt-db"));
        let errs = with_edge("wrapt-ab-stats", "wrapt-ab-api");
        assert_eq!(errs.len(), 1, "{errs:?}");
    }

    #[rstest]
    #[case("tokio")]
    #[case("sqlx")]
    #[case("axum")]
    #[case("reqwest")]
    fn module_lib_forbids_runtime_externals(#[case] external: &str) {
        let errs = with_edge("wrapt-ab-stats", external);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with(&format!("error: wrapt-ab-stats depends on {external}")),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn module_lib_forbidden_external_applies_to_dev_dependencies() {
        let mut w = lib_ws(Vec::new());
        for m in &mut w.members {
            if m.name == "wrapt-ab-stats" {
                *m = dev(m.clone(), "tokio");
            }
        }
        assert_eq!(errors(&w).len(), 1);
    }

    #[test]
    fn module_lib_may_use_plain_externals() {
        assert_eq!(with_edge("wrapt-ab-stats", "statrs"), Vec::<String>::new());
    }

    // ---- allowed and forbidden edges ----

    #[test]
    fn clean_graph_passes_and_counts_crates() {
        let mut members = base();
        members[2] = dep(members[2].clone(), "wrapt-tasks-api");
        members[2] = dep(members[2].clone(), "wrapt-core");
        members[1] = dep(members[1].clone(), "wrapt-core");
        members[1] = dep(members[1].clone(), "serde");
        let w = ws(members);
        let report = check(&w, &Rules::default());
        assert!(report.violations.is_empty(), "{:?}", report.violations);
        assert_eq!(report.summary(), "arch-check: ok, 5 crates checked");
    }

    #[test]
    fn module_impl_to_other_impl_gives_the_adr_message() {
        let mut members = base();
        members[4] = dep(members[4].clone(), "wrapt-tasks");
        assert_eq!(
            errors(&ws(members)),
            vec![
                "error: wrapt-meetings depends on wrapt-tasks (impl). Depend on \
                 wrapt-tasks-api and call TasksService instead."
                    .to_string()
            ]
        );
    }

    #[test]
    fn module_impl_may_dev_depend_on_a_listed_foundation_impl_only() {
        let mut members = base();
        members.push(member("crates/modules/directory/impl", "wrapt-directory"));
        members.push(member("crates/modules/crm/impl", "wrapt-crm"));
        let i = members.len() - 1;
        // A normal edge is refused, a dev edge is allowed only for the listed pair.
        members[i] = dep(members[i].clone(), "wrapt-directory");
        assert_eq!(errors(&ws(members.clone())).len(), 1);
        members[i] = dev(
            member("crates/modules/crm/impl", "wrapt-crm"),
            "wrapt-directory",
        );
        assert_eq!(errors(&ws(members.clone())), Vec::<String>::new());
        let mut other = base();
        other[4] = dev(other[4].clone(), "wrapt-tasks");
        assert_eq!(
            errors(&ws(other)).len(),
            1,
            "an unlisted dev edge stays refused"
        );
    }

    #[test]
    fn api_may_use_identifiers_but_no_other_platform_crate() {
        let mut members = base();
        members.push(member("crates/platform/identifiers", "wrapt-identifiers"));
        members.push(member("crates/platform/db", "wrapt-db"));
        members[1] = dep(members[1].clone(), "wrapt-identifiers");
        assert_eq!(errors(&ws(members.clone())), Vec::<String>::new());
        members[1] = dep(members[1].clone(), "wrapt-db");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("error: wrapt-tasks-api depends on wrapt-db"));
    }

    #[test]
    fn module_impl_may_use_any_module_api_platform_and_service_api() {
        let mut members = base();
        members.push(member("crates/platform/db", "wrapt-db"));
        members.push(member("crates/services/search/api", "wrapt-search-api"));
        let mut m = dep(members[4].clone(), "wrapt-tasks-api");
        m = dep(m, "wrapt-meetings-api");
        m = dep(m, "wrapt-db");
        m = dep(m, "wrapt-search-api");
        members[4] = m;
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn module_api_to_service_api_fails() {
        let mut members = base();
        members.push(member("crates/services/search/api", "wrapt-search-api"));
        members[1] = dep(members[1].clone(), "wrapt-search-api");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("error: wrapt-tasks-api depends on wrapt-search-api"));
    }

    #[test]
    fn service_api_to_module_api_fails() {
        let mut members = base();
        members.push(member("crates/services/search/api", "wrapt-search-api"));
        members[5] = dep(members[5].clone(), "wrapt-tasks-api");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("error: wrapt-search-api depends on wrapt-tasks-api"));
    }

    #[test]
    fn service_api_to_other_service_api_and_core_passes() {
        let mut members = base();
        members.push(member("crates/services/search/api", "wrapt-search-api"));
        members.push(member("crates/services/files/api", "wrapt-files-api"));
        members[5] = dep(members[5].clone(), "wrapt-files-api");
        members[5] = dep(members[5].clone(), "wrapt-core");
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn module_api_to_other_module_api_passes_but_to_impl_fails() {
        let mut members = base();
        members[3] = dep(members[3].clone(), "wrapt-tasks-api");
        assert_eq!(errors(&ws(members.clone())), Vec::<String>::new());
        members[3] = dep(members[3].clone(), "wrapt-tasks");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("error: wrapt-meetings-api depends on wrapt-tasks"));
    }

    #[test]
    fn service_impl_to_module_api_fails_unless_excepted() {
        let mut members = base();
        members.push(dep(
            member("crates/services/search/impl", "wrapt-search"),
            "wrapt-tasks-api",
        ));
        let w = ws(members);
        let errs = errors(&w);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("error: wrapt-search depends on wrapt-tasks-api"));

        let rules = Rules {
            api_external_exceptions: &[],
            service_module_exceptions: &[EdgeException {
                from: "wrapt-search",
                to: "wrapt-tasks-api",
                reason: "test",
                adr: "ADR-0000",
            }],
        };
        assert!(check(&w, &rules).violations.is_empty());
    }

    #[test]
    fn api_external_exception_is_honoured() {
        let mut members = base();
        members[1] = dep(members[1].clone(), "tokio");
        let w = ws(members);
        assert_eq!(errors(&w).len(), 1);
        let rules = Rules {
            api_external_exceptions: &[ApiException {
                krate: "wrapt-tasks-api",
                dependency: "tokio",
                reason: "tokio::sync types",
                adr: "ADR-0002",
            }],
            service_module_exceptions: &[],
        };
        assert!(check(&w, &rules).violations.is_empty());
    }

    #[rstest]
    #[case(
        "crates/platform/core",
        "wrapt-core",
        "crates/platform/db",
        "wrapt-db",
        true
    )]
    #[case(
        "crates/platform/db",
        "wrapt-db",
        "crates/platform/core",
        "wrapt-core",
        false
    )]
    #[case(
        "crates/platform/config",
        "wrapt-config",
        "crates/platform/telemetry",
        "wrapt-telemetry",
        false
    )]
    #[case(
        "crates/platform/http",
        "wrapt-http",
        "crates/platform/events",
        "wrapt-events",
        false
    )]
    #[case(
        "crates/platform/events",
        "wrapt-events",
        "crates/platform/http",
        "wrapt-http",
        true
    )]
    #[case(
        "crates/platform/clickhouse",
        "wrapt-clickhouse",
        "crates/platform/config",
        "wrapt-config",
        false
    )]
    #[case(
        "crates/platform/config",
        "wrapt-config",
        "crates/platform/clickhouse",
        "wrapt-clickhouse",
        true
    )]
    fn platform_layers(
        #[case] from_dir: &str,
        #[case] from: &str,
        #[case] to_dir: &str,
        #[case] to: &str,
        #[case] fails: bool,
    ) {
        let w = ws(vec![dep(member(from_dir, from), to), member(to_dir, to)]);
        let errs = errors(&w);
        assert_eq!(!errs.is_empty(), fails, "{errs:?}");
        if fails {
            assert!(errs[0].starts_with(&format!("error: {from} depends on {to}")));
        }
    }

    #[test]
    fn platform_may_not_depend_on_modules() {
        let mut members = base();
        members[0] = dep(members[0].clone(), "wrapt-tasks-api");
        assert_eq!(errors(&ws(members)).len(), 1);
    }

    #[test]
    fn cli_outside_binaries_and_app_binaries() {
        let mut members = base();
        members.push(member("crates/platform/db", "wrapt-db"));
        members.push(member("crates/platform/config", "wrapt-config"));
        members.push(member("crates/apps/app", "wrapt-app"));
        // Cli: core + api crates ok, db not.
        let mut cli = member("crates/apps/cli", "wrapt-cli");
        cli = dep(cli, "wrapt-core");
        cli = dep(cli, "wrapt-tasks-api");
        members.push(cli.clone());
        assert_eq!(errors(&ws(members.clone())), Vec::<String>::new());
        let last = members.len() - 1;
        members[last] = dep(cli, "wrapt-db");
        assert_eq!(errors(&ws(members.clone())).len(), 1);
        // Outside binary: config ok, db not, impl not (DT3a: the ClickHouse client and the
        // analytics module libraries are ok too, see `outside_binary_may_link_clickhouse_and_analytics_libs`).
        members[last] = dep(
            dep(
                member("crates/apps/collect", "wrapt-collect"),
                "wrapt-config",
            ),
            "wrapt-tasks-api",
        );
        assert_eq!(errors(&ws(members.clone())), Vec::<String>::new());
        members[last] = dep(
            member("crates/apps/collect", "wrapt-collect"),
            "wrapt-tasks",
        );
        assert_eq!(errors(&ws(members.clone())).len(), 1);
        // App binary: platform and app ok, modules not.
        members[last] = dep(
            dep(member("crates/apps/server", "wrapt-server"), "wrapt-app"),
            "wrapt-db",
        );
        assert_eq!(errors(&ws(members.clone())), Vec::<String>::new());
        members[last] = dep(member("crates/apps/server", "wrapt-server"), "wrapt-tasks");
        assert_eq!(errors(&ws(members.clone())).len(), 1);
        // App: everything.
        let mut app = member("crates/apps/app", "wrapt-app");
        for n in ["wrapt-tasks", "wrapt-tasks-api", "wrapt-db", "wrapt-core"] {
            app = dep(app, n);
        }
        members[5 + 1] = app;
        members.truncate(7);
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    // ---- wrapt-lima (OV4i): an SDK-role crate under crates/sandbox ----

    fn lima_ws(from: &str, to: &str) -> Vec<String> {
        let mut members = base();
        members.push(member("crates/apps/app", "wrapt-app"));
        members.push(member("crates/apps/cli", "wrapt-cli"));
        members.push(member("crates/sandbox/lima", "wrapt-lima"));
        for m in &mut members {
            if m.name == from {
                *m = dep(m.clone(), to);
            }
        }
        errors(&ws(members))
    }

    #[test]
    fn wrapt_lima_may_be_used_by_the_cli_and_the_app() {
        assert_eq!(lima_ws("wrapt-cli", "wrapt-lima"), Vec::<String>::new());
        assert_eq!(lima_ws("wrapt-app", "wrapt-lima"), Vec::<String>::new());
    }

    #[test]
    fn wrapt_lima_may_not_depend_on_a_wrapt_crate() {
        let errs = lima_ws("wrapt-lima", "wrapt-core");
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-lima depends on wrapt-core"),
            "{}",
            errs[0]
        );
    }

    // ---- external crate rules ----

    #[rstest]
    #[case("sqlx", true)]
    #[case("tokio-util", true)]
    #[case("axum", true)]
    #[case("axum-extra", true)]
    #[case("reqwest", true)]
    #[case("tokio", true)]
    #[case("sqlx-core", true)]
    #[case("serde", false)]
    #[case("tokiolike", false)]
    fn api_crates_forbidden_externals(#[case] external: &str, #[case] fails: bool) {
        let mut members = base();
        members[1] = dep(members[1].clone(), external);
        let errs = errors(&ws(members));
        assert_eq!(!errs.is_empty(), fails, "{errs:?}");
        if fails {
            assert!(errs[0].starts_with(&format!("error: wrapt-tasks-api depends on {external}")));
        }
    }

    #[test]
    fn forbidden_external_applies_to_dev_dependencies_and_service_api() {
        let mut members = base();
        members.push(dev(
            member("crates/services/search/api", "wrapt-search-api"),
            "tokio",
        ));
        assert_eq!(errors(&ws(members)).len(), 1);
    }

    #[test]
    fn impl_crates_may_use_forbidden_externals() {
        let mut members = base();
        members[2] = dep(members[2].clone(), "sqlx");
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn core_with_required_tokio_fails() {
        let mut members = base();
        members[0] = dep(members[0].clone(), "tokio");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("error: wrapt-core depends on tokio"));
    }

    #[test]
    fn core_with_optional_tokio_passes() {
        let mut members = base();
        members[0] = with_dep(members[0].clone(), "tokio", DepKind::Normal, true);
        members[0] = feature(members[0].clone(), "tokio", &["dep:tokio"]);
        members[0] = feature(members[0].clone(), "default", &[]);
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[rstest]
    #[case(&["dep:tokio"])]
    #[case(&["tokio"])]
    #[case(&["db"])]
    #[case(&["tokio/sync"])]
    fn core_with_optional_tokio_enabled_by_default_fails(#[case] default: &[&str]) {
        let mut members = base();
        members[0] = with_dep(members[0].clone(), "tokio", DepKind::Normal, true);
        members[0] = feature(members[0].clone(), "db", &["dep:tokio"]);
        members[0] = feature(members[0].clone(), "default", default);
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("error: wrapt-core depends on tokio"));
        assert!(errs[0].contains("default"));
    }

    #[test]
    fn optional_tokio_with_weak_feature_in_default_passes() {
        let mut members = base();
        members[0] = with_dep(members[0].clone(), "tokio", DepKind::Normal, true);
        members[0] = feature(members[0].clone(), "default", &["tokio?/sync"]);
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn core_with_renamed_optional_sqlx_enabled_by_default_fails() {
        let mut members = base();
        members[0] = with_dep(members[0].clone(), "sqlx", DepKind::Normal, true);
        members[0] = renamed(members[0].clone(), "db");
        members[0] = feature(members[0].clone(), "default", &["dep:db"]);
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-core depends on sqlx"),
            "{}",
            errs[0]
        );
        assert!(errs[0].contains("default"));
    }

    #[test]
    fn core_with_renamed_optional_sqlx_behind_a_non_default_feature_passes() {
        let mut members = base();
        members[0] = with_dep(members[0].clone(), "sqlx", DepKind::Normal, true);
        members[0] = renamed(members[0].clone(), "db");
        members[0] = feature(members[0].clone(), "sqlx", &["dep:db"]);
        members[0] = feature(members[0].clone(), "default", &[]);
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    fn core_with_sqlx_feature() -> Member {
        let mut core = with_dep(
            member("crates/platform/core", "wrapt-core"),
            "sqlx",
            DepKind::Normal,
            true,
        );
        core = feature(core, "sqlx", &["dep:sqlx"]);
        feature(core, "default", &[])
    }

    #[test]
    fn second_declaration_enabling_core_sqlx_fails() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = dep(members[1].clone(), "wrapt-core");
        members[1] = edge(
            second_declaration(members[1].clone(), "wrapt-core"),
            &["sqlx"],
            true,
        );
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn second_declaration_with_default_features_enables_core_default_sqlx() {
        let mut members = base();
        members[0] = feature(core_with_sqlx_feature(), "default", &["sqlx"]);
        members[1] = edge(dep(members[1].clone(), "wrapt-core"), &[], false);
        members[1] = second_declaration(members[1].clone(), "wrapt-core");
        let errs = errors(&ws(members));
        assert!(
            errs.iter()
                .any(|e| e.starts_with("error: wrapt-core depends on sqlx")),
            "{errs:?}"
        );
    }

    #[test]
    fn direct_tokio_dependency_of_an_api_crate_fails() {
        let mut members = base();
        members[1] = dep(members[1].clone(), "tokio");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-tasks-api depends on tokio"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn api_crate_optional_direct_tokio_fails() {
        let mut members = base();
        members[1] = with_dep(members[1].clone(), "tokio", DepKind::Normal, true);
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-tasks-api depends on tokio"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn non_member_path_dependency_fails() {
        let mut members = base();
        members[1] = at_path(dep(members[1].clone(), "sqlxwrap"), "tools/sqlxwrap");
        let errs = errors(&ws(members));
        assert_eq!(
            errs,
            vec![
                "error: wrapt-tasks-api depends on sqlxwrap through a path that is not a \
                 workspace member (tools/sqlxwrap). Add the crate to [workspace] members so \
                 arch-check classifies it, or depend on a published crate."
                    .to_string()
            ]
        );
    }

    #[test]
    fn member_path_dependency_is_not_reported_as_non_member() {
        let mut members = base();
        members[1] = at_path(
            dep(members[1].clone(), "wrapt-core"),
            "crates/platform/core",
        );
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn api_crate_enabling_a_forbidden_core_feature_fails() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = edge(dep(members[1].clone(), "wrapt-core"), &["sqlx"], true);
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
            "{}",
            errs[0]
        );
        assert!(
            errs[0].contains("sqlx") && errs[0].contains("impl crate"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn api_crate_enabling_a_feature_that_reaches_a_renamed_dep_fails() {
        let mut members = base();
        let mut core = with_dep(members[0].clone(), "tokio", DepKind::Normal, true);
        core = renamed(core, "rt");
        core = feature(core, "runtime", &["dep:rt"]);
        members[0] = feature(core, "default", &[]);
        members[1] = edge(dep(members[1].clone(), "wrapt-core"), &["runtime"], true);
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].contains("`runtime`") && errs[0].contains("tokio"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn api_crate_with_default_features_passes_when_core_default_is_clean() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = edge(dep(members[1].clone(), "wrapt-core"), &[], true);
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    // ---- dev-dependency features of -api roots (D7) ----

    #[test]
    fn api_dev_declaration_enabling_a_core_feature_fails_next_to_a_plain_normal_one() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = dep(members[1].clone(), "wrapt-core");
        members[1] = edge(dev(members[1].clone(), "wrapt-core"), &["sqlx"], true);
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn api_dev_only_declaration_enabling_a_core_feature_fails() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = edge(dev(members[1].clone(), "wrapt-core"), &["sqlx"], true);
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn api_dev_declaration_without_features_passes_when_core_default_is_clean() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = dev(members[1].clone(), "wrapt-core");
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn dev_dependencies_of_core_and_authz_are_never_followed() {
        let mut members = base();
        members[0] = dev(members[0].clone(), "tokio");
        members[1] = dep(members[1].clone(), "wrapt-core");
        members.push(dev(member("crates/platform/authz", "wrapt-authz"), "tokio"));
        members[1] = dep(members[1].clone(), "wrapt-authz");
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn dev_dependencies_of_a_non_root_dependency_are_never_followed() {
        // The -api crate depends on authz; authz dev-depends on core with the sqlx feature.
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members.push(edge(
            dev(member("crates/platform/authz", "wrapt-authz"), "wrapt-core"),
            &["sqlx"],
            true,
        ));
        members[1] = dep(members[1].clone(), "wrapt-authz");
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn dev_features_of_one_api_crate_do_not_leak_into_another() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = edge(dev(members[1].clone(), "wrapt-core"), &["sqlx"], true);
        members[3] = dep(members[3].clone(), "wrapt-core");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-tasks-api enables"),
            "{}",
            errs[0]
        );
    }

    // ---- forwarded features ----

    fn authz_member() -> Member {
        member("crates/platform/authz", "wrapt-authz")
    }

    #[test]
    fn api_default_forwarding_core_sqlx_fails() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = feature(
            dep(members[1].clone(), "wrapt-core"),
            "default",
            &["wrapt-core/sqlx"],
        );
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn api_non_default_feature_forwarding_core_sqlx_fails() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = feature(
            dep(members[1].clone(), "wrapt-core"),
            "db",
            &["wrapt-core/sqlx"],
        );
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-tasks-api enables feature `sqlx` of wrapt-core"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn api_forwarding_through_renamed_core_and_renamed_sqlx_fails() {
        let mut members = base();
        let mut core = with_dep(members[0].clone(), "sqlx", DepKind::Normal, true);
        core = renamed(core, "db");
        core = feature(core, "sqlx", &["dep:db"]);
        members[0] = feature(core, "default", &[]);
        let mut api = renamed(dep(members[1].clone(), "wrapt-core"), "base");
        api = feature(api, "extra", &["base/sqlx"]);
        members[1] = api;
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("`sqlx` of wrapt-core"), "{}", errs[0]);
    }

    #[test]
    fn authz_default_forwarding_core_sqlx_fails() {
        let mut authz = dep(authz_member(), "wrapt-core");
        authz = feature(authz, "default", &["wrapt-core/sqlx"]);
        // No -api consumer: authz is checked as a root on its own.
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members.push(authz.clone());
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-authz")
                && errs[0].contains("`default`")
                && errs[0].contains("`wrapt-core/sqlx`")
                && errs[0].contains("pulls in sqlx"),
            "{}",
            errs[0]
        );
        // With an -api consumer the chain names both hops.
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = dep(members[1].clone(), "wrapt-authz");
        members.push(authz);
        let errs = errors(&ws(members));
        assert!(
            errs.iter().any(|e| e.starts_with(
                "error: wrapt-tasks-api depends on wrapt-authz, whose feature `default` \
                 enables `wrapt-core/sqlx`, which pulls in sqlx."
            )),
            "{errs:?}"
        );
    }

    #[test]
    fn authz_edge_enabling_core_sqlx_fails() {
        let authz = edge(dep(authz_member(), "wrapt-core"), &["sqlx"], true);
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members.push(authz.clone());
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-authz depends on wrapt-core with feature `sqlx`"),
            "{}",
            errs[0]
        );
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = dep(members[1].clone(), "wrapt-authz");
        members.push(authz);
        let errs = errors(&ws(members));
        assert!(
            errs.iter().any(|e| e.starts_with(
                "error: wrapt-tasks-api depends on wrapt-authz, whose dependency on \
                 `wrapt-core` enables feature `sqlx`, which pulls in sqlx."
            )),
            "{errs:?}"
        );
    }

    #[test]
    fn weak_forward_on_non_optional_member_counts() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        members[1] = feature(
            dep(members[1].clone(), "wrapt-core"),
            "db",
            &["wrapt-core?/sqlx"],
        );
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("`sqlx` of wrapt-core"), "{}", errs[0]);
    }

    #[test]
    fn weak_forward_on_unenabled_optional_member_does_not_count() {
        let mut members = base();
        members[0] = core_with_sqlx_feature();
        let api = with_dep(members[1].clone(), "wrapt-core", DepKind::Normal, true);
        members[1] = feature(api, "db", &["wrapt-core?/sqlx"]);
        assert_eq!(errors(&ws(members.clone())), Vec::<String>::new());
        // Once another feature enables the optional member the weak forward applies.
        members[1] = feature(members[1].clone(), "full", &["dep:wrapt-core", "db"]);
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
    }

    #[test]
    fn service_impl_to_other_service_impl_is_forbidden_with_a_hint() {
        let mut members = base();
        members.push(member("crates/services/search/impl", "wrapt-search"));
        members.push(dep(
            member("crates/services/files/impl", "wrapt-files"),
            "wrapt-search",
        ));
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: wrapt-files depends on wrapt-search (service impl)"),
            "{}",
            errs[0]
        );
        assert!(errs[0].contains("-api crate"), "{}", errs[0]);
    }

    #[test]
    fn a_dev_dependency_on_itself_is_not_an_edge() {
        // A crate's tests enable its own test-support feature this way (`wrapt-http`,
        // `wrapt-mail`); it crosses no boundary. A normal dependency on itself is still checked.
        let mut members = base();
        members.push(with_dep(
            member("crates/services/mail/impl", "wrapt-mail"),
            "wrapt-mail",
            DepKind::Dev,
            false,
        ));
        assert_eq!(errors(&ws(members.clone())), Vec::<String>::new());
        let last = members.len() - 1;
        members[last] = with_dep(
            member("crates/services/mail/impl", "wrapt-mail"),
            "wrapt-mail",
            DepKind::Normal,
            false,
        );
        assert_eq!(errors(&ws(members)).len(), 1);
    }

    // ---- testkit and exemptions ----

    #[test]
    fn testkit_as_normal_dependency_fails_and_as_dev_passes() {
        let mut members = base();
        members.push(member("crates/platform/testkit", "wrapt-testkit"));
        members[2] = dep(members[2].clone(), "wrapt-testkit");
        let errs = errors(&ws(members.clone()));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("error: wrapt-tasks depends on wrapt-testkit"));
        assert!(errs[0].contains("dev-dependencies"));
        members[2].deps.clear();
        members[2] = dev(members[2].clone(), "wrapt-testkit");
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn testkit_may_depend_on_anything() {
        let mut members = base();
        members.push(dep(
            dep(
                member("crates/platform/testkit", "wrapt-testkit"),
                "wrapt-tasks",
            ),
            "wrapt-meetings-api",
        ));
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn workspace_hack_and_xtask_are_exempt() {
        let mut members = base();
        members.push(member("workspace-hack", "workspace-hack"));
        members.push(dep(member("xtask", "xtask"), "wrapt-tasks"));
        members[1] = dep(members[1].clone(), "workspace-hack");
        members[2] = dep(members[2].clone(), "workspace-hack");
        members[0] = dep(members[0].clone(), "workspace-hack");
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    // ---- fixture crates (KR2 D1) ----

    fn fixture_members() -> Vec<Member> {
        let mut members = base();
        members.push(member("crates/fixtures/foo", "wrapt-fixture-foo"));
        members.push(member("crates/platform/db", "wrapt-db"));
        members.push(member("crates/platform/testkit", "wrapt-testkit"));
        members
    }

    fn fixture_index(members: &[Member], name: &str) -> usize {
        members.iter().position(|m| m.name == name).expect("member")
    }

    #[test]
    fn fixture_may_depend_on_platform_crates_and_testkit_as_dev() {
        let mut members = fixture_members();
        let i = fixture_index(&members, "wrapt-fixture-foo");
        members[i] = dev(
            dep(dep(members[i].clone(), "wrapt-db"), "wrapt-core"),
            "wrapt-testkit",
        );
        members[i] = dep(members[i].clone(), "workspace-hack");
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn fixture_depending_on_testkit_normally_fails() {
        let mut members = fixture_members();
        let i = fixture_index(&members, "wrapt-fixture-foo");
        members[i] = dep(members[i].clone(), "wrapt-testkit");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("dev-dependencies"), "{}", errs[0]);
    }

    #[rstest]
    #[case("wrapt-tasks-api", "module api")]
    #[case("wrapt-tasks", "module impl")]
    fn fixture_depending_on_module_crates_fails_with_what_to_do(
        #[case] target: &str,
        #[case] what: &str,
    ) {
        for kind in [DepKind::Normal, DepKind::Dev] {
            let mut members = fixture_members();
            let i = fixture_index(&members, "wrapt-fixture-foo");
            members[i] = with_dep(members[i].clone(), target, kind, false);
            let errs = errors(&ws(members));
            assert_eq!(errs.len(), 1, "{errs:?}");
            assert!(
                errs[0].starts_with(&format!(
                    "error: wrapt-fixture-foo depends on {target} ({what})."
                )),
                "{}",
                errs[0]
            );
            assert!(errs[0].contains("Fixture crates may depend only on platform"));
        }
    }

    #[test]
    fn fixture_depending_on_a_service_crate_fails() {
        let mut members = fixture_members();
        members.push(member("crates/services/search/impl", "wrapt-search"));
        let i = fixture_index(&members, "wrapt-fixture-foo");
        members[i] = dep(members[i].clone(), "wrapt-search");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("(service impl)"), "{}", errs[0]);
    }

    #[rstest]
    #[case("wrapt-db")]
    #[case("wrapt-tasks")]
    #[case("wrapt-tasks-api")]
    fn edges_into_a_fixture_must_be_dev_dependencies(#[case] from: &str) {
        for kind in [DepKind::Normal, DepKind::Build] {
            let mut members = fixture_members();
            let i = fixture_index(&members, from);
            members[i] = with_dep(members[i].clone(), "wrapt-fixture-foo", kind, false);
            let errs = errors(&ws(members));
            assert!(
                errs.iter().any(|e| e.starts_with(&format!(
                    "error: {from} depends on wrapt-fixture-foo (fixture crate) as a normal \
                     or build dependency."
                )) && e.contains("[dev-dependencies]")),
                "{from} {kind:?}: {errs:?}"
            );
        }
    }

    #[rstest]
    #[case("wrapt-db")]
    #[case("wrapt-tasks")]
    fn dev_dependencies_on_a_fixture_pass(#[case] from: &str) {
        let mut members = fixture_members();
        let i = fixture_index(&members, from);
        members[i] = dev(members[i].clone(), "wrapt-fixture-foo");
        assert_eq!(errors(&ws(members)), Vec::<String>::new());
    }

    #[test]
    fn app_binaries_cannot_link_fixtures() {
        let mut members = fixture_members();
        members.push(member("crates/apps/server", "wrapt-server"));
        let i = fixture_index(&members, "wrapt-server");
        members[i] = dep(members[i].clone(), "wrapt-fixture-foo");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("dev-dependencies"), "{}", errs[0]);
    }

    // ---- the CLI's dev-dependencies (ADR-0012 plan D16) ----

    fn cli_members() -> Vec<Member> {
        let mut members = fixture_members();
        members.push(member("crates/platform/http", "wrapt-http"));
        members.push(member("crates/services/mcp/api", "wrapt-mcp-api"));
        members.push(member("crates/services/mcp/impl", "wrapt-mcp"));
        members.push(member("crates/apps/app", "wrapt-app"));
        members.push(member("crates/apps/cli", "wrapt-cli"));
        members
    }

    fn cli_with(f: impl FnOnce(Member) -> Member) -> Workspace {
        let mut members = cli_members();
        let i = fixture_index(&members, "wrapt-cli");
        members[i] = f(dep(members[i].clone(), "wrapt-core"));
        ws(members)
    }

    #[rstest]
    #[case("wrapt-http")]
    #[case("wrapt-db")]
    #[case("wrapt-mcp")]
    #[case("wrapt-mcp-api")]
    #[case("wrapt-testkit")]
    #[case("wrapt-fixture-foo")]
    fn cli_may_name_platform_and_service_crates_as_dev_dependencies(#[case] name: &str) {
        let w = cli_with(|m| dev(m, name));
        assert_eq!(errors(&w), Vec::<String>::new());
    }

    #[rstest]
    #[case("wrapt-http")]
    #[case("wrapt-mcp")]
    #[case("wrapt-testkit")]
    #[case("wrapt-fixture-foo")]
    fn cli_may_not_name_them_as_normal_dependencies(#[case] name: &str) {
        let w = cli_with(|m| dep(m, name));
        assert_eq!(errors(&w).len(), 1, "{:?}", errors(&w));
    }

    #[test]
    fn cli_may_depend_normally_on_core_and_api_crates() {
        let w = cli_with(|m| dep(dep(m, "wrapt-mcp-api"), "wrapt-tasks-api"));
        assert_eq!(errors(&w), Vec::<String>::new());
    }

    #[rstest]
    #[case("wrapt-tasks", "module impl")]
    #[case("wrapt-app", "app")]
    fn cli_may_not_name_module_impl_crates_or_the_app_even_as_dev(
        #[case] name: &str,
        #[case] class: &str,
    ) {
        for kind in [DepKind::Dev, DepKind::Normal] {
            let w = cli_with(|m| with_dep(m, name, kind, false));
            let errs = errors(&w);
            assert_eq!(errs.len(), 1, "{kind:?}: {errs:?}");
            assert!(errs[0].contains(class), "{}", errs[0]);
        }
    }

    fn collect_with(extra: &[(&str, &str)], dep_name: &str) -> Workspace {
        let mut members = base();
        for (dir, name) in extra {
            members.push(member(dir, name));
        }
        members.push(dep(
            member("crates/apps/collect", "wrapt-collect"),
            dep_name,
        ));
        ws(members)
    }

    #[rstest]
    #[case("wrapt-clickhouse", ("crates/platform/clickhouse", "wrapt-clickhouse"))]
    #[case(
        "wrapt-analytics-ingest",
        ("crates/modules/analytics/ingest", "wrapt-analytics-ingest")
    )]
    #[case(
        "wrapt-analytics-api",
        ("crates/modules/analytics/api", "wrapt-analytics-api")
    )]
    fn outside_binary_may_link_clickhouse_and_analytics_libs(
        #[case] name: &str,
        #[case] target: (&str, &str),
    ) {
        let w = collect_with(&[target], name);
        assert_eq!(errors(&w), Vec::<String>::new());
    }

    #[rstest]
    #[case("wrapt-db", ("crates/platform/db", "wrapt-db"), "platform layer")]
    #[case("wrapt-analytics", ("crates/modules/analytics/impl", "wrapt-analytics"), "module impl")]
    #[case("wrapt-files", ("crates/services/files/impl", "wrapt-files"), "service impl")]
    #[case("wrapt-tasks-lib", ("crates/modules/tasks/lib", "wrapt-tasks-lib"), "module library")]
    fn outside_binary_still_refuses_postgres_impls_and_other_libs(
        #[case] name: &str,
        #[case] target: (&str, &str),
        #[case] class: &str,
    ) {
        let w = collect_with(&[target], name);
        let errs = errors(&w);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains(class), "{}", errs[0]);
    }

    #[test]
    fn dev_edges_stay_forbidden_for_the_other_binaries() {
        let mut members = cli_members();
        members.push(member("crates/apps/collect", "wrapt-collect"));
        let i = fixture_index(&members, "wrapt-collect");
        members[i] = dev(members[i].clone(), "wrapt-http");
        assert_eq!(errors(&ws(members)).len(), 1);
    }

    // ---- cycles, membership, classification errors in the graph ----

    #[test]
    fn api_cycle_through_dev_dependency_fails_and_names_the_cycle() {
        let mut members = base();
        members[1] = dev(members[1].clone(), "wrapt-meetings-api");
        members[3] = dep(members[3].clone(), "wrapt-tasks-api");
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with("error: dependency cycle among -api crates: "),
            "{}",
            errs[0]
        );
        assert!(
            errs[0].contains("wrapt-meetings-api -> wrapt-tasks-api -> wrapt-meetings-api"),
            "{}",
            errs[0]
        );
    }

    #[test]
    fn non_member_manifest_under_crates_fails() {
        let w = Workspace::new(
            "/ws".into(),
            base(),
            vec!["crates/modules/orphan/api/Cargo.toml".to_string()],
        );
        let errs = errors(&w);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with(
                "error: crates/modules/orphan/api/Cargo.toml is not a workspace member"
            )
        );
    }

    #[test]
    fn unclassified_and_misnamed_members_are_reported() {
        let mut members = base();
        members.push(member("crates/misc/foo", "wrapt-foo"));
        members.push(member("crates/platform/db", "wrapt-database"));
        let errs = errors(&ws(members));
        assert_eq!(errs.len(), 2, "{errs:?}");
        assert!(
            errs.iter()
                .any(|e| e.starts_with("error: wrapt-foo") && e.contains("unclassified crate"))
        );
        assert!(
            errs.iter()
                .any(|e| e.starts_with("error: wrapt-database") && e.contains("wrapt-db"))
        );
    }

    #[test]
    fn output_is_sorted_stable_and_summarised() {
        let mut members = base();
        members[4] = dep(members[4].clone(), "wrapt-tasks");
        members[1] = dep(members[1].clone(), "sqlx");
        members[2] = dep(members[2].clone(), "wrapt-meetings");
        let w = ws(members);
        let a = check(&w, &Rules::default());
        let b = check(&w, &Rules::default());
        assert_eq!(a.violations, b.violations);
        let mut sorted = a.violations.clone();
        sorted.sort();
        assert_eq!(a.violations, sorted);
        assert_eq!(a.violations.len(), 3);
        assert_eq!(a.summary(), "arch-check: 3 violation(s)");
    }

    #[test]
    fn trait_name_upper_cases_the_first_letter() {
        assert_eq!(service_trait_name("tasks"), "TasksService");
        assert_eq!(service_trait_name("ab"), "AbService");
    }
}
