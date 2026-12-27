//! `xtask module-conformance`: shape checks for every `crates/modules/<m>/` pair.
//!
//! Checks are values implementing [`Check`]; later packages append to
//! [`default_checks`] (registry-based checks of ADR-0010 arrive with their registries).

use std::fs;
use std::path::Path;

use anyhow::Result;

use crate::metadata::{self, DepKind, Member, Workspace};

/// Module short names registered in the ADR set (OR-2, OR-27, OR-29, ADR-0002).
pub const REGISTERED_MODULES: &[&str] = &[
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
    "directory",
    "campaigns",
    "outreach",
    "analytics",
    "shell",
];

/// A module directory `crates/modules/<name>/` and its two crates, when they exist.
#[derive(Debug, Clone)]
pub struct Module {
    /// Directory name, the module short name.
    pub name: String,
    /// Absolute path of the workspace root.
    pub root: std::path::PathBuf,
    /// `api/` exists on disk.
    pub api_dir_exists: bool,
    /// `impl/` exists on disk.
    pub impl_dir_exists: bool,
    /// The `api/` crate, if it is a workspace member.
    pub api: Option<Member>,
    /// The `impl/` crate, if it is a workspace member.
    pub imp: Option<Member>,
}

impl Module {
    fn dir(&self) -> String {
        format!("crates/modules/{}", self.name)
    }
}

/// One conformance violation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Id of the check that produced it.
    pub check: &'static str,
    /// Module short name.
    pub module: String,
    /// What is wrong and what to do.
    pub message: String,
}

impl Finding {
    fn new(check: &'static str, module: &Module, message: impl Into<String>) -> Self {
        Self {
            check,
            module: module.name.clone(),
            message: message.into(),
        }
    }

    fn line(&self) -> String {
        format!(
            "error: [{}] module {}: {}",
            self.check, self.module, self.message
        )
    }
}

/// A module-level check.
pub trait Check {
    /// Stable id, shown in output (`pair`, `name`, ...).
    fn id(&self) -> &'static str;
    /// One-line description of what fails.
    fn description(&self) -> &'static str;
    /// Run the check for one module.
    fn run(&self, module: &Module, workspace: &Workspace) -> Vec<Finding>;
}

/// The checks of section 5.2, in order.
#[must_use]
pub fn default_checks() -> Vec<Box<dyn Check>> {
    vec![
        Box::new(PairCheck),
        Box::new(NameCheck),
        Box::new(ImplUsesApiCheck),
        Box::new(WorkspaceLintsCheck),
        Box::new(ApiDocsCheck),
        Box::new(AdapterCheck),
        Box::new(AuthzMatrixCheck),
    ]
}

/// Result of a run.
#[derive(Debug, Clone)]
pub struct Report {
    /// Findings, sorted by their output line.
    pub findings: Vec<Finding>,
    /// Number of module directories examined.
    pub modules_checked: usize,
}

impl Report {
    /// Output lines, one per finding, sorted.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.findings.iter().map(Finding::line).collect();
        lines.sort();
        lines.dedup();
        lines
    }

    /// The final summary line.
    #[must_use]
    pub fn summary(&self) -> String {
        let n = self.lines().len();
        if n == 0 {
            format!(
                "module-conformance: ok, {} modules checked",
                self.modules_checked
            )
        } else {
            format!("module-conformance: {n} violation(s)")
        }
    }
}

