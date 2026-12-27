//! Named Campaigns commands over MCP (CM5): every read and write tool of the module.

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};

use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::{self, WriteOptions, optional};
use crate::output::Shape;

/// Campaign reads and writes. Agent writes within your grant are direct; commitments (goal,
/// budget, dates, owner, launch, stop, spend) are filed as proposals for a person to approve.
#[derive(Debug, Subcommand)]
pub enum Campaigns {
    /// List campaigns you can read (tool `campaigns.list`).
    List(ListArgs),
    /// Read a campaign (tool `campaigns.get`).
    Get(KeyArgs),
    /// Read a campaign's measured performance (tool `campaigns.performance`).
    Performance(KeyArgs),
    /// Read the leads linked to a campaign (tool `campaigns.leads`).
    Leads(LeadsArgs),
    /// Read a campaign's spend entries (tool `campaigns.spend`).
    Spend(SpendArgs),
    /// Create a draft campaign, or file a whole plan for review (tool `campaigns.create`).
    Create(CreateArgs),
    /// Change a campaign at a version (tool `campaigns.update`).
    Update(UpdateArgs),
    /// Ask to launch a planned campaign (tool `campaigns.launch`; filed for review).
    Launch(VersionArgs),
    /// Ask to stop a campaign (tool `campaigns.stop`; filed for review).
    Stop(StopArgs),
    /// List a campaign's partners (tool `campaigns.partners`).
    Partners(PartnersArgs),
    /// Add a partner, or change one at a version (tool `campaigns.upsert_partner`).
    #[command(name = "upsert-partner")]
    UpsertPartner(UpsertPartnerArgs),
    /// Log a partner's feedback, or route it to a task or the product (tool `campaigns.log_feedback`).
    #[command(name = "log-feedback")]
    LogFeedback(LogFeedbackArgs),
    /// Link the CRM people of an attendee CSV to a campaign (tool `campaigns.import_attendees`; at most 20 rows for agents, needs dc:crm.pii).
    #[command(name = "import-attendees")]
    ImportAttendees(ImportAttendeesArgs),
    /// Ask for a partner's access grant to be recorded (tool `campaigns.propose_access`; filed for review).
    #[command(name = "propose-access")]
    ProposeAccess(ProposeAccessArgs),
    /// Add tasks to a campaign (tool `campaigns.add_task`).
    #[command(name = "add-task")]
    AddTask(AddTaskArgs),
    /// Create tracked links for a campaign (tool `campaigns.create_link`).
    #[command(name = "create-link")]
    CreateLink(CreateLinkArgs),
    /// Record the readout text of a window (tool `campaigns.record_readout`).
    #[command(name = "record-readout")]
    RecordReadout(ReadoutArgs),
    /// Record a manual spend entry (tool `campaigns.record_spend`; filed for review).
    #[command(name = "record-spend")]
    RecordSpend(SpendWriteArgs),
    /// Link a lead to a campaign, with evidence (tool `campaigns.link_lead`).
    #[command(name = "link-lead")]
    LinkLead(LinkLeadArgs),
    /// Retract a lead link (tool `campaigns.unlink_lead`).
    #[command(name = "unlink-lead")]
    UnlinkLead(UnlinkLeadArgs),
}

/// A campaign key.
#[derive(Debug, Args)]
pub struct KeyArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
}

/// The campaign statuses.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Status {
    /// Draft.
    Draft,
    /// Planned.
    Planned,
    /// Live.
    Live,
    /// Paused.
    Paused,
    /// Stopped.
    Stopped,
    /// Completed.
    Completed,
    /// Measuring.
    Measuring,
    /// Closed.
    Closed,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Planned => "planned",
            Self::Live => "live",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Completed => "completed",
            Self::Measuring => "measuring",
            Self::Closed => "closed",
        }
    }
}

/// Options of `campaigns list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Only these statuses; repeat or separate with commas.
    #[arg(long, value_enum, value_delimiter = ',')]
    pub status: Vec<Status>,
    /// Only campaigns you own.
    #[arg(long)]
    pub mine: bool,
    /// Words to find in names.
    #[arg(long, value_name = "TEXT")]
    pub q: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same options.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `campaigns leads`.
