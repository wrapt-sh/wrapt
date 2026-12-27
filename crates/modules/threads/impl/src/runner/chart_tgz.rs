//! The Kubernetes runner chart as a file Wrapt serves (OV4d):
//! `GET /runner/chart.tgz`. The chart's files are embedded; a small ustar writer and `flate2` make
//! a gzip tar of them, once, with fixed times, owners and modes and a fixed order, so every call
//! (and every instance of one build) answers the same bytes. Nothing in it is a secret.

use std::io::Write;
use std::sync::OnceLock;

use flate2::{Compression, GzBuilder};

/// The rules of the chart's namespaced Role, one line per resource (a tab-separated list; see the
/// file's own header). The chart's test compares it with the rendered Role, and the runner
/// agent's tests compare it with the calls the Kubernetes provider's client makes.
pub const ROLE_RULES: &str = include_str!("../../assets/runner/chart-role-rules.tsv");

/// The directory the archive's files sit in, as Helm expects: the chart's name.
const ROOT: &str = "wrapt-runner";

/// The placeholder of Wrapt's version in `Chart.yaml`.
const VERSION_MARK: &str = "@VERSION@";

/// The chart's files: the path inside the chart, and the text.
const FILES: &[(&str, &str)] = &[
    (
        "Chart.yaml",
        include_str!("../../assets/runner/chart/Chart.yaml"),
    ),
    (
        "values.yaml",
        include_str!("../../assets/runner/chart/values.yaml"),
    ),
    (
        "templates/deployment.yaml",
        include_str!("../../assets/runner/chart/templates/deployment.yaml"),
    ),
    (
        "templates/link-service.yaml",
        include_str!("../../assets/runner/chart/templates/link-service.yaml"),
    ),
    (
        "templates/networkpolicy.yaml",
        include_str!("../../assets/runner/chart/templates/networkpolicy.yaml"),
    ),
    (
        "templates/pvc.yaml",
        include_str!("../../assets/runner/chart/templates/pvc.yaml"),
    ),
    (
        "templates/rbac.yaml",
        include_str!("../../assets/runner/chart/templates/rbac.yaml"),
    ),
    (
        "templates/secret.yaml",
        include_str!("../../assets/runner/chart/templates/secret.yaml"),
    ),
    (
        "templates/service.yaml",
        include_str!("../../assets/runner/chart/templates/service.yaml"),
    ),
    (
        "templates/serviceaccount.yaml",
        include_str!("../../assets/runner/chart/templates/serviceaccount.yaml"),
    ),
];

/// The chart as a gzip tar, built on first use and kept.
#[must_use]
pub fn chart_tgz() -> &'static [u8] {
    static CHART: OnceLock<Vec<u8>> = OnceLock::new();
    CHART.get_or_init(|| build(env!("CARGO_PKG_VERSION")))
}

/// Builds the archive for `version` (`version` and `appVersion` of `Chart.yaml`).
#[must_use]
pub fn build(version: &str) -> Vec<u8> {
    let mut files: Vec<(String, String)> = FILES
        .iter()
        .map(|(path, text)| {
            let text = if *path == "Chart.yaml" {
                text.replace(VERSION_MARK, version)
            } else {
                (*text).to_owned()
            };
            (format!("{ROOT}/{path}"), text)
        })
        .collect();
    files.sort();
    let mut tar = Vec::new();
    for (name, text) in &files {
        tar.extend_from_slice(&header(name, text.len()));
        tar.extend_from_slice(text.as_bytes());
        tar.resize(tar.len().div_ceil(512) * 512, 0);
    }
    // The end of the archive: two empty blocks.
    tar.extend_from_slice(&[0; 1024]);
    let mut gz = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    // Writing into a Vec cannot fail.
    let _ = gz.write_all(&tar);
    gz.finish().unwrap_or_default()
}

/// One ustar header: a regular file `0644`, owner 0, time 0.
fn header(name: &str, size: usize) -> [u8; 512] {
    assert!(name.len() <= 100, "a ustar name has 100 bytes: {name}");
    let mut h = [0_u8; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    put_octal(&mut h[100..108], 0o644, 7);
    put_octal(&mut h[108..116], 0, 7);
    put_octal(&mut h[116..124], 0, 7);
    put_octal(&mut h[124..136], size as u64, 11);
    put_octal(&mut h[136..148], 0, 11);
    h[148..156].fill(b' ');
    h[156] = b'0';
    h[257..262].copy_from_slice(b"ustar");
    h[263..265].copy_from_slice(b"00");
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    put_octal(&mut h[148..154], u64::from(sum), 6);
    h[154] = 0;
    h[155] = b' ';
    h
}

/// `value` as `digits` octal digits, zero-padded, in the start of `field` (the rest stays as is).
fn put_octal(field: &mut [u8], value: u64, digits: usize) {
    let text = format!("{value:0digits$o}");
    field[..digits].copy_from_slice(text.as_bytes());
}
