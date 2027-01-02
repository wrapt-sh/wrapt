//! The paths of the contract and the documents that travel on them.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Where Wrapt calls the plugin, below this path. Public routes keep their own path.
pub const PLUGIN: &str = "/_wrapt/v0";
/// Where the plugin calls Wrapt.
pub const CORE: &str = "/_core/v0";

/// The major version of the contract in the two paths above.
pub const PROTOCOL: u32 = 0;

/// On the answer of a public route: the ids of the records its body tells about, with commas
/// between them. Wrapt gives the same answer again to a repeated request only while the caller may
/// still read them.
pub const RECORDS: &str = "x-wrapt-records";
/// On the answer of a public route: Wrapt must not keep the body, because it holds a secret that is
/// shown once.
pub const SHOWN_ONCE: &str = "x-wrapt-shown-once";
/// On the answer to a call with an idempotency key that the plugin has seen before: [`FIRST`] or
/// [`RUNNING`].
pub const REPEAT: &str = "x-wrapt-repeat";
/// The plugin did not work again: this is the answer of the first call. With [`SHOWN_ONCE`] only its
/// status is left.
pub const FIRST: &str = "first";
/// The first call with this key still runs, or its program ended before it was done.
pub const RUNNING: &str = "running";

/// The code of a refusal while the program is being updated: nothing was done.
pub const PAUSED: &str = "plugin_paused";
/// The code of a refusal while the plugin is off: nothing was done.
pub const OFF: &str = "plugin_unavailable";

/// Everything a plugin registers, as it answers `describe`. Wrapt keeps the last answer, so it
/// knows this while the program is not running.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Describe {
    /// The plugin's id.
    pub plugin: String,
    /// The version that runs.
    pub version: String,
    /// The major version of the contract it speaks.
    pub protocol: u32,
    /// The public routes: method and template, such as `GET /api/v1/counters/{id}`.
    pub routes: Vec<Route>,
    /// The agent tools.
    pub tools: Vec<Tool>,
    /// The job kinds it works on.
    pub jobs: Vec<Job>,
    /// The queues it brings.
    pub queues: Vec<Queue>,
    /// The schedules; Wrapt fires them.
    pub schedules: Vec<Schedule>,
    /// The event consumers it runs.
    pub consumers: Vec<Consumer>,
    /// The event types it publishes.
    pub events: Vec<EventType>,
    /// The kinds of record it keeps in the graph, one for each key prefix.
    pub records: Vec<Record>,
    /// The kinds of link it brings.
    pub link_kinds: Vec<LinkKind>,
    /// What it holds about people.
    pub privacy: Option<Privacy>,
    /// Its own settings; Wrapt keeps the values and shows them to administrators.
    pub settings: Vec<Setting>,
    /// The settings of others it reads.
    pub uses_settings: Vec<String>,
    /// The collections browsers can watch.
    pub live: Vec<Live>,
    /// The paths at which it speaks WebSocket with the browsers of people.
    pub websockets: Vec<String>,
    /// The kinds of proposal it applies.
    pub review_kinds: Vec<ReviewKind>,
    /// The types of Inbox item it raises.
    pub inbox_types: Vec<InboxType>,
    /// The contracts it answers.
    pub contracts: Vec<Contract>,
    /// The key prefixes whose records the search finds.
    pub search: Vec<String>,
    /// The key prefixes of records where the plugin has a say in who may comment.
    pub comments: Vec<String>,
    /// Its part of the OpenAPI document: `paths` and `components`.
    pub openapi: Value,
}

/// A setting of the plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Setting {
    /// `<namespace>.<name>`.
    pub key: String,
    /// What it does, for administrators.
    pub description: String,
    /// Whether it is a gate: on for everybody, for a share of the people or for some of them.
    pub gate: bool,
    /// Whether only administrators see it.
    pub admin_only: bool,
    /// The value until somebody sets one.
    pub default: Value,
    /// The JSON Schema every value must match.
    pub schema: Value,
}

/// The value of a setting, as Wrapt delivers it with `resume` and with `settings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingValue {
    /// The key.
    pub key: String,
    /// The value that counts: the stored one or the default.
    pub value: Value,
}