#[derive(Debug, Args)]
pub struct LeadsArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The attribution basis.
    #[arg(long, value_name = "BASIS")]
    pub basis: Option<String>,
    /// The lead model.
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// Include retracted links.
    #[arg(long)]
    pub include_retracted: bool,
    /// Page size.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `campaigns spend`.
#[derive(Debug, Args)]
pub struct SpendArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// Page size.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `campaigns create`.
#[derive(Debug, Args)]
pub struct CreateArgs {
    /// The campaign name; omit it only with --plan-file.
    #[arg(value_name = "NAME", required_unless_present = "plan_file")]
    pub name: Option<String>,
    /// The campaign type.
    #[arg(long = "type", value_name = "T")]
    pub campaign_type: Option<String>,
    /// First day, as YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub start: Option<String>,
    /// Last day, as YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub end: Option<String>,
    /// Who the campaign is for.
    #[arg(long, value_name = "T")]
    pub audience: Option<String>,
    /// A channel; repeat for several.
    #[arg(long = "channel", value_name = "C")]
    pub channels: Vec<String>,
    /// org or restricted.
    #[arg(long, value_parser = ["org", "restricted"])]
    pub visibility: Option<String>,
    /// A campaign template id.
    #[arg(long, value_name = "UUID")]
    pub template_id: Option<String>,
    /// The owner's user UUID.
    #[arg(long, value_name = "USER-ID")]
    pub owner: Option<String>,
    /// A JSON file (or `-`) with a whole plan: goal, budget_planned, tasks, links, messages,
    /// measurement_plan. It is filed as one proposal; nothing is created until approval.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["campaign_type", "start", "end", "audience", "channels", "visibility", "template_id", "owner"])]
    pub plan_file: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns update`.
#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The version you read.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub version: i64,
    /// A new name.
    #[arg(long, value_name = "T")]
    pub name: Option<String>,
    /// The campaign type.
    #[arg(long = "type", value_name = "T")]
    pub campaign_type: Option<String>,
    /// The owner's user UUID.
    #[arg(long, value_name = "USER-ID")]
    pub owner: Option<String>,
    /// First day, as YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub start: Option<String>,
    /// Last day, as YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub end: Option<String>,
    /// Who the campaign is for.
    #[arg(long, value_name = "T")]
    pub audience: Option<String>,
    /// A channel; repeat for several (replaces the list).
    #[arg(long = "channel", value_name = "C")]
    pub channels: Vec<String>,
    /// org or restricted.
    #[arg(long, value_parser = ["org", "restricted"])]
    pub visibility: Option<String>,
    /// The slug.
    #[arg(long, value_name = "S")]
    pub slug: Option<String>,
    /// Why the campaign has no tracked links.
    #[arg(long, value_name = "T")]
    pub not_trackable_reason: Option<String>,
    /// A JSON object file (or `-`) with more fields: goal, budget_planned, description, links, team.
    #[arg(long, value_name = "FILE")]
    pub fields_file: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns launch`.
#[derive(Debug, Args)]
pub struct VersionArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The version you read.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub version: i64,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns stop`.
#[derive(Debug, Args)]
pub struct StopArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The version you read.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub version: i64,
    /// Why it stops.
    #[arg(long, value_parser = ["goal_met_early", "not_performing", "budget", "out_of_capacity", "strategy_change", "other"])]
    pub stop_reason: String,
    /// What happens to open tasks.
    #[arg(long, value_parser = ["keep", "cancel"])]
    pub open_tasks: String,
    /// A note.
    #[arg(long, value_name = "T")]
    pub note: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns add-task`.
#[derive(Debug, Args)]
pub struct AddTaskArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The task title; omit it only with --file.
    #[arg(long, value_name = "T", required_unless_present = "file")]
    pub title: Option<String>,
    /// The task type.
    #[arg(long = "type", value_name = "T", requires = "title")]
    pub task_type: Option<String>,
    /// The assignee's user UUID.
    #[arg(long, value_name = "USER-ID", requires = "title")]
    pub assignee: Option<String>,
    /// The due date as YYYY-MM-DD.
    #[arg(long, value_name = "DATE", requires = "title")]
    pub due: Option<String>,
    /// create or suggest (agents suggest).
    #[arg(long, value_parser = ["create", "suggest"], requires = "title")]
    pub mode: Option<String>,
    /// The task description, for example a drafted message.
    #[arg(long, value_name = "T", requires = "title")]
    pub description: Option<String>,
    /// A JSON array file (or `-`) of tasks, instead of one task from flags.
    #[arg(long, value_name = "FILE", conflicts_with = "title")]
    pub file: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

const STAGES: [&str; 7] = [
    "researching",
    "contacted",
    "replied",
    "access_granted",
    "review_published",
    "followed_up",
    "declined",
];

fn uuid(raw: &str) -> Result<String, String> {
    let ok = raw.len() == 36
        && raw.bytes().enumerate().all(|(i, b)| {
            matches!(i, 8 | 13 | 18 | 23) == (b == b'-') && (b == b'-' || b.is_ascii_hexdigit())
        });
    if ok {
        Ok(raw.to_owned())
    } else {
        Err("an id looks like 019aa000-0000-7000-8000-000000000001".to_owned())
    }
}

/// Options of `campaigns partners`.
#[derive(Debug, Args)]
pub struct PartnersArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// Only partners at this stage.
    #[arg(long, value_parser = STAGES)]
    pub stage: Option<String>,
    /// Page size.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `campaigns upsert-partner`: add one (a person and an outlet) or change one
/// (`--partner-id` with the `--version` you read).
#[derive(Debug, Args)]
pub struct UpsertPartnerArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The partner to change.
    #[arg(long, value_name = "UUID", value_parser = uuid, requires = "version", conflicts_with_all = ["person", "new_person_name"])]
    pub partner_id: Option<String>,
    /// The partner version you read.
    #[arg(long, value_name = "N", requires = "partner_id", value_parser = clap::value_parser!(i64).range(1..))]
    pub version: Option<i64>,
    /// An existing person, for example P-12.
    #[arg(long, value_name = "P-KEY", value_parser = person, required_unless_present_any = ["partner_id", "new_person_name"])]
    pub person: Option<String>,
    /// A new person's full name.
    #[arg(long, value_name = "T", conflicts_with = "person")]
    pub new_person_name: Option<String>,
    /// A new person's email.
    #[arg(long, value_name = "EMAIL", requires = "new_person_name")]
    pub new_person_email: Option<String>,
    /// The outlet or publication.
    #[arg(long, value_name = "T")]
    pub outlet: Option<String>,
    /// The outlet URL.
    #[arg(long, value_name = "URL")]
    pub outlet_url: Option<String>,
    /// The company, for example C-3.
    #[arg(long, value_name = "C-KEY")]
    pub company: Option<String>,
    /// Notes.
    #[arg(long, value_name = "T")]
    pub notes: Option<String>,
    /// The pipeline stage.
    #[arg(long, value_parser = STAGES)]
    pub stage: Option<String>,
    /// Why the stage moved.
    #[arg(long, value_name = "T", requires = "stage")]
    pub stage_note: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns log-feedback`: add a quote, or route a logged one.
#[derive(Debug, Args)]
pub struct LogFeedbackArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The partner.
    #[arg(long, value_name = "UUID", value_parser = uuid)]
    pub partner_id: String,
    /// What the partner said.
    #[arg(long, value_name = "T", required_unless_present = "feedback_id", conflicts_with_all = ["feedback_id", "route", "title"])]
    pub quote: Option<String>,
    /// Where it was said.
    #[arg(long, value_name = "T", requires = "quote")]
    pub source: Option<String>,
    /// The feedback to route.
    #[arg(long, value_name = "UUID", value_parser = uuid, requires = "route")]
    pub feedback_id: Option<String>,
    /// Route it to a task or the product.
    #[arg(long, value_parser = ["task", "product"], requires = "feedback_id")]
    pub route: Option<String>,
    /// The title of the new task; only with `--route task`.
    #[arg(long, value_name = "T", requires = "route")]
    pub title: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns import-attendees`.
#[derive(Debug, Args)]
pub struct ImportAttendeesArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The attendee CSV (a header with email and optional name), or `-` for standard input.
    #[arg(long, value_name = "FILE")]
    pub file: String,
    /// What the list is, for the evidence: "Attendee of <label>".
    #[arg(long, value_name = "T")]
    pub source_label: String,
    /// Where the list came from, an http or https address.
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Report what would be linked and write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns propose-access`.
#[derive(Debug, Args)]
pub struct ProposeAccessArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The partner.
    #[arg(long, value_name = "UUID", value_parser = uuid)]
    pub partner_id: String,
    /// The partner version you read.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub version: i64,
    /// The kind of access, for example trial.
    #[arg(long, value_name = "T")]
    pub kind: String,
    /// How many days it lasts.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=3650))]
    pub length_days: Option<u32>,
    /// The workspace it is for.
    #[arg(long, value_name = "T")]
    pub workspace: Option<String>,
    /// A note.
    #[arg(long, value_name = "T")]
    pub note: Option<String>,
    /// The day access starts, as YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub granted_at: String,
    /// The day access ends, as YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub expires_at: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns create-link`.
#[derive(Debug, Args)]
pub struct CreateLinkArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The destination URL; omit it only with --file.
    #[arg(long, value_name = "URL", requires_all = ["utm_source", "utm_medium"], required_unless_present = "file")]
    pub url: Option<String>,
    /// utm_source.
    #[arg(long, value_name = "S")]
    pub utm_source: Option<String>,
    /// utm_medium.
    #[arg(long, value_name = "M")]
    pub utm_medium: Option<String>,
    /// utm_term.
    #[arg(long, value_name = "T", requires = "url")]
    pub utm_term: Option<String>,
    /// The channel.
    #[arg(long, value_name = "C", requires = "url")]
    pub channel: Option<String>,
    /// The placement.
    #[arg(long, value_name = "P", requires = "url")]
    pub placement: Option<String>,
    /// A partner reference.
    #[arg(long, value_name = "R", requires = "url")]
    pub partner_ref: Option<String>,
    /// A short code.
    #[arg(long, value_name = "CODE", requires = "url")]
    pub code: Option<String>,
    /// A JSON array file (or `-`) of links, instead of one link from flags.
    #[arg(long, value_name = "FILE", conflicts_with = "url")]
    pub file: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns record-readout`.
#[derive(Debug, Args)]
pub struct ReadoutArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The window.
    #[arg(long, value_parser = ["launch_30", "launch_90", "stop_30", "stop_90"])]
    pub window: String,
    /// The readout text, or `-` / `@FILE` to read it.
    #[arg(long, value_name = "TEXT")]
    pub text: String,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns record-spend`.
#[derive(Debug, Args)]
pub struct SpendWriteArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The day of the spend, as YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub date: String,
    /// The amount in minor units (cents).
    #[arg(long, value_name = "MINOR")]
    pub amount_minor: u64,
    /// The ISO currency, for example USD.
    #[arg(long, value_name = "CUR", value_parser = currency)]
    pub currency: String,
    /// The channel.
    #[arg(long, value_name = "C")]
    pub channel: Option<String>,
    /// A note.
    #[arg(long, value_name = "T")]
    pub note: Option<String>,
    /// The invoice URL.
    #[arg(long, value_name = "URL")]
    pub invoice_url: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

fn currency(raw: &str) -> Result<String, String> {
    if raw.len() == 3 && raw.bytes().all(|b| b.is_ascii_uppercase()) {
        Ok(raw.to_owned())
    } else {
        Err("a currency is three capital letters, for example USD".to_owned())
    }
}

fn person(raw: &str) -> Result<String, String> {
    let digits = raw.strip_prefix("P-").unwrap_or("");
    if !digits.is_empty() && !digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit())
    {
        Ok(raw.to_owned())
    } else {
        Err("a person key looks like P-12".to_owned())
    }
}