/// Find the module directories under `crates/modules/` that have an `api/` or an `impl/`.
#[must_use]
pub fn discover(ws: &Workspace) -> Vec<Module> {
    let Ok(entries) = fs::read_dir(ws.root.join("crates/modules")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
        .into_iter()
        // A directory with neither `api/` nor `impl/` (only module libraries such as
        // `crates/modules/ab/stats`, ADR-0072) is a module that has not started yet.
        .filter(|name| {
            let dir = ws.root.join("crates/modules").join(name);
            dir.join("api").is_dir() || dir.join("impl").is_dir()
        })
        .map(|name| {
            let dir = format!("crates/modules/{name}");
            let side = |s: &str| {
                (
                    ws.root.join(&dir).join(s).is_dir(),
                    ws.member_by_manifest(&format!("{dir}/{s}/Cargo.toml"))
                        .cloned(),
                )
            };
            let (api_dir_exists, api) = side("api");
            let (impl_dir_exists, imp) = side("impl");
            Module {
                name,
                root: ws.root.clone(),
                api_dir_exists,
                impl_dir_exists,
                api,
                imp,
            }
        })
        .collect()
}

/// Run the default checks over every module of the workspace.
#[must_use]
pub fn check(ws: &Workspace) -> Report {
    check_with(ws, &default_checks())
}

/// Run the given checks over every module of the workspace.
#[must_use]
pub fn check_with(ws: &Workspace, checks: &[Box<dyn Check>]) -> Report {
    let modules = discover(ws);
    let findings = modules
        .iter()
        .flat_map(|m| checks.iter().flat_map(|c| c.run(m, ws)))
        .collect();
    Report {
        findings,
        modules_checked: modules.len(),
    }
}

/// Load the workspace, run the checks, print the report and return the exit code.
///
/// # Errors
/// Fails when the workspace cannot be loaded.
pub fn run(manifest_path: Option<&Path>) -> Result<i32> {
    let ws = metadata::load(manifest_path)?;
    let report = check(&ws);
    for line in report.lines() {
        println!("{line}");
    }
    println!("{}", report.summary());
    Ok(i32::from(!report.findings.is_empty()))
}

fn both(m: &Module) -> Option<(&Member, &Member)> {
    Some((m.api.as_ref()?, m.imp.as_ref()?))
}

struct PairCheck;

impl Check for PairCheck {
    fn id(&self) -> &'static str {
        "pair"
    }

    fn description(&self) -> &'static str {
        "api/ and impl/ both exist and are workspace members"
    }

    fn run(&self, m: &Module, _ws: &Workspace) -> Vec<Finding> {
        let mut out = Vec::new();
        for (side, exists, krate) in [
            ("api", m.api_dir_exists, &m.api),
            ("impl", m.impl_dir_exists, &m.imp),
        ] {
            if !exists {
                out.push(Finding::new(
                    self.id(),
                    m,
                    format!(
                        "{side}/ is missing. Every module needs an api/ and an impl/ crate that \
                         are workspace members (ADR-0002); create crates/modules/{}/{side}.",
                        m.name
                    ),
                ));
            } else if krate.is_none() {
                out.push(Finding::new(
                    self.id(),
                    m,
                    format!(
                        "{side}/ exists but is not a workspace member. Add {}/{side} to \
                         [workspace] members in the root Cargo.toml.",
                        m.dir()
                    ),
                ));
            }
        }
        out
    }
}

struct NameCheck;

impl Check for NameCheck {
    fn id(&self) -> &'static str {
        "name"
    }

    fn description(&self) -> &'static str {
        "the module is registered and its crates are named wrapt-<m>-api and wrapt-<m>"
    }

    fn run(&self, m: &Module, _ws: &Workspace) -> Vec<Finding> {
        let mut out = Vec::new();
        if !REGISTERED_MODULES.contains(&m.name.as_str()) {
            out.push(Finding::new(
                self.id(),
                m,
                format!(
                    "{} is not a registered module short name (one of {}). Rename the directory \
                     or register the name in an ADR and in xtask.",
                    m.name,
                    REGISTERED_MODULES.join(", ")
                ),
            ));
        }
        for (side, krate, required) in [
            ("api", &m.api, format!("wrapt-{}-api", m.name)),
            ("impl", &m.imp, format!("wrapt-{}", m.name)),
        ] {
            if let Some(c) = krate
                && c.name != required
            {
                out.push(Finding::new(
                    self.id(),
                    m,
                    format!(
                        "the {side}/ crate is named {} but must be named {required}. Rename the \
                         package in its Cargo.toml.",
                        c.name
                    ),
                ));
            }
        }
        out
    }
}

struct ImplUsesApiCheck;

impl Check for ImplUsesApiCheck {
    fn id(&self) -> &'static str {
        "impl-uses-api"
    }

    fn description(&self) -> &'static str {
        "the impl crate has a normal dependency on its own -api crate"
    }

    fn run(&self, m: &Module, _ws: &Workspace) -> Vec<Finding> {
        let Some((api, imp)) = both(m) else {
            return Vec::new();
        };
        if imp
            .deps
            .iter()
            .any(|d| d.name == api.name && d.kind == DepKind::Normal)
        {
            Vec::new()
        } else {
            vec![Finding::new(
                self.id(),
                m,
                format!(
                    "{} must depend on {} (a normal dependency) so it implements the contract \
                     it publishes. Add it to [dependencies].",
                    imp.name, api.name
                ),
            )]
        }
    }
}