/// The input of `resume`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Resume {
    /// The mode from now on.
    pub mode: crate::Mode,
    /// What it knows from now on.
    #[serde(flatten)]
    pub facts: Facts,
}

/// What a plugin knows of the rest of Wrapt without asking: with `resume`, and with `settings`
/// whenever a part of it changes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    /// Every setting the plugin may read, its own and those of others.
    pub settings: Vec<SettingValue>,
    /// Every key prefix of this Wrapt and its plugins. Whether a record exists and what it is
    /// called is not among them.
    pub prefixes: Vec<KnownPrefix>,
}

/// A key prefix, such as `T` in `T-12`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct KnownPrefix {
    /// The prefix.
    pub prefix: String,
    /// The module whose records have it.
    pub module: String,
    /// Whether a bare key in a text becomes a reference.
    pub autodetect: bool,
}

/// The input of `people/rights`. The answer has the [`Rights`](crate::Rights) of everybody who is
/// active, by id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskRights {
    /// Who.
    pub ids: Vec<uuid::Uuid>,
}

/// The input of `settings/write`: a setting of the plugin itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WriteSetting {
    /// The key.
    pub key: String,
    /// What changes, as a JSON Merge Patch.
    pub patch: Value,
}

/// A collection that browsers can watch: they hear when one of its records changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Live {
    /// The name, such as `counters`.
    pub name: String,
    /// The key prefix of its records.
    pub prefix: String,
    /// For a collection of parts: their kind.
    pub child: Option<String>,
}

/// A kind of proposal. Wrapt keeps the proposals and asks who decides; the plugin makes the change,
/// through the paths `review/<step>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewKind {
    /// `<namespace>.<name>`.
    pub kind: String,
    /// `entity_patch`, `entity_create`, `long_text` or `outbound_action`.
    pub class: String,
    /// After which time an undecided proposal ends; `None`: Wrapt's usual time.
    pub expires_after_seconds: Option<u64>,
    /// Whether the person an outbound action is sent for may edit it.
    pub editable: bool,
}

/// A type of Inbox item. The plugin raises items of its types and of no other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxType {
    /// `<namespace>.<type>`.
    pub id: String,
    /// `assignment`, `mention`, `review_request`, `action_item`, `decision_due` or `alert`.
    pub class: String,
    /// `info`, `warn` or `bad`.
    pub severity: String,
    /// `event`: it ends when somebody has seen to it. `condition`: also when it does not hold any
    /// more, which Wrapt asks with `inbox/check`.
    pub lifecycle: String,
    /// Open items with the same text are shown as one; it may name values of the item.
    pub group_key: Option<String>,
    /// Where it arrives unless a person wants it otherwise, such as `in_app`.
    pub channels: Vec<String>,
    /// The most of them one person gets in an hour.
    pub rate_limit_per_hour: u32,
    /// Whether a person may mark it as done.
    pub done_allowed: bool,
}

/// A contract that Wrapt and, through it, other plugins may call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contract {
    /// Its name.
    pub name: String,
    /// Its major version.
    pub version: u32,
    /// The methods that change nothing.
    pub reads: Vec<String>,
    /// The methods that write. A call of one carries an idempotency key.
    pub writes: Vec<String>,
}

/// A public route.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Route {
    /// The HTTP method in capitals.
    pub method: String,
    /// The path with `{name}` for its parameters.
    pub path: String,
}

/// An agent tool. Its access and its scopes come from the approved manifest, never from here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    /// `<namespace>.<verb>`.
    pub name: String,
    /// A short title.
    pub title: String,
    /// What it does, for the agent.
    pub description: String,
    /// The JSON Schema of the input.
    pub input_schema: Map<String, Value>,
    /// Whether a tool that writes files a proposal by itself when the agent's changes need a
    /// review. Wrapt refuses such an agent every other tool that writes.
    #[serde(default)]
    pub asks_review: bool,
    /// The JSON Schema of the answer. Wrapt believes this and the next two only from a plugin of
    /// a marketplace of ours; the answers of every other plugin reach the agent as one foreign
    /// text.
    #[serde(default)]
    pub output_schema: Map<String, Value>,
    /// Whether the tool talks to somebody outside.
    #[serde(default)]
    pub external_channel: bool,
    /// Whether its answer has texts that others wrote.
    #[serde(default)]
    pub untrusted_output: bool,
}

