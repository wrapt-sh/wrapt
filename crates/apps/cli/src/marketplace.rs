//! `wrapt marketplace add|list|refresh|remove`: plugin marketplaces over REST (ADR-0115 section 5).
//! Adding is two steps: the preview shows who signs the index, and only the fingerprints you
//! pass with `--approve-key` (or `--accept-unsigned` for an index with no keys) are approved.

use clap::{Args, Subcommand};
use reqwest::Method;
use serde_json::{Value, json};

use crate::exit::CliError;
use crate::http::Client;
use crate::output::Shape;

/// Marketplaces of plugins (administrators only, except `list`).
#[derive(Debug, Subcommand)]
pub enum Marketplace {
    /// Read a marketplace and add it once its signing keys are approved.
    Add(AddArgs),
    /// List the marketplaces.
    List,
    /// Read a marketplace again; approve a changed key set with `--approve-key`.
    Refresh(RefreshArgs),
    /// Remove a marketplace nothing is installed from.
    Remove(IdArgs),
}

/// Options of `marketplace add`.
#[derive(Debug, Args)]
pub struct AddArgs {
    /// The git URL of the marketplace.
    pub url: String,
    /// A branch or tag; the default branch when absent.
    #[arg(long = "ref", value_name = "REF")]
    pub ref_name: Option<String>,
    /// The directory of the index in the repository.
    #[arg(long, value_name = "DIR")]
    pub subdir: Option<String>,
    /// A signing key fingerprint (`SHA256:...`) you reviewed in the preview; repeat for each.
    #[arg(long = "approve-key", value_name = "FINGERPRINT")]
    pub approve_key: Vec<String>,
    /// Accept an index that lists no signing keys (versions are pinned by commit and hash).
    #[arg(long)]
    pub accept_unsigned: bool,
}

/// Options of `marketplace refresh`.
#[derive(Debug, Args)]
pub struct RefreshArgs {
    /// The marketplace id.
    pub id: String,
    /// A fingerprint of the new key set, after you reviewed it; repeat for each.
    #[arg(long = "approve-key", value_name = "FINGERPRINT")]
    pub approve_key: Vec<String>,
}

/// A marketplace id.
#[derive(Debug, Args)]
pub struct IdArgs {
    /// The marketplace id.
    pub id: String,
}

const LIST: Shape = Shape::Columns(&[
    ("ID", "id"),
    ("NAME", "name"),
    ("TRUST", "trust"),
    ("PLUGINS", "plugin_count"),
    ("LAST CHECK", "last_check.at"),
    ("PROBLEM", "last_check.problem.code"),
    ("UNAVAILABLE", "unavailable"),
    ("URL", "url"),
]);
const ONE: Shape = Shape::Fields(&[
    ("id", "id"),
    ("name", "name"),
    ("trust", "trust"),
    ("signed", "signed"),
    ("plugins", "plugin_count"),
    ("number", "serial"),
    ("last check", "last_check.at"),
    ("problem", "last_check.problem.message"),
    ("unavailable", "unavailable"),
    ("url", "url"),
]);

fn post_headers() -> Result<Vec<(String, String)>, CliError> {
    Ok(vec![("Idempotency-Key".into(), crate::idempotency_key()?)])
}

fn fingerprints(preview: &Value) -> Vec<String> {
    preview["keys"]
        .as_array()
        .map(|keys| {
            keys.iter()
                .filter_map(|k| k["fingerprint"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The refusal that shows the preview and says which flags approve it.
fn approval_needed(url: &str, preview: Value, missing: bool) -> CliError {
    let keys = fingerprints(&preview);
    let flags = if keys.is_empty() {
        "--accept-unsigned".to_owned()
    } else {
        keys.iter()
            .map(|k| format!("--approve-key {k}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let message = if missing {
        "the marketplace is not added until you approve its signing keys"
    } else {
        "the approved keys do not match the keys the index lists"
    };
    let mut error = CliError::with_exit(
        6,
        "conflict",
        message,
        Some(&format!(
            "Review the preview, then run: wrapt marketplace add {url} {flags}"
        )),
    );
    error.body["module_code"] = Value::from("approval_required");
    error.body["preview"] = preview;
    error
}

async fn add(args: &AddArgs, client: &Client) -> Result<Value, CliError> {
    let mut source = json!({"url": args.url});
    if let Some(r) = &args.ref_name {
        source["ref_name"] = Value::from(r.as_str());
    }
    if let Some(s) = &args.subdir {
        source["subdir"] = Value::from(s.as_str());
    }
    let preview = client
        .api(
            &Method::POST,
            "/api/v1/marketplaces:preview",
            &[],
            Some(&source),
        )
        .await?;
    let keys = fingerprints(&preview);
    let approved = if keys.is_empty() {
        args.accept_unsigned
    } else {
        keys.iter().all(|k| args.approve_key.contains(k))
    };
    if !approved {
        let nothing = args.approve_key.is_empty() && !args.accept_unsigned;
        return Err(approval_needed(&args.url, preview, nothing));
    }
    let mut body = source;
    body["approved_fingerprints"] = json!(args.approve_key);
    body["accept_unsigned"] = Value::from(args.accept_unsigned);
    client
        .api(
            &Method::POST,
            "/api/v1/marketplaces",
            &post_headers()?,
            Some(&body),
        )
        .await
}

pub(crate) async fn run(
    command: &Marketplace,
    client: &Client,
) -> Result<(Shape, Value), CliError> {
    match command {
        Marketplace::Add(args) => Ok((ONE, add(args, client).await?)),
        Marketplace::List => Ok((
            LIST,
            client
                .api(&Method::GET, "/api/v1/marketplaces", &[], None)
                .await?,
        )),
        Marketplace::Refresh(args) => {
            let body = json!({"approved_fingerprints": args.approve_key});
            let path = format!("/api/v1/marketplaces/{}:refresh", args.id);
            let value = client
                .api(&Method::POST, &path, &post_headers()?, Some(&body))
                .await
                .map_err(|mut e| {
                    if e.body["module_code"] == "marketplace_keys_changed" {
                        e.body["hint"] = Value::from(format!(
                            "Review the new keys, then run: wrapt marketplace refresh {} --approve-key <fingerprint>",
                            args.id
                        ));
                    }
                    e
                })?;
            Ok((ONE, value))
        }
        Marketplace::Remove(args) => {
            let path = format!("/api/v1/marketplaces/{}:remove", args.id);
            client
                .api(&Method::POST, &path, &post_headers()?, None)
                .await?;
            Ok((Shape::Plain, json!({"id": args.id, "removed": true})))
        }
    }
}
