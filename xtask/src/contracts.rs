//! The arch rule `contract`: every public trait of an `-api` crate has the attribute
//! `#[wrapt_core::contract]`, which tests that what the trait takes and gives can be sent to
//! another program, or says why it cannot (`in_process = "…"`). Without this rule a new trait
//! would have no such test, and nobody would notice until its module becomes a program.

use std::path::Path;

use syn::{Item, ItemTrait, Visibility};

use crate::metadata::Workspace;

/// The violations in the crates at `api_dirs` (relative to the workspace root).
pub(crate) fn check(ws: &Workspace, api_dirs: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut files = Vec::new();
    for dir in api_dirs {
        let src = ws.root.join(dir).join("src");
        crate::arch_check::production_sources(&ws.root, &src, &mut files);
    }
    for rel in files {
        for name in unmarked(&ws.root.join(&rel)) {
            out.push(format!(
                "error: {rel}: trait {name} (arch rule contract). Put #[wrapt_core::contract] \
                 above it. If it cannot be called from another program, say why: \
                 #[wrapt_core::contract(in_process = \"…\")]."
            ));
        }
    }
    out
}

/// The public traits in `file` without the attribute. A file that is not Rust has none: the
/// compiler reports it.
fn unmarked(file: &Path) -> Vec<String> {
    let Some(file) = std::fs::read_to_string(file)
        .ok()
        .and_then(|text| syn::parse_file(&text).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(&file.items, &mut out);
    out
}

fn walk(items: &[Item], out: &mut Vec<String>) {
    for item in items {
        match item {
            Item::Trait(item) if matches!(item.vis, Visibility::Public(_)) && !is_marked(item) => {
                out.push(item.ident.to_string());
            }
            Item::Mod(module) => {
                if let Some((_, items)) = &module.content {
                    walk(items, out);
                }
            }
            _ => {}
        }
    }
}

fn is_marked(item: &ItemTrait) -> bool {
    item.attrs.iter().any(|attr| {
        let path: Vec<_> = attr.path().segments.iter().map(|s| &s.ident).collect();
        matches!(path.as_slice(), [krate, name] if *krate == "wrapt_core" && *name == "contract")
    })
}