/// A job kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    /// `<namespace>.<verb>`.
    pub kind: String,
    /// The queue it runs on.
    pub queue: String,
    /// How many attempts a job may use.
    pub max_attempts: u32,
    /// How long one attempt may run.
    pub timeout_seconds: u64,
    /// Whether it also runs while the plugin is off or removed (retention, the rest of an
    /// erasure).
    #[serde(default)]
    pub maintenance: bool,
}

/// A queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    /// The name.
    pub name: String,
    /// How many of its jobs run at once.
    pub max_concurrency: u32,
}

/// A schedule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    /// `<namespace>.<name>`.
    pub name: String,
    /// A cron pattern with five fields.
    pub cron: String,
    /// The time zone of the pattern.
    pub timezone: String,
    /// The job kind it starts.
    pub kind: String,
    /// The arguments of the job.
    pub args: Value,
    /// The queue, when it is not the kind's own.
    pub queue: Option<String>,
    /// `run_once` or `skip`: what happens to a missed time.
    pub misfire: String,
    /// `skip`, `queue` or `cancel_previous`: what happens while the last job still runs.
    pub overlap: String,
}

/// An event consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Consumer {
    /// `<namespace>.<name>`.
    pub name: String,
    /// The event types it reads.
    pub types: Vec<String>,
}

/// An event type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventType {
    /// `<namespace>.<entity>.<verb>`.
    #[serde(rename = "type")]
    pub event_type: String,
    /// The schemas of its versions, the first being version 1.
    pub versions: Vec<Value>,
    /// Whether it becomes a line of history.
    pub activity: bool,
}

/// A kind of record with keys such as `T-12`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The key prefix.
    pub prefix: String,
    /// The type of the record.
    pub entity_type: String,
    /// The kinds of parts it may have.
    pub children: Vec<Part>,
    /// Whether a bare key in a text becomes a reference.
    pub autodetect: bool,
    /// Its page in the app, one of the plugin's own, with `{key}` in it: `/counters/{key}`.
    #[serde(default)]
    pub route: String,
}

/// A kind of part of a record, such as the `run` in `L-3/run-12`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    /// The kind.
    pub kind: String,
    /// Its page in the app, with `{key}` and `{number}` in it.
    pub route: String,
}

/// A kind of link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkKind {
    /// Its name.
    pub kind: String,
    /// How the source reads it, such as `blocks`.
    pub label: String,
    /// How the target reads it, such as `blocked by`.
    pub inverse_label: String,
    /// Whether it has no direction.
    pub symmetric: bool,
    /// The prefixes allowed at the source; `None` allows every record.
    pub allowed_from: Option<Vec<String>>,
    /// The prefixes allowed at the target; `None` allows every record.
    pub allowed_to: Option<Vec<String>>,
}

/// What a plugin holds about people, in the words of the privacy register.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Privacy {
    /// The kinds of data.
    pub categories: Vec<Category>,
    /// Tables without personal data.
    pub not_personal: Vec<String>,
    /// How long it is kept.
    pub retention: Vec<Retention>,
}

/// One kind of data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    /// A name of the register, such as `work`.
    pub category: String,
    /// Why the plugin holds it.
    pub purpose: String,
    /// The legal basis, such as `legitimate_interest`.
    pub legal_basis: String,
    /// The tables.
    pub stores: Vec<String>,
}

/// One retention rule, enforced through `privacy/expire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    /// The name of the rule.
    pub rule: String,
    /// The kind of data, a name of the register.
    pub category: String,
    /// What it covers.
    pub covers: String,
    /// After which time `privacy/expire` deletes it. `None`: Wrapt has nothing to enforce, a job of
    /// the plugin does it or the data stays until somebody deletes it.
    pub after: Option<Period>,
    /// Why the rule also applies to a record under a legal hold; `None`: it does not.
    #[serde(default)]
    pub hold_exempt: Option<String>,
}