struct WorkspaceLintsCheck;

fn has_workspace_lints(ws: &Workspace, member: &Member) -> Result<bool, String> {
    let path = ws.root.join(&member.manifest);
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", member.manifest))?;
    let table: toml::Table = text
        .parse()
        .map_err(|e| format!("cannot parse {}: {e}", member.manifest))?;
    Ok(table
        .get("lints")
        .and_then(|l| l.get("workspace"))
        .and_then(toml::Value::as_bool)
        == Some(true))
}

impl Check for WorkspaceLintsCheck {
    fn id(&self) -> &'static str {
        "workspace-lints"
    }

    fn description(&self) -> &'static str {
        "both crates set [lints] workspace = true"
    }

    fn run(&self, m: &Module, ws: &Workspace) -> Vec<Finding> {
        let mut out = Vec::new();
        for krate in [&m.api, &m.imp].into_iter().flatten() {
            match has_workspace_lints(ws, krate) {
                Ok(true) => {}
                Ok(false) => out.push(Finding::new(
                    self.id(),
                    m,
                    format!(
                        "{} lacks [lints] workspace = true. Add it to {} so the workspace lints \
                         (ADR-0010) apply.",
                        krate.name, krate.manifest
                    ),
                )),
                Err(msg) => out.push(Finding::new(self.id(), m, msg)),
            }
        }
        out
    }
}

/// Parse a crate root, describing the failure in the finding message.
fn parse_root(ws: &Workspace, member: &Member) -> Result<syn::File, String> {
    let rel = member.lib_root();
    let text =
        fs::read_to_string(ws.root.join(&rel)).map_err(|e| format!("cannot read {rel}: {e}"))?;
    syn::parse_file(&text).map_err(|e| format!("cannot parse {rel}: {e}"))
}

struct ApiDocsCheck;

fn enables_missing_docs(file: &syn::File) -> bool {
    file.attrs.iter().any(|attr| {
        if !matches!(attr.style, syn::AttrStyle::Inner(_)) {
            return false;
        }
        let path = attr.path();
        if !(path.is_ident("warn") || path.is_ident("deny") || path.is_ident("forbid")) {
            return false;
        }
        let mut found = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("missing_docs") {
                found = true;
            }
            if meta.input.peek(syn::Token![=]) {
                let _: syn::Expr = meta.value()?.parse()?;
            }
            Ok(())
        });
        found
    })
}

impl Check for ApiDocsCheck {
    fn id(&self) -> &'static str {
        "api-docs"
    }

    fn description(&self) -> &'static str {
        "the -api crate root has #![warn(missing_docs)] (or deny/forbid)"
    }

    fn run(&self, m: &Module, ws: &Workspace) -> Vec<Finding> {
        let Some(api) = &m.api else {
            return Vec::new();
        };
        match parse_root(ws, api) {
            Ok(file) if enables_missing_docs(&file) => Vec::new(),
            Ok(_) => vec![Finding::new(
                self.id(),
                m,
                format!(
                    "{} must start with #![warn(missing_docs)] (or deny/forbid) in {}. With \
                     [lints] workspace = true Cargo allows no per-crate lint table, so the crate \
                     attribute is the one spelling (ADR-0010).",
                    api.name,
                    api.lib_root()
                ),
            )],
            Err(msg) => vec![Finding::new(self.id(), m, msg)],
        }
    }
}

struct AdapterCheck;

/// The crate root exports `name` as a `pub` item (`kind` selects a const or a fn), directly or
/// through a `pub use`.
fn use_tree_exports(tree: &syn::UseTree, name: &str) -> bool {
    match tree {
        syn::UseTree::Path(p) => use_tree_exports(&p.tree, name),
        syn::UseTree::Name(n) => n.ident == name,
        syn::UseTree::Rename(r) => r.rename == name,
        syn::UseTree::Group(g) => g.items.iter().any(|t| use_tree_exports(t, name)),
        syn::UseTree::Glob(_) => false,
    }
}

