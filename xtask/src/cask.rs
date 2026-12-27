//! `cargo xtask cask` (OV3 D7, G5a): renders the Homebrew cask of the desktop app.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

/// The release base URL when `--base-url` is not given (the repository `docs/releasing.md` and
/// `packaging/install/install.sh` use). `{version}` is replaced by the version.
pub const DEFAULT_BASE_URL: &str = "https://github.com/wrapt-sh/wrapt/releases/download/v{version}";

/// The Apple silicon disk image of a release.
#[must_use]
pub fn arm_dmg(version: &str) -> String {
    format!("wrapt-desktop-{version}-aarch64-apple-darwin.dmg")
}

/// The Intel disk image of a release.
#[must_use]
pub fn intel_dmg(version: &str) -> String {
    format!("wrapt-desktop-{version}-x86_64-apple-darwin.dmg")
}

/// Renders the cask from its template.
///
/// # Errors
/// A version that is not SemVer, a missing or malformed SHA-256 of either disk image.
pub fn render(template: &str, version: &str, sums: &str, base_url: &str) -> Result<String> {
    crate::dist::check_version(version)?;
    let arm = arm_dmg(version);
    let intel = intel_dmg(version);
    let base = base_url.replace("{version}", version);
    let base = base.trim_end_matches('/');
    let mut out = template.replace("@VERSION@", version);
    for (name, sha_token, url_token) in [
        (&arm, "@ARM_SHA256@", "@ARM_URL@"),
        (&intel, "@INTEL_SHA256@", "@INTEL_URL@"),
    ] {
        let sha = sha_of(sums, name)?;
        out = out
            .replace(sha_token, &sha)
            .replace(url_token, &format!("{base}/{name}"));
    }
    if let Some(left) = ["@VERSION@", "@ARM_", "@INTEL_"]
        .iter()
        .find(|t| out.contains(**t))
    {
        bail!("the cask template still holds the placeholder {left}");
    }
    Ok(out)
}

/// The SHA-256 of `name` in a `SHA256SUMS` text (`<hex>  <name>` or `<hex> *<name>`).
fn sha_of(sums: &str, name: &str) -> Result<String> {
    let line = sums.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        (file.trim_start().trim_start_matches('*') == name).then_some(hash)
    });
    let Some(hash) = line else {
        bail!("SHA256SUMS has no SHA-256 for {name}; the cask needs one per disk image");
    };
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("the SHA-256 of {name} in SHA256SUMS is not 64 hexadecimal digits: `{hash}`");
    }
    Ok(hash.to_ascii_lowercase())
}

/// CLI entry: renders `packaging/homebrew/wrapt.rb.in` of `root` into `out`.
///
/// # Errors
/// As [`render`], or an unreadable input.
pub fn run(
    root: &Path,
    version: &str,
    sums: &Path,
    out: &Path,
    base_url: Option<&str>,
) -> Result<i32> {
    let template = root.join("packaging/homebrew/wrapt.rb.in");
    let template =
        fs::read_to_string(&template).with_context(|| format!("read {}", template.display()))?;
    let sums = fs::read_to_string(sums).with_context(|| format!("read {}", sums.display()))?;
    let text = render(
        &template,
        version,
        &sums,
        base_url.unwrap_or(DEFAULT_BASE_URL),
    )?;
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(out, text).with_context(|| format!("write {}", out.display()))?;
    println!("{}", out.display());
    Ok(0)
}