/// A length of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    /// Hours.
    Hours(u32),
    /// Days.
    Days(u32),
    /// Calendar months.
    Months(u32),
    /// Calendar years.
    Years(u32),
}

/// The input of `tool`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The name of the tool.
    pub tool: String,
    /// The arguments, checked against the tool's schema.
    pub args: Value,
}

/// The answer of `tool`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAnswer {
    /// What the agent gets.
    Ok {
        /// The answer.
        value: Value,
        /// How it ended: `ok`, or for a tool that writes `applied`, `proposed` or `recorded`.
        outcome: String,
    },
    /// Why the tool did nothing. The agent reads it too.
    Error {
        /// A stable code, such as `not_found`.
        code: String,
        /// What went wrong, in plain words.
        message: String,
        /// What to do about it, when there is something to do.
        #[serde(default)]
        hint: Option<String>,
    },
}

/// The input of `consumers/retry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryEvent {
    /// The consumer that set the event aside.
    pub consumer: String,
    /// Which one of the events it set aside.
    pub id: uuid::Uuid,
}

/// The answer of `consumers/retry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retried {
    /// Whether the handler accepted the event now; `None` when somebody else settled it
    /// meanwhile or the plugin is stopping.
    pub resolved: Option<bool>,
}

/// The input of `actor/resolve`: whose rights the plugin needs to know now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveActor {
    /// Work without a request: the actor stored with the job or the event.
    Stored {
        /// Who it is for.
        actor: wrapt_core::Actor,
        /// What groups everything that follows from one action.
        correlation_id: Option<wrapt_core::id::CorrelationId>,
    },
    /// Work that takes longer than its caller is valid: the sealed text it came with. The fresh
    /// one has the same limits, and there is none when the session, token or grant ended.
    Again(String),
}

/// The input of `graph/registry`, which answers with the records the plugin has in its own tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordsAfter {
    /// What the page before said in [`RecordPage::next`]; `None` begins anew.
    pub after: Option<uuid::Uuid>,
}

/// A page of the plugin's records.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordPage {
    /// The records, in any order.
    pub rows: Vec<RecordRow>,
    /// There are more. The next page is asked for soon: the list stays open for a minute.
    pub next: Option<uuid::Uuid>,
}

/// A record as the plugin knows it. Wrapt compares it with what it was told.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordRow {
    /// Its id.
    pub id: uuid::Uuid,
    /// Its reference, such as `T-12`.
    pub key: String,
    /// Its title.
    pub title: String,
    /// The state its chip shows.
    pub chip_state: Option<String>,
    /// `org` or `restricted`.
    pub visibility: String,
    /// Who may see a restricted one.
    pub principals: Vec<uuid::Uuid>,
    /// The class of data a reader must hold.
    pub data_class: Option<String>,
    /// `active`, `archived`, `deleted`, `merged`, `erased` or `purged`.
    pub state: String,
    /// When it last changed.
    pub updated_at: wrapt_core::time::Timestamp,
}

/// The input of `recheck`: somebody signed out, or may do more or less than a moment ago. What the
/// plugin does in their name asks for their present rights before it goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recheck {
    /// Who; `None`: it may be anybody.
    pub user: Option<uuid::Uuid>,
}

/// The answer of `actor/resolve`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedActor {
    /// It may act; the sealed caller carries what it may do now.
    Active(String),
    /// It may not act any more: the grant or token was revoked, or the person is no longer active.
    /// The work ends for good.
    Refused {
        /// `grant_revoked`, `actor_inactive` or `credential_ended`.
        code: String,
        /// Why.
        message: String,
    },
}

/// The answer of `purge/run`. Wrapt calls until the plugin is done, so no call has to be long.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purged {
    /// One part is deleted, and there is more.
    More,
    /// Nothing is left.
    Done,
}

/// The answer of a health check: `resume` and `pause` give it too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    /// The mode it is in.
    pub mode: crate::Mode,
    /// Writes, jobs and events under way.
    pub busy: u32,
}