fn is_pub(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Public(_))
}

fn is_pub_crate(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Restricted(r)
        if r.in_token.is_none() && r.path.is_ident("crate"))
}

fn exports_const(file: &syn::File, name: &str) -> bool {
    file.items.iter().any(|item| match item {
        syn::Item::Const(c) => is_pub(&c.vis) && c.ident == name,
        syn::Item::Use(u) => is_pub(&u.vis) && use_tree_exports(&u.tree, name),
        _ => false,
    })
}

fn exports_fn(file: &syn::File, name: &str) -> bool {
    file.items.iter().any(|item| match item {
        syn::Item::Fn(f) => is_pub(&f.vis) && f.sig.ident == name,
        syn::Item::Use(u) => is_pub(&u.vis) && use_tree_exports(&u.tree, name),
        _ => false,
    })
}

fn has_pub_crate_register(file: &syn::File) -> bool {
    file.items.iter().any(|item| {
        matches!(item, syn::Item::Fn(f) if is_pub_crate(&f.vis) && f.sig.ident == "register")
    })
}

fn declares_mod(file: &syn::File, name: &str) -> bool {
    file.items
        .iter()
        .any(|item| matches!(item, syn::Item::Mod(m) if m.ident == name && m.content.is_none()))
}

/// The tokens of `register_plugins`' body: the brace group after `fn register_plugins`.
fn register_plugins_body(source: &str) -> Option<proc_macro2::TokenStream> {
    use proc_macro2::{Delimiter, TokenTree};
    let tokens: Vec<TokenTree> = source
        .parse::<proc_macro2::TokenStream>()
        .ok()?
        .into_iter()
        .collect();
    let at = tokens.windows(2).position(
        |w| matches!((&w[0], &w[1]), (TokenTree::Ident(f), TokenTree::Ident(n)) if f == "fn" && n == "register_plugins"),
    )?;
    tokens[at + 2..].iter().find_map(|t| match t {
        TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => Some(g.stream()),
        _ => None,
    })
}

/// Whether the tokens contain `<module> :: register`, at any depth.
fn calls_register(stream: proc_macro2::TokenStream, module: &str) -> bool {
    use proc_macro2::TokenTree;
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let direct = tokens.windows(4).any(|w| {
        matches!(&w[0], TokenTree::Ident(i) if i == module)
            && matches!(&w[1], TokenTree::Punct(p) if p.as_char() == ':')
            && matches!(&w[2], TokenTree::Punct(p) if p.as_char() == ':')
            && matches!(&w[3], TokenTree::Ident(i) if i == "register")
    });
    direct
        || tokens.into_iter().any(|t| match t {
            TokenTree::Group(g) => calls_register(g.stream(), module),
            _ => false,
        })
}

