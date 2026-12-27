//! `wrapt seed apply`: apply a seed pack (ADR-0121 D3) through `POST /api/v1/admin/seed-packs:apply`.
//!
//! A pack is the built-in `demo` or a directory holding only the files the server accepts. The
//! directory is read and checked here (names, symlinks, size, UTF-8) before any request.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::cli::{Seed, SeedApplyArgs};
use crate::exit::CliError;
use crate::http::Client;

/// The files a pack may hold, as the server accepts them.
const ALLOWED: [&str; 6] = [
    "pack.yaml",
    "analytics/metrics.yaml",
    "product/insights.yaml",
    "product/dashboards.yaml",
    "crm/pipelines.yaml",
    "crm/fields.yaml",
];
/// The size limit of one file (the server's limit).
const MAX_FILE_BYTES: u64 = 256 * 1024;

pub(crate) async fn run(command: &Seed, client: &Client) -> Result<Value, CliError> {
    match command {
        Seed::Apply(args) => apply(args, client).await,
    }
}

async fn apply(args: &SeedApplyArgs, client: &Client) -> Result<Value, CliError> {
    let mut body = if args.pack == "demo" {
        json!({"builtin": "demo"})
    } else {
        json!({"files": read_pack(Path::new(&args.pack))?})
    };
    if let Some(project) = &args.project {
        body["project"] = json!(project);
    }
    let headers = vec![("Idempotency-Key".into(), super::idempotency_key()?)];
    client
        .api(
            &reqwest::Method::POST,
            "/api/v1/admin/seed-packs:apply",
            &headers,
            Some(&body),
        )
        .await
        .map_err(|mut e| {
            if e.body["code"] == "forbidden" || e.exit == 5 {
                e.body["hint"] = json!(
                    "A PAT with the `harness:admin` scope is needed for this command, plus the write scope of each module the pack fills (`web:write` for metrics, `product:write` for insights and dashboards and `crm:admin` for pipelines and fields; the demo pack needs the first two)."
                );
            }
            e
        })
}

/// Reads the allowed files of a pack directory; refuses a symlink, a missing `pack.yaml`, a file
/// over the size limit and text that is not UTF-8.
fn read_pack(dir: &Path) -> Result<BTreeMap<String, String>, CliError> {
    if !dir.is_dir() {
        return Err(CliError::usage(format!(
            "{} is not a directory; name the built-in pack `demo` or a pack directory",
            dir.display()
        )));
    }
    let mut files = BTreeMap::new();
    for name in ALLOWED {
        let mut path = dir.to_path_buf();
        for part in name.split('/') {
            path.push(part);
            // A missing file is fine here; pack.yaml is checked below.
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                break;
            };
            if meta.file_type().is_symlink() {
                return Err(CliError::usage(format!(
                    "{} is a symlink; a pack holds only plain files and directories",
                    path.display()
                )));
            }
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(CliError::usage(format!(
                "{name} is over the limit of {MAX_FILE_BYTES} bytes"
            )));
        }
        let bytes = std::fs::read(&path)
            .map_err(|e| CliError::usage(format!("cannot read {}: {e}", path.display())))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| CliError::usage(format!("{name} is not UTF-8 text")))?;
        files.insert(name.to_owned(), text);
    }
    if !files.contains_key("pack.yaml") {
        return Err(CliError::usage(format!(
            "{} has no pack.yaml",
            dir.display()
        )));
    }
    Ok(files)
}
