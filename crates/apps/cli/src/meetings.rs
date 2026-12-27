//! Meetings commands over MCP: search, list, read, transcript windows, decisions and action items
//! (CC2a G5.5, plan D18), and `record` and `skip` (CC3 G7, plan D15), which call the write tool
//! `meetings.set_recording`. Under ADR-0047 there is no bot: `record` means import under the rules.

use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};

use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::{WriteOptions, optional};
use crate::output::Shape;

const KINDS: [&str; 2] = ["internal", "external"];
const CATEGORIES: [&str; 5] = ["company_wide", "one_on_one", "team", "candidate", "unknown"];
const PLATFORMS: [&str; 4] = ["meet", "zoom", "other", "unknown"];

/// Meetings: search what was said, list and read meetings, decisions and action items.
#[derive(Debug, Subcommand)]
pub enum Meetings {
    /// Search readable meetings and their transcripts (tool `meetings.search`).
    Search(SearchArgs),
    /// List meetings, newest first (tool `meetings.list`).
    List(ListArgs),
    /// Read one meeting: summary, chapters, decisions and action items (tool `meetings.get`).
    Get(GetArgs),
    /// Read a window of at most 15 minutes of a transcript (tool `meetings.get_transcript`).
    #[command(name = "get-transcript")]
    GetTranscript(TranscriptArgs),
    /// List decisions taken in meetings (tool `meetings.list_decisions`).
    Decisions(DecisionsArgs),
    /// List action items from meetings (tool `meetings.list_action_items`).
    Actions(ActionsArgs),
    /// Import a meeting or series under the rules, or as a private one (tool
    /// `meetings.set_recording`). There is no bot: a skipped meeting is imported again.
    Record(RecordArgs),
    /// Do not import a meeting or series; imported content is purged (tool
    /// `meetings.set_recording`).
    Skip(SkipArgs),
}

