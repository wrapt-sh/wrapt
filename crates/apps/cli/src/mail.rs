//! `wrapt mail ...`: the Outreach tools over MCP (ADR-0110 section 4). `draft` files an email
//! draft for the person you answer to to review; nothing is sent. `drafts` lists the drafts you
//! filed.

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};

use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::{self, optional};
use crate::output::Shape;

/// Mail drafts. A draft is filed as a proposal in Review; a person approves it and it goes out
/// from their own Gmail. Nothing here sends.
#[derive(Debug, Subcommand)]
pub enum Mail {
    /// Write an email draft for review (tool `outreach.draft`; filed for review, nothing is sent).
    Draft(DraftArgs),
    /// List the drafts you filed (tool `outreach.drafts`).
    Drafts(DraftsArgs),
}

/// Where a draft is.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Status {
    /// Stored, the proposal is not filed yet.
    #[value(name = "pending_submit")]
    PendingSubmit,
    /// Waiting for review.
    Proposed,
    /// Approved and sent.
    Sent,
    /// Rejected in review.
    Rejected,
    /// Never filed, or aged out.
    Expired,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::PendingSubmit => "pending_submit",
            Self::Proposed => "proposed",
            Self::Sent => "sent",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
        }
    }
}

/// What a mail was written from, `kind:ref`.
const SOURCE_KINDS: [&str; 6] = [
    "crm_person",
    "crm_company",
    "campaign_partner",
    "proposal",
    "meeting",
    "loop_run",
];

fn source(raw: &str) -> Result<(String, String), String> {
    let (kind, reference) = raw
        .split_once(':')
        .ok_or_else(|| "a source is `kind:ref`, for example meeting:M-12".to_owned())?;
    if !SOURCE_KINDS.contains(&kind) {
        return Err(format!("the kind is one of {}", SOURCE_KINDS.join(", ")));
    }
    if reference.is_empty() {
        return Err("the source reference is empty".to_owned());
    }
    Ok((kind.to_owned(), reference.to_owned()))
}

fn uuid(raw: &str) -> Result<String, String> {
    raw.parse::<uuid::Uuid>()
        .map(|u| u.to_string())
        .map_err(|_| "expected a UUID".to_owned())
}

/// Options of `mail draft`.
#[derive(Debug, Args)]
pub struct DraftArgs {
    /// A recipient; repeat or separate with commas (1 to 20 with --cc).
    #[arg(long, value_name = "ADDRESS", value_delimiter = ',', required = true)]
    pub to: Vec<String>,
    /// A copy recipient; repeat or separate with commas.
    #[arg(long, value_name = "ADDRESS", value_delimiter = ',')]
    pub cc: Vec<String>,
    /// The subject (1 to 200 characters).
    #[arg(long, value_name = "TEXT")]
    pub subject: String,
    /// The Markdown body: a file, or `-` for standard input.
    #[arg(long, value_name = "FILE")]
    pub body_file: String,
    /// What the mail was written from: crm_person, crm_company, campaign_partner, proposal,
    /// meeting or loop_run, as `kind:ref` (for example `meeting:M-12`).
    #[arg(long, value_name = "KIND:REF", value_parser = source)]
    pub source: Option<(String, String)>,
    /// A CRM key the mail concerns (P-12 or C-4); repeat for more.
    #[arg(long = "subject-ref", value_name = "KEY")]
    pub subject_refs: Vec<String>,
    /// The person the draft is for; defaults to the person you answer to, and no one else is
    /// allowed.
    #[arg(long, value_name = "USER-UUID", value_parser = uuid)]
    pub on_behalf_of: Option<String>,
    /// A key to reuse only when retrying this exact draft (otherwise a fresh UUIDv7).
    #[arg(long, value_name = "K")]
    pub idempotency_key: Option<String>,
    /// Why you wrote this mail; the reviewer sees it with the proposal.
    #[arg(long, value_name = "R")]
    pub reason: Option<String>,
}

/// Options of `mail drafts`.
#[derive(Debug, Args)]
pub struct DraftsArgs {
    /// Only drafts in this status.
    #[arg(long, value_enum)]
    pub status: Option<Status>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same options.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

const FILED: Shape = Shape::Fields(&[
    ("draft", "draft"),
    ("proposal", "proposal"),
    ("status", "status"),
]);
const DRAFTS: Shape = Shape::Columns(&[
    ("KEY", "draft"),
    ("STATUS", "status"),
    ("SUBJECT", "subject"),
    ("PROPOSAL", "proposal"),
    ("CREATED", "created_at"),
]);

/// The tool, its arguments and the shape of its answer for `command`.
///
/// # Errors
/// [`CliError`] when the body file cannot be read.
pub fn plan(
    command: &Mail,
    input: &mut (dyn std::io::Read + Send),
) -> Result<(&'static str, Value, Shape), CliError> {
    let mut args = Map::new();
    match command {
        Mail::Draft(a) => {
            args.insert("to".to_owned(), json!(a.to));
            if !a.cc.is_empty() {
                args.insert("cc".to_owned(), json!(a.cc));
            }
            args.insert("subject".to_owned(), Value::from(a.subject.as_str()));
            args.insert(
                "body_md".to_owned(),
                Value::from(mcp::source(&a.body_file, input)?),
            );
            if let Some((kind, reference)) = &a.source {
                args.insert(
                    "source_ref".to_owned(),
                    json!({"kind": kind, "ref": reference}),
                );
            }
            if !a.subject_refs.is_empty() {
                args.insert("subject_refs".to_owned(), json!(a.subject_refs));
            }
            optional(&mut args, "on_behalf_of", a.on_behalf_of.as_deref());
            optional(&mut args, "idempotency_key", a.idempotency_key.as_deref());
            optional(&mut args, "reason", a.reason.as_deref());
            args.entry("idempotency_key")
                .or_insert_with(|| Value::from(uuid::Uuid::now_v7().to_string()));
            Ok(("outreach.draft", Value::Object(args), FILED))
        }
        Mail::Drafts(a) => {
            optional(&mut args, "status", a.status.map(Status::as_str));
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            Ok(("outreach.drafts", Value::Object(args), DRAFTS))
        }
    }
}

pub(crate) async fn run(
    command: &Mail,
    client: &Client,
    input: &mut (dyn std::io::Read + Send),
) -> Result<(Shape, Value), CliError> {
    let (tool, args, shape) = plan(command, input)?;
    Ok((shape, client.tool(tool, args).await?))
}