/// Options of `campaigns link-lead`.
#[derive(Debug, Args)]
pub struct LinkLeadArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The person, for example P-12.
    #[arg(long, value_name = "P-KEY", value_parser = person)]
    pub person: String,
    /// The company, for example C-3.
    #[arg(long, value_name = "C-KEY")]
    pub company: Option<String>,
    /// Why this person belongs to the campaign.
    #[arg(long, value_name = "T")]
    pub evidence_text: Option<String>,
    /// A URL that shows it.
    #[arg(long, value_name = "URL")]
    pub evidence_url: Option<String>,
    /// A quote that shows it.
    #[arg(long, value_name = "T")]
    pub evidence_quote: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `campaigns unlink-lead`.
#[derive(Debug, Args)]
pub struct UnlinkLeadArgs {
    /// The campaign, for example MC-12.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The person, for example P-12.
    #[arg(long, value_name = "P-KEY", value_parser = person)]
    pub person: String,
    /// Why the link is retracted.
    #[arg(long, value_name = "T")]
    pub retract_reason: String,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

const LIST: Shape = Shape::Columns(&[
    ("KEY", "key"),
    ("NAME", "name"),
    ("STATUS", "status"),
    ("OWNER", "owner.name"),
    ("START", "start"),
    ("END", "end"),
]);

fn insert(args: &mut Map<String, Value>, key: &str, value: impl Into<Value>) {
    args.insert(key.to_owned(), value.into());
}

fn list_of(args: &mut Map<String, Value>, key: &str, values: &[String]) {
    if !values.is_empty() {
        insert(args, key, json!(values));
    }
}

/// The array of a `--file`, which must be a JSON array.
fn array_file(path: &str, input: &mut (dyn std::io::Read + Send)) -> Result<Value, CliError> {
    match mcp::json_source(path, input)? {
        value @ Value::Array(_) => Ok(value),
        _ => Err(CliError::usage(format!("`{path}` must hold a JSON array"))),
    }
}

/// The tool, its arguments and the shape of its answer for `command`.
///
/// # Errors
/// [`CliError`] when a `--file` cannot be read.
pub fn plan(
    command: &Campaigns,
    input: &mut (dyn std::io::Read + Send),
) -> Result<(&'static str, Value, Shape), CliError> {
    let mut args = Map::new();
    let (tool, shape) = match command {
        Campaigns::List(a) => {
            if !a.status.is_empty() {
                let list: Vec<&str> = a.status.iter().map(|s| s.as_str()).collect();
                insert(&mut args, "status", json!(list));
            }
            if a.mine {
                insert(&mut args, "mine", true);
            }
            optional(&mut args, "q", a.q.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("campaigns.list", LIST)
        }
        Campaigns::Get(a) => {
            insert(&mut args, "key", a.key.as_str());
            ("campaigns.get", Shape::Plain)
        }
        Campaigns::Performance(a) => {
            insert(&mut args, "key", a.key.as_str());
            ("campaigns.performance", Shape::Plain)
        }
        Campaigns::Leads(a) => {
            insert(&mut args, "key", a.key.as_str());
            optional(&mut args, "basis", a.basis.as_deref());
            optional(&mut args, "model", a.model.as_deref());
            if a.include_retracted {
                insert(&mut args, "include_retracted", true);
            }
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("campaigns.leads", Shape::Plain)
        }
        Campaigns::Spend(a) => {
            insert(&mut args, "key", a.key.as_str());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("campaigns.spend", Shape::Plain)
        }
        Campaigns::Create(a) => {
            if let Some(path) = &a.plan_file {
                match mcp::json_source(path, input)? {
                    plan @ Value::Object(_) => insert(&mut args, "plan", plan),
                    _ => return Err(CliError::usage("the plan must be a JSON object")),
                }
            }
            optional(&mut args, "name", a.name.as_deref());
            optional(&mut args, "type", a.campaign_type.as_deref());
            optional(&mut args, "start", a.start.as_deref());
            optional(&mut args, "end", a.end.as_deref());
            optional(&mut args, "audience", a.audience.as_deref());
            list_of(&mut args, "channels", &a.channels);
            optional(&mut args, "visibility", a.visibility.as_deref());
            optional(&mut args, "template_id", a.template_id.as_deref());
            optional(&mut args, "owner", a.owner.as_deref());
            a.write.apply(&mut args);
            ("campaigns.create", mcp::WRITE)
        }
        Campaigns::Update(a) => {
            if let Some(path) = &a.fields_file {
                args = mcp::argument_object(Some(path), input)?;
            }
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "version", a.version);
            optional(&mut args, "name", a.name.as_deref());
            optional(&mut args, "type", a.campaign_type.as_deref());
            optional(&mut args, "owner", a.owner.as_deref());
            optional(&mut args, "start", a.start.as_deref());
            optional(&mut args, "end", a.end.as_deref());
            optional(&mut args, "audience", a.audience.as_deref());
            list_of(&mut args, "channels", &a.channels);
            optional(&mut args, "visibility", a.visibility.as_deref());
            optional(&mut args, "slug", a.slug.as_deref());
            optional(
                &mut args,
                "not_trackable_reason",
                a.not_trackable_reason.as_deref(),
            );
            a.write.apply(&mut args);
            ("campaigns.update", mcp::WRITE)
        }
        Campaigns::Launch(a) => {
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "version", a.version);
            a.write.apply(&mut args);
            ("campaigns.launch", mcp::WRITE)
        }
        Campaigns::Stop(a) => {
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "version", a.version);
            insert(&mut args, "stop_reason", a.stop_reason.as_str());
            insert(&mut args, "open_tasks", a.open_tasks.as_str());
            optional(&mut args, "note", a.note.as_deref());
            a.write.apply(&mut args);
            ("campaigns.stop", mcp::WRITE)
        }
        Campaigns::Partners(a) => {
            insert(&mut args, "key", a.key.as_str());
            optional(&mut args, "stage", a.stage.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("campaigns.partners", Shape::Plain)
        }
        Campaigns::UpsertPartner(a) => {
            insert(&mut args, "key", a.key.as_str());
            optional(&mut args, "partner_id", a.partner_id.as_deref());
            optional(&mut args, "version", a.version);
            optional(&mut args, "person_key", a.person.as_deref());
            if let Some(name) = &a.new_person_name {
                let mut person = Map::new();
                insert(&mut person, "full_name", name.as_str());
                optional(&mut person, "email", a.new_person_email.as_deref());
                insert(&mut args, "new_person", Value::Object(person));
            }
            optional(&mut args, "company_key", a.company.as_deref());
            optional(&mut args, "outlet", a.outlet.as_deref());
            optional(&mut args, "outlet_url", a.outlet_url.as_deref());
            optional(&mut args, "notes", a.notes.as_deref());
            optional(&mut args, "stage", a.stage.as_deref());
            optional(&mut args, "stage_note", a.stage_note.as_deref());
            a.write.apply(&mut args);
            ("campaigns.upsert_partner", mcp::WRITE)
        }
        Campaigns::LogFeedback(a) => {
            // The server refuses a title on the product route; refuse it before the call.
            if a.title.is_some() && a.route.as_deref() != Some("task") {
                return Err(CliError::usage("--title applies only to --route task"));
            }
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "partner_id", a.partner_id.as_str());
            optional(&mut args, "quote", a.quote.as_deref());
            optional(&mut args, "source", a.source.as_deref());
            optional(&mut args, "feedback_id", a.feedback_id.as_deref());
            optional(&mut args, "route", a.route.as_deref());
            optional(&mut args, "title", a.title.as_deref());
            a.write.apply(&mut args);
            ("campaigns.log_feedback", mcp::WRITE)
        }
        Campaigns::ImportAttendees(a) => {
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "csv", mcp::source(&a.file, input)?);
            insert(&mut args, "source_label", a.source_label.as_str());
            optional(&mut args, "url", a.url.as_deref());
            if a.dry_run {
                insert(&mut args, "dry_run", true);
            }
            a.write.apply(&mut args);
            ("campaigns.import_attendees", mcp::WRITE)
        }
        Campaigns::ProposeAccess(a) => {
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "partner_id", a.partner_id.as_str());
            insert(&mut args, "version", a.version);
            let mut access = Map::new();
            insert(&mut access, "kind", a.kind.as_str());
            optional(&mut access, "length_days", a.length_days);
            optional(&mut access, "workspace", a.workspace.as_deref());
            optional(&mut access, "note", a.note.as_deref());
            insert(&mut access, "granted_at", a.granted_at.as_str());
            optional(&mut access, "expires_at", a.expires_at.as_deref());
            insert(&mut args, "access", Value::Object(access));
            a.write.apply(&mut args);
            ("campaigns.propose_access", mcp::WRITE)
        }
        Campaigns::AddTask(a) => {
            insert(&mut args, "key", a.key.as_str());
            let tasks = if let Some(path) = &a.file {
                array_file(path, input)?
            } else {
                let mut task = Map::new();
                optional(&mut task, "title", a.title.as_deref());
                optional(&mut task, "type", a.task_type.as_deref());
                optional(&mut task, "assignee_id", a.assignee.as_deref());
                optional(&mut task, "due_date", a.due.as_deref());
                optional(&mut task, "mode", a.mode.as_deref());
                optional(&mut task, "description", a.description.as_deref());
                json!([task])
            };
            insert(&mut args, "tasks", tasks);
            a.write.apply(&mut args);
            ("campaigns.add_task", mcp::WRITE)
        }
        Campaigns::CreateLink(a) => {
            insert(&mut args, "key", a.key.as_str());
            let links = if let Some(path) = &a.file {
                array_file(path, input)?
            } else {
                let mut link = Map::new();
                optional(&mut link, "destination_url", a.url.as_deref());
                optional(&mut link, "utm_source", a.utm_source.as_deref());
                optional(&mut link, "utm_medium", a.utm_medium.as_deref());
                optional(&mut link, "utm_term", a.utm_term.as_deref());
                optional(&mut link, "channel", a.channel.as_deref());
                optional(&mut link, "placement", a.placement.as_deref());
                optional(&mut link, "partner_ref", a.partner_ref.as_deref());
                optional(&mut link, "code", a.code.as_deref());
                json!([link])
            };
            insert(&mut args, "links", links);
            a.write.apply(&mut args);
            ("campaigns.create_link", mcp::WRITE)
        }
        Campaigns::RecordReadout(a) => {
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "window", a.window.as_str());
            let text = if a.text == "-" {
                mcp::source("-", input)?
            } else if let Some(path) = a.text.strip_prefix('@') {
                mcp::source(path, input)?
            } else {
                a.text.clone()
            };
            insert(&mut args, "text", text);
            a.write.apply(&mut args);
            ("campaigns.record_readout", mcp::WRITE)
        }
        Campaigns::RecordSpend(a) => {
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "date", a.date.as_str());
            insert(
                &mut args,
                "amount",
                json!({"amount_minor": a.amount_minor, "currency": a.currency}),
            );
            optional(&mut args, "channel", a.channel.as_deref());
            optional(&mut args, "note", a.note.as_deref());
            optional(&mut args, "invoice_url", a.invoice_url.as_deref());
            a.write.apply(&mut args);
            ("campaigns.record_spend", mcp::WRITE)
        }
        Campaigns::LinkLead(a) => {
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "person_key", a.person.as_str());
            optional(&mut args, "company_key", a.company.as_deref());
            optional(&mut args, "evidence_text", a.evidence_text.as_deref());
            optional(&mut args, "evidence_url", a.evidence_url.as_deref());
            optional(&mut args, "evidence_quote", a.evidence_quote.as_deref());
            a.write.apply(&mut args);
            ("campaigns.link_lead", mcp::WRITE)
        }
        Campaigns::UnlinkLead(a) => {
            insert(&mut args, "key", a.key.as_str());
            insert(&mut args, "person_key", a.person.as_str());
            insert(&mut args, "retract_reason", a.retract_reason.as_str());
            a.write.apply(&mut args);
            ("campaigns.unlink_lead", mcp::WRITE)
        }
    };
    Ok((tool, Value::Object(args), shape))
}

pub(crate) async fn run(
    command: &Campaigns,
    client: &Client,
    input: &mut (dyn std::io::Read + Send),
) -> Result<(Shape, Value), CliError> {
    let (tool, args, shape) = plan(command, input)?;
    Ok((shape, client.tool(tool, args).await?))
}