/// Options of `meetings record`.
#[derive(Debug, Args)]
pub struct RecordArgs {
    /// A meeting such as M-41, or a series id.
    #[arg(value_name = "M-REF|SERIES")]
    pub target: String,
    /// Import it as a private meeting.
    #[arg(long)]
    pub private: bool,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `meetings skip`.
#[derive(Debug, Args)]
pub struct SkipArgs {
    /// A meeting such as M-41, or a series id.
    #[arg(value_name = "M-REF|SERIES")]
    pub target: String,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `meetings search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Words to find in titles, summaries and transcripts.
    #[arg(value_name = "QUERY")]
    pub query: String,
    /// A person: me or a user id.
    #[arg(long, value_name = "ME|USER-ID")]
    pub participant: Option<String>,
    /// A theme slug.
    #[arg(long, value_name = "SLUG")]
    pub theme: Option<String>,
    /// A free topic slug.
    #[arg(long, value_name = "SLUG")]
    pub topic: Option<String>,
    /// Internal or external meetings.
    #[arg(long, value_parser = KINDS)]
    pub kind: Option<String>,
    /// The internal category.
    #[arg(long, value_parser = CATEGORIES)]
    pub category: Option<String>,
    /// The video platform.
    #[arg(long, value_parser = PLATFORMS)]
    pub platform: Option<String>,
    /// A CRM company, for example C-12.
    #[arg(long, value_name = "C-KEY")]
    pub company: Option<String>,
    /// A series id.
    #[arg(long, value_name = "ID")]
    pub series: Option<String>,
    /// A language code, for example en.
    #[arg(long, value_name = "CODE")]
    pub language: Option<String>,
    /// First day, with --to; at most 50 days (YYYY-MM-DD).
    #[arg(long, value_name = "YYYY-MM-DD", requires = "to")]
    pub from: Option<String>,
    /// Last day, with --from (YYYY-MM-DD).
    #[arg(long, value_name = "YYYY-MM-DD", requires = "from")]
    pub to: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same query.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `meetings list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Past (default) or upcoming meetings.
    #[arg(long, value_parser = ["past", "upcoming"])]
    pub when: Option<String>,
    /// Internal or external meetings.
    #[arg(long, value_parser = KINDS)]
    pub kind: Option<String>,
    /// The internal category.
    #[arg(long, value_parser = CATEGORIES)]
    pub category: Option<String>,
    /// The video platform.
    #[arg(long, value_parser = PLATFORMS)]
    pub platform: Option<String>,
    /// A person: me, a user id or an address.
    #[arg(long, value_name = "WHO")]
    pub participant: Option<String>,
    /// A CRM company, for example C-12.
    #[arg(long, value_name = "C-KEY")]
    pub company: Option<String>,
    /// A series id.
    #[arg(long, value_name = "ID")]
    pub series: Option<String>,
    /// A language code, for example en.
    #[arg(long, value_name = "CODE")]
    pub language: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same filters.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `meetings get`.
#[derive(Debug, Args)]
pub struct GetArgs {
    /// The meeting, for example M-41.
    #[arg(value_name = "KEY")]
    pub key: String,
}

/// Options of `meetings get-transcript`.
#[derive(Debug, Args)]
pub struct TranscriptArgs {
    /// The meeting, for example M-41.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// Where the window starts, in milliseconds from the start (the previous next_from_ms).
    #[arg(long, value_name = "MS", value_parser = clap::value_parser!(i64).range(0..))]
    pub from_ms: Option<i64>,
    /// Only this speaker: a name or an id.
    #[arg(long, value_name = "NAME")]
    pub speaker: Option<String>,
    /// An alternative note of the meeting (a capture id).
    #[arg(long, value_name = "ID")]
    pub capture: Option<String>,
}

/// Options of `meetings decisions`.
#[derive(Debug, Args)]
pub struct DecisionsArgs {
    /// Only this meeting.
    #[arg(long, value_name = "KEY")]
    pub meeting: Option<String>,
    /// Meetings from this day (YYYY-MM-DD).
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub from: Option<String>,
    /// Meetings up to this day (YYYY-MM-DD).
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub to: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same filters.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `meetings actions`.
#[derive(Debug, Args)]
pub struct ActionsArgs {
    /// Only items in this state.
    #[arg(long, value_parser = ["suggested", "accepted", "dismissed", "superseded", "external"])]
    pub state: Option<String>,
    /// An owner: me or a user id.
    #[arg(long, value_name = "ME|USER-ID")]
    pub owner: Option<String>,
    /// Only this meeting.
    #[arg(long, value_name = "KEY")]
    pub meeting: Option<String>,
    /// Meetings from this day (YYYY-MM-DD).
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub from: Option<String>,
    /// Meetings up to this day (YYYY-MM-DD).
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub to: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same filters.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

const SEARCH: Shape = Shape::Columns(&[
    ("KEY", "ref"),
    ("TITLE", "title"),
    ("WHEN", "occurred_at"),
    ("ANCHOR", "anchor"),
    ("SNIPPET", "snippet.text"),
]);
const LIST: Shape = Shape::Columns(&[
    ("KEY", "key"),
    ("TITLE", "title"),
    ("WHEN", "started_at"),
    ("KIND", "kind"),
    ("CATEGORY", "category"),
]);
const GET: Shape = Shape::FieldsAndText(
    &[
        ("key", "key"),
        ("title", "title"),
        ("when", "started_at"),
        ("kind", "kind"),
        ("category", "category"),
        ("owner", "owner"),
        ("insights", "insights_state"),
        ("version", "version"),
    ],
    "summary.body.text",
);
const DECISIONS: Shape = Shape::Columns(&[
    ("MEETING", "meeting"),
    ("WHEN", "meeting_at"),
    ("DECISION", "text.text"),
]);
const ACTIONS: Shape = Shape::Columns(&[
    ("MEETING", "meeting"),
    ("STATE", "state"),
    ("OWNER", "owner"),
    ("TASK", "task_ref"),
    ("ACTION", "text.text"),
]);

const RECORDING: Shape = Shape::Fields(&[
    ("status", "status"),
    ("target", "target"),
    ("before", "before"),
    ("after", "after"),
    ("proposal", "proposal"),
    ("review URL", "review_url"),
]);

pub(crate) async fn run(command: &Meetings, client: &Client) -> Result<(Shape, Value), CliError> {
    let mut args = Map::new();
    let (tool, shape) = match command {
        Meetings::Search(a) => {
            args.insert("query".to_owned(), json!(a.query));
            optional(&mut args, "participant", a.participant.as_deref());
            optional(&mut args, "theme", a.theme.as_deref());
            optional(&mut args, "topic", a.topic.as_deref());
            optional(&mut args, "kind", a.kind.as_deref());
            optional(&mut args, "category", a.category.as_deref());
            optional(&mut args, "platform", a.platform.as_deref());
            optional(&mut args, "company", a.company.as_deref());
            optional(&mut args, "series", a.series.as_deref());
            optional(&mut args, "language", a.language.as_deref());
            optional(&mut args, "from", a.from.as_deref());
            optional(&mut args, "to", a.to.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("meetings.search", SEARCH)
        }
        Meetings::List(a) => {
            optional(&mut args, "when", a.when.as_deref());
            optional(&mut args, "kind", a.kind.as_deref());
            optional(&mut args, "category", a.category.as_deref());
            optional(&mut args, "platform", a.platform.as_deref());
            optional(&mut args, "participant", a.participant.as_deref());
            optional(&mut args, "company", a.company.as_deref());
            optional(&mut args, "series", a.series.as_deref());
            optional(&mut args, "language", a.language.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("meetings.list", LIST)
        }
        Meetings::Get(a) => {
            args.insert("key".to_owned(), json!(a.key));
            ("meetings.get", GET)
        }
        Meetings::GetTranscript(a) => {
            args.insert("key".to_owned(), json!(a.key));
            optional(&mut args, "from_ms", a.from_ms);
            optional(&mut args, "speaker", a.speaker.as_deref());
            optional(&mut args, "capture", a.capture.as_deref());
            ("meetings.get_transcript", Shape::Text("transcript.text"))
        }
        Meetings::Decisions(a) => {
            optional(&mut args, "meeting", a.meeting.as_deref());
            optional(&mut args, "from", a.from.as_deref());
            optional(&mut args, "to", a.to.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("meetings.list_decisions", DECISIONS)
        }
        Meetings::Actions(a) => {
            optional(&mut args, "state", a.state.as_deref());
            optional(&mut args, "owner", a.owner.as_deref());
            optional(&mut args, "meeting", a.meeting.as_deref());
            optional(&mut args, "from", a.from.as_deref());
            optional(&mut args, "to", a.to.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("meetings.list_action_items", ACTIONS)
        }
        Meetings::Record(a) => {
            args.insert("target".to_owned(), json!(a.target));
            let action = if a.private { "private" } else { "import" };
            args.insert("action".to_owned(), json!(action));
            a.write.apply(&mut args);
            ("meetings.set_recording", RECORDING)
        }
        Meetings::Skip(a) => {
            args.insert("target".to_owned(), json!(a.target));
            args.insert("action".to_owned(), json!("skip"));
            a.write.apply(&mut args);
            ("meetings.set_recording", RECORDING)
        }
    };
    Ok((shape, client.tool(tool, Value::Object(args)).await?))
}
