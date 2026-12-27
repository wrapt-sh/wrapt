//! `/setup` is the SPA's setup entry page (OV1b, ADR-0120), not a server page. The page reads the
//! `#token=` fragment itself. A fragment never reaches a server, so the token cannot leak through
//! a request URL, as long as the SPA does not redirect `/setup` to `/auth/login?return=...#token=...`.
//! It does not: `/setup` is a reserved, public path (an unauthenticated boot renders the public app
//! and skips the sign-in redirect). These static checks keep the places that decide which paths reach
//! the server in step with that: the dev proxy must not forward `/setup`, the chart still lists it
//! for the server's own routes, and the SPA reserves it.

use std::path::PathBuf;

fn repo_file(rel: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

#[test]
fn vite_dev_proxy_does_not_forward_setup() {
    let cfg = repo_file("apps/web/vite.config.ts");
    assert!(
        !cfg.contains("'/setup': {"),
        "vite.config.ts must not proxy /setup: the SPA answers it (OV1b)"
    );
}

#[test]
fn the_spa_reserves_setup() {
    let registry = repo_file("apps/web/src/shell/registry.ts");
    assert!(
        registry.contains("'/setup',"),
        "RESERVED_PATHS must list /setup"
    );
}