impl Check for AdapterCheck {
    fn id(&self) -> &'static str {
        "adapter"
    }

    fn description(&self) -> &'static str {
        "the impl crate exports SCHEMA and migrator_spec, and the root-owned adapter \
         crates/apps/app/src/modules/<m>.rs is declared in modules/mod.rs and called by the \
         generated plugins_gen.rs"
    }

    fn run(&self, m: &Module, ws: &Workspace) -> Vec<Finding> {
        let mut out = Vec::new();
        let name = &m.name;

        // (a) the registration items at the impl crate root.
        if let Some(imp) = &m.imp {
            match parse_root(ws, imp) {
                Ok(file) => {
                    let mut missing = Vec::new();
                    if !exports_const(&file, "SCHEMA") {
                        missing.push("`pub const SCHEMA`");
                    }
                    if !exports_fn(&file, "migrator_spec") {
                        missing.push("`pub fn migrator_spec`");
                    }
                    if !missing.is_empty() {
                        out.push(Finding::new(
                            self.id(),
                            m,
                            format!(
                                "{} must export {} at the crate root in {}; the adapter \
                                 feeds them to the composition root (ADR-0002 enforcement 2, \
                                 docs/module-author-guide.md §1). A module crate has no \
                                 `register` function and never depends on wrapt-app.",
                                imp.name,
                                missing.join(" and "),
                                imp.lib_root()
                            ),
                        ));
                    }
                }
                Err(msg) => out.push(Finding::new(self.id(), m, msg)),
            }
        }

        // (b) the adapter file.
        let adapter = format!("crates/apps/app/src/modules/{name}.rs");
        match fs::read_to_string(ws.root.join(&adapter)) {
            Ok(text) => match syn::parse_file(&text) {
                Ok(file) if has_pub_crate_register(&file) => {}
                Ok(_) => out.push(Finding::new(
                    self.id(),
                    m,
                    format!(
                        "{adapter} must define `pub(crate) fn register(app: &mut AppBuilder, late: &Lates)` \
                         at the top level; it feeds the module's registration items to \
                         AppBuilder (docs/module-author-guide.md §1)."
                    ),
                )),
                Err(e) => out.push(Finding::new(
                    self.id(),
                    m,
                    format!("cannot parse {adapter}: {e}"),
                )),
            },
            Err(e) => out.push(Finding::new(
                self.id(),
                m,
                format!(
                    "{adapter} cannot be read ({e}). Add the module's adapter there with \
                     `pub(crate) fn register(app: &mut AppBuilder, late: &Lates)` (ADR-0002 enforcement 2, \
                     docs/module-author-guide.md §1)."
                ),
            )),
        }

        // (c) mod.rs declares the module; the generated plugins_gen.rs calls it.
        let mod_rs = "crates/apps/app/src/modules/mod.rs";
        match fs::read_to_string(ws.root.join(mod_rs)) {
            Ok(text) => match syn::parse_file(&text) {
                Ok(file) => {
                    if !declares_mod(&file, name) {
                        out.push(Finding::new(
                            self.id(),
                            m,
                            format!(
                                "{mod_rs} must declare `mod {name};` next to the other adapters."
                            ),
                        ));
                    }
                }
                Err(e) => out.push(Finding::new(
                    self.id(),
                    m,
                    format!("cannot parse {mod_rs}: {e}"),
                )),
            },
            Err(e) => out.push(Finding::new(
                self.id(),
                m,
                format!("{mod_rs} cannot be read ({e}). It must declare `mod {name};`."),
            )),
        }
        let generated = "crates/apps/app/src/plugins_gen.rs";
        match fs::read_to_string(ws.root.join(generated)) {
            Ok(text) => {
                let calls = register_plugins_body(&text).is_some_and(|b| calls_register(b, name));
                if !calls {
                    out.push(Finding::new(
                        self.id(),
                        m,
                        format!(
                            "the body of `register_plugins` in {generated} must call \
                             `{name}::register`; the file is generated from plugins.lock and \
                             crates/apps/app/wiring.toml (`cargo xtask plugin-wiring`)."
                        ),
                    ));
                }
            }
            Err(e) => out.push(Finding::new(
                self.id(),
                m,
                format!(
                    "{generated} cannot be read ({e}). Run `cargo xtask plugin-wiring` \
                     (ADR-0115)."
                ),
            )),
        }
        out
    }
}

struct AuthzMatrixCheck;

/// The file has at least one line that is neither blank nor a `#` comment.
fn has_content_line(text: &str) -> bool {
    text.lines().any(|l| {
        let t = l.trim();
        !t.is_empty() && !t.starts_with('#')
    })
}

impl Check for AuthzMatrixCheck {
    fn id(&self) -> &'static str {
        "authz-matrix"
    }

    fn description(&self) -> &'static str {
        "the impl crate root has a non-empty authz_matrix.yaml"
    }

    fn run(&self, m: &Module, ws: &Workspace) -> Vec<Finding> {
        if !m.impl_dir_exists {
            return Vec::new();
        }
        let rel = format!("{}/impl/authz_matrix.yaml", m.dir());
        let problem = match fs::read_to_string(ws.root.join(&rel)) {
            Ok(text) if has_content_line(&text) => return Vec::new(),
            Ok(_) => "is empty (blank or comments only)".to_string(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "is missing".to_string(),
            Err(e) => format!("cannot be read: {e}"),
        };
        vec![Finding::new(
            self.id(),
            m,
            format!(
                "{rel} {problem}. Add the module's authorization matrix (ADR-0009, ADR-0010,                  docs/module-author-guide.md §12): one row per situation with the expected                  outcome per action."
            ),
        )]
    }
}
