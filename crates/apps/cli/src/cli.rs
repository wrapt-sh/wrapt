//! The command line, as clap sees it.

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::config::Format;
pub use crate::{
    ab::Ab, boards::Boards, campaigns::Campaigns, crm::Crm, inbox::Inbox, mail::Mail,
    marketplace::Marketplace, meetings::Meetings, notes::Notes, plugin::Plugin, product::Product,
    revenue::Revenue, runner::RunnerCommand, server::ServerCommand, tasks::Tasks, web::Web,
};

/// Which side of a link `links` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Direction {
    /// Links that point at the entity.
    In,
    /// Links from the entity.
    Out,
    /// Both (the default).
    Both,
}

impl Direction {
    /// The tool argument value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::Both => "both",
        }
    }
}

/// Options of `search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// The query, 1 to 200 characters.
    #[arg(value_name = "QUERY")]
    pub query: String,
    /// Only these entity kinds, comma-separated.
    #[arg(long, value_name = "KINDS")]
    pub kinds: Option<String>,
    /// Hits per kind (1 to 20).
    #[arg(long, value_name = "N")]
    pub limit: Option<u32>,
}

/// The Wrapt command line.
#[derive(Debug, Parser)]
#[command(
    name = "wrapt",
    version = crate::VERSION,
    about = "The Wrapt command line",
    long_about = "The Wrapt command line.\n\n\
        Server: --server, else WRAPT_URL, else http://127.0.0.1:8080.\n\
        Token: WRAPT_TOKEN, else the one `wrapt auth login` stored, else none.\n\
        Format: --format, else WRAPT_FORMAT, else table on a terminal and json otherwise.\n\n\
        Exit codes: 0 ok, 1 other failure, 2 usage or invalid request, 3 not signed in, \
        4 not found, 5 forbidden, 6 conflict, 7 rate limited."
)]
pub struct Cli {
    /// The server to talk to.
    #[arg(long, global = true, value_name = "URL")]
    pub server: Option<String>,
    /// The output format.
    #[arg(long, global = true, value_enum)]
    pub format: Option<Format>,
    /// The workspace project to scope reads to (its slug): sent as `?project=` by `search` and as
    /// the `project` argument of tools that declare one; other commands ignore it. Beats
    /// WRAPT_PROJECT. `thread start` starts in it (slug or name, case-insensitive).
    #[arg(long, global = true, value_name = "SLUG")]
    pub project: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

/// Every command. A release has no plugins (the feature `plugin-commands` is off), so its help leaves
/// their commands out. They still work with a server that has the plugin.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Sign in, sign out and check the stored token.
    #[command(subcommand)]
    Auth(Auth),
    /// Sign in (the same as `auth login`).
    Login(LoginArgs),
    /// Who the token acts as, with its scopes and limits (tool `wrapt.whoami`).
    Whoami,
    /// Resolve references into chips (tool `wrapt.get`).
    Get(RefsArgs),
    /// Reference commands.
    #[command(subcommand)]
    Refs(Refs),
    /// List the links of an entity (tool `links.list`).
    Links(LinksArgs),
    /// List and call MCP tools.
    #[command(subcommand)]
    Tools(Tools),
    /// Administrative operations (requires a PAT with harness:admin scope).
    #[command(subcommand)]
    Admin(Admin),
    /// Seed packs: starter metrics, insights and dashboards (requires a PAT with harness:admin).
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand)]
    Seed(Seed),
    /// Call a REST endpoint under the server.
    Api(ApiArgs),
    /// Search everything you may read (`GET /api/v1/search`); `--project` narrows it.
    Search(SearchArgs),
    /// Work with loops: list, show, publish, test, run, pause, resume, runs and logs.
    #[command(name = "loop", alias = "loops", subcommand)]
    Loop(LoopCommand),
    /// Threads: start, list, show, resume, suspend, finish, logs, usage and brief; connect to a
    /// thread's sandbox.
    #[command(subcommand, name = "threads", visible_alias = "thread")]
    Thread(ThreadCommand),
    /// The seat pool of Threads (admins only).
    #[command(subcommand, name = "pool", visible_alias = "pools")]
    Pool(PoolCommand),
    /// Runner profiles of Threads (admins only) and runner authors' tools (`conformance`, offline).
    #[command(subcommand, name = "runner", visible_alias = "runners")]
    Runner(RunnerCommand),
    /// Run and manage the self-host stack with Docker: up, status, logs, upgrade, down (offline,
    /// no login).
    #[command(subcommand, name = "server")]
    Server(ServerCommand),
    /// Removed: projects are managed in the app (Admin -> Projects); prints a pointer.
    #[command(name = "project", visible_alias = "projects")]
    Project(ProjectArgs),
    /// Search, read, suggest and update tasks through MCP.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand, visible_alias = "task")]
    Tasks(Tasks),
    /// Search, read, create, edit and export Notes pages.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand, visible_alias = "note")]
    Notes(Notes),
    /// List, read, create, change, revert and export whiteboards through MCP.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand, visible_alias = "board")]
    Boards(Boards),
    /// Search what was said, list and read meetings, decisions and action items.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand, visible_alias = "meeting")]
    Meetings(Meetings),
    /// Product analytics: query events and metrics, funnels, retention and the metric catalog.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand)]
    Product(Product),
    /// Revenue: MRR and the other headline figures, customers and MRR movements.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand)]
    Revenue(Revenue),
    /// Web analytics: a property's visitors, sessions and signups, its events and companies.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand)]
    Web(Web),
    /// List the acting person's Inbox through MCP.
    #[command(subcommand)]
    Inbox(Inbox),
    /// The CRM: board, companies, deals, next actions and CSV export.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand)]
    Crm(Crm),
    /// Campaigns: read, plan and change marketing campaigns through MCP.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand, visible_alias = "campaign")]
    Campaigns(Campaigns),
    /// A/B tests: experiments, results, the sample planner, flags and proposals.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand)]
    Ab(Ab),
    /// Email drafts for review: write one, list yours. Nothing is sent from here.
    #[cfg_attr(not(feature = "plugin-commands"), command(hide = true))]
    #[command(subcommand)]
    Mail(Mail),
    /// Plugin marketplaces: add (after approving the signing keys), list, refresh, remove.
    #[command(subcommand)]
    Marketplace(Marketplace),
    /// Plugins: list, plan, install, upgrade and remove, with the plan digest you approve.
    #[command(subcommand)]
    Plugin(Plugin),
}

/// `thread` subcommands.
#[derive(Debug, Subcommand)]
pub enum ThreadCommand {
    /// Open SSH, or print an OpenSSH configuration block for editors, and its helpers.
    #[command(flatten)]
    Connect(Thread),
    /// List the threads you can see.
    List(ThreadListArgs),
    /// Show one thread: status, task, repositories and pull requests.
    Show(ThreadViewArgs),
    /// Show a thread's token use and machine time.
    Usage(ThreadViewArgs),
    /// Print a thread's brief, its `CONTEXT.md` (tool `threads.get_context`); with `--format
    /// md` it is the Markdown text alone.
    Brief(BriefArgs),
    /// Start a thread.
    Start(StartArgs),
    /// Open a thread's page in the browser.
    Open(OpenArgs),
    /// Resume a suspended thread, or queue it when there is no capacity.
    Resume(ThreadViewArgs),
    /// Suspend a thread: the sandbox is detached and its seat released.
    Suspend(ThreadViewArgs),
    /// Finish a thread.
    Finish(FinishArgs),
    /// Hand a thread over to another person.
    Handover(HandoverArgs),
    /// Print a thread's events: the chat transcript, oldest first.
    Logs(ThreadLogsArgs),
}

/// Options of `thread brief`.
#[derive(Debug, Args)]
pub struct BriefArgs {
    /// The thread, for example TH-1; inside a thread, the thread the token belongs to.
    #[arg(value_name = "KEY")]
    pub key: Option<String>,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Sandbox sizes, CPUs by GiB of memory.
pub const SIZES: [&str; 4] = ["2x8", "4x16", "8x32", "16x64"];
/// The agents.
pub const AGENTS: [&str; 3] = ["claude", "codex", "opencode"];
/// Options of `thread start`.
#[derive(Debug, Args)]
pub struct StartArgs {
    /// The agent: claude (default), codex or opencode.
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(AGENTS))]
    pub agent: Option<String>,
    /// A task to start from, for example T-205.
    #[arg(long, value_name = "TASK")]
    pub task: Option<String>,
    /// An existing branch to use in every repository of the project, or a new one from each
    /// repository's base branch. The project is the global `--project` (a slug or name; the
    /// default project when absent).
    #[arg(long)]
    pub branch: Option<String>,
    /// Start a new branch from this branch instead of each repository's base branch (a repository
    /// without it starts from its base). Not with `--branch`.
    #[arg(long, value_name = "NAME")]
    pub base_branch: Option<String>,
    /// The sandbox size, CPUs by GiB: 2x8, 4x16 (default), 8x32 or 16x64.
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(SIZES))]
    pub size: Option<String>,
    /// The first message: the agent's first turn; it also names the thread.
    #[arg(short = 'm', long = "message", value_name = "MESSAGE")]
    pub message: Option<String>,
    /// A title; defaults to the task title or the first line of the goal.
    #[arg(long)]
    pub title: Option<String>,
    /// The model; the agent's default when absent.
    #[arg(long)]
    pub model: Option<String>,
    /// Ask before commands instead of running autonomously.
    #[arg(long)]
    pub ask: bool,
    /// Make the thread private to its members.
    #[arg(long)]
    pub private: bool,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// What follows the removed `project` verb; ignored.
#[derive(Debug, Args)]
pub struct ProjectArgs {
    /// Ignored: the verb only prints a pointer to Admin -> Projects.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
    pub rest: Vec<String>,
}

/// Options of `thread open`.
#[derive(Debug, Args)]
pub struct OpenArgs {
    /// The thread, for example TH-1.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// Only print the address; do not open the browser.
    #[arg(long)]
    pub print: bool,
}

/// Options of `thread finish`.
#[derive(Debug, Args)]
pub struct FinishArgs {
    /// The thread, for example TH-1.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// A result line, at most 2,000 characters.
    #[arg(long)]
    pub result: Option<String>,
    /// Finish although the workspace has uncommitted changes.
    #[arg(long)]
    pub force: bool,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `thread handover`.
#[derive(Debug, Args)]
pub struct HandoverArgs {
    /// The thread, for example TH-1.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The new owner: a handle such as @ada, or a user id.
    #[arg(long, value_name = "USER")]
    pub to: String,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `thread logs`.
#[derive(Debug, Args)]
pub struct ThreadLogsArgs {
    /// The thread, for example TH-1.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The first event, by its `seq` (default 1).
    #[arg(long, value_name = "SEQ")]
    pub from: Option<u64>,
    /// The page size, 1 to 500 (default 100).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=500))]
    pub limit: Option<u16>,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// A thread to look at.
#[derive(Debug, Args)]
pub struct ThreadViewArgs {
    /// The thread, for example TH-1.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Which threads `thread list` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ThreadGroup {
    /// Threads that are not done or failed.
    Open,
    /// Threads that are done or failed.
    Finished,
}

impl ThreadGroup {
    /// The query value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Finished => "finished",
        }
    }
}

/// Options of `thread list`.
#[derive(Debug, Args)]
pub struct ThreadListArgs {
    /// Only open or only finished threads.
    #[arg(long, value_enum)]
    pub group: Option<ThreadGroup>,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// `pool` subcommands.
#[derive(Debug, Subcommand)]
pub enum PoolCommand {
    /// List the seat buckets, with their use (admins only).
    List(PoolListArgs),
    /// Show one bucket, by id or label (admins only).
    Show(PoolShowArgs),
    /// Add a bucket and its seat secret (administrators). The secret is read from stdin or
    /// `--credential-file`, never an argument.
    Add(PoolAddArgs),
    /// Stop new leases and the probe for a bucket (administrators).
    Disable(PoolIdArgs),
    /// Make a disabled, draining or unhealthy bucket usable again (administrators).
    Enable(PoolIdArgs),
    /// No new leases for a bucket; existing ones finish (administrators).
    Drain(PoolIdArgs),
    /// Run the health probe on a bucket now (administrators).
    Check(PoolIdArgs),
    /// Replace a bucket's seat secret, read from stdin or `--credential-file` (administrators).
    Rotate(PoolRotateArgs),
}

/// Options of `runner list`.
#[derive(Debug, Args)]
pub struct RunnerListArgs {
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// A profile for `runner show`, `runner disable`.
#[derive(Debug, Args)]
pub struct RunnerNameArgs {
    /// The profile name.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `runner enable`.
#[derive(Debug, Args)]
pub struct RunnerEnableArgs {
    /// The profile name.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// Acknowledge that threads of different people share this backend.
    #[arg(long)]
    pub acknowledge: bool,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `runner add`.
#[derive(Debug, Args)]
pub struct RunnerAddArgs {
    /// Lowercase letters, digits and `-`, starting with a letter, up to 40.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// The kind of backend.
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(["docker", "k8s"]))]
    pub kind: String,
    /// A non-secret setting, `key=value`; repeat it.
    #[arg(long, value_name = "KEY=VALUE")]
    pub config: Vec<String>,
    /// A secret by reference, `setting=env:NAME`, `setting=file:NAME` or `setting=store:NAME` (a
    /// value set with `wrapt runner secret set`); repeat it. The value itself is never accepted.
    #[arg(long = "secret-ref", value_name = "SETTING=REF")]
    pub secret_ref: Vec<String>,
    /// Who may name it: `everyone` (default), `admins`, or user ids separated by commas.
    #[arg(long, value_name = "WHO")]
    pub allowed_for: Option<String>,
    /// Create it enabled.
    #[arg(long)]
    pub enable: bool,
    /// With `--enable`: acknowledge that threads of different people share this backend.
    #[arg(long)]
    pub acknowledge: bool,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// A profile for `runner secret list`.
#[derive(Debug, Args)]
pub struct RunnerSecretListArgs {
    /// The runner profile name.
    #[arg(value_name = "PROFILE")]
    pub profile: String,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `runner secret set`. The value is read from stdin or `--value-file`; it is not an
/// argument and no field of this struct holds it.
#[derive(Debug, Args)]
pub struct RunnerSecretSetArgs {
    /// The runner profile name.
    #[arg(value_name = "PROFILE")]
    pub profile: String,
    /// The secret's name, the `NAME` of `store:NAME`: a lowercase slug of up to 64 characters.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// A file holding the value; without it the value is read from stdin.
    #[arg(long, value_name = "PATH")]
    pub value_file: Option<String>,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `runner secret delete`.
#[derive(Debug, Args)]
pub struct RunnerSecretDeleteArgs {
    /// The runner profile name.
    #[arg(value_name = "PROFILE")]
    pub profile: String,
    /// The secret's name.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `runner set-default`.
#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("target").required(true).multiple(false).args(["name", "none"])))]
pub struct RunnerSetDefaultArgs {
    /// The profile to make the default.
    #[arg(value_name = "NAME")]
    pub name: Option<String>,
    /// Choose no default: threads cannot start until one is chosen.
    #[arg(long)]
    pub none: bool,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Credential kinds.
pub const CREDENTIAL_TYPES: [&str; 2] = ["claude_oauth_token", "codex_auth_json"];

/// Options of `pool show`.
#[derive(Debug, Args)]
pub struct PoolShowArgs {
    /// The bucket id or its label.
    #[arg(value_name = "BUCKET")]
    pub bucket: String,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// A bucket for a pool action.
#[derive(Debug, Args)]
pub struct PoolIdArgs {
    /// The bucket id.
    #[arg(value_name = "BUCKET_ID")]
    pub id: String,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `pool add`.
#[derive(Debug, Args)]
pub struct PoolAddArgs {
    /// A unique label, such as claude-pool-02.
    #[arg(long)]
    pub label: String,
    /// The provider.
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(["anthropic", "openai"]))]
    pub provider: String,
    /// The plan, such as "Claude Max".
    #[arg(long)]
    pub plan: Option<String>,
    /// Who may use it.
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(["personal", "org_seat", "pooled"]))]
    pub sharing: String,
    /// The holder (a user id) of a personal or org_seat bucket.
    #[arg(long, value_name = "USER_ID")]
    pub holder: Option<String>,
    /// Concurrent sessions, 1 to 20.
    #[arg(long)]
    pub slots: Option<i64>,
    /// The kind of secret; it follows the provider when absent.
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(CREDENTIAL_TYPES))]
    pub credential_type: Option<String>,
    /// A file holding the secret; without it the secret is read from stdin.
    #[arg(long, value_name = "PATH")]
    pub credential_file: Option<String>,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `pool rotate`.
#[derive(Debug, Args)]
pub struct PoolRotateArgs {
    /// The bucket id.
    #[arg(value_name = "BUCKET_ID")]
    pub id: String,
    /// The kind of secret; it follows the bucket's provider when absent.
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(CREDENTIAL_TYPES))]
    pub credential_type: Option<String>,
    /// A file holding the new secret; without it the secret is read from stdin.
    #[arg(long, value_name = "PATH")]
    pub credential_file: Option<String>,
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Options of `pool list`.
#[derive(Debug, Args)]
pub struct PoolListArgs {
    /// Print JSON whatever the format.
    #[arg(long)]
    pub json: bool,
}

/// Local terminal and editor connections to threads (ADR-0053).
#[derive(Debug, Subcommand)]
pub enum Thread {
    /// Open SSH, or print an OpenSSH configuration block for editors.
    Ssh(SshArgs),
    /// Renew an expiring SSH identity before OpenSSH loads it (`Match exec`).
    SshRefresh(ThreadKeyArgs),
    /// Carry SSH bytes over the console gateway (`ProxyCommand`).
    SshProxy(ThreadKeyArgs),
}

/// Options of `thread ssh`.
#[derive(Debug, Args)]
pub struct SshArgs {
    /// The thread, for example TH-1.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// Print the OpenSSH configuration block instead of opening SSH.
    #[arg(long)]
    pub print_config: bool,
}

/// The thread for a local SSH helper.
#[derive(Debug, Args)]
pub struct ThreadKeyArgs {
    /// The thread, for example TH-1.
    #[arg(value_name = "KEY")]
    pub key: String,
}

/// `loop` subcommands (PRD-05 §9).
#[derive(Debug, Subcommand)]
pub enum LoopCommand {
    /// List the loops you can see.
    List(ListArgs),
    /// Show a loop with its current and draft versions and its next fires.
    Show(LoopKeyArgs),
    /// List the versions of a loop, newest first.
    Versions(LoopKeyArgs),
    /// Publish the draft after reviewing the access it needs.
    Publish(PublishArgs),
    /// Start a test run: nothing is applied and nothing reaches the Inbox.
    Test(TestArgs),
    /// Start a run now.
    Run(LoopKeyArgs),
    /// Pause a loop.
    Pause(PauseArgs),
    /// Resume a paused loop.
    Resume(LoopKeyArgs),
    /// List the runs of a loop, newest first.
    Runs(RunsArgs),
    /// Print the log of a run.
    Logs(LogsArgs),
}

/// A loop key such as `L-3`.
#[derive(Debug, Args)]
pub struct LoopKeyArgs {
    /// The loop, for example L-3.
    #[arg(value_name = "L-n")]
    pub key: String,
}

/// Options of `loop list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Page size.
    #[arg(long)]
    pub limit: Option<u32>,
    /// The `next_cursor` of the previous page.
    #[arg(long)]
    pub cursor: Option<String>,
}

/// Options of `loop publish`.
#[derive(Debug, Args)]
pub struct PublishArgs {
    /// The loop, for example L-3.
    #[arg(value_name = "L-n")]
    pub key: String,
    /// Confirm the access the draft needs (without it nothing is published).
    #[arg(long)]
    pub yes: bool,
}

/// Options of `loop test`.
#[derive(Debug, Args)]
pub struct TestArgs {
    /// The loop, for example L-3.
    #[arg(value_name = "L-n")]
    pub key: String,
    /// Test the draft instead of the current version.
    #[arg(long)]
    pub draft: bool,
}

/// Options of `loop pause`.
#[derive(Debug, Args)]
pub struct PauseArgs {
    /// The loop, for example L-3.
    #[arg(value_name = "L-n")]
    pub key: String,
    /// Why, 1 to 500 characters; it is shown as the banner.
    #[arg(long)]
    pub reason: String,
    /// Also cancel the run in progress.
    #[arg(long)]
    pub cancel_running: bool,
}

/// Options of `loop runs`.
#[derive(Debug, Args)]
pub struct RunsArgs {
    /// The loop, for example L-3.
    #[arg(value_name = "L-n")]
    pub key: String,
    /// Page size.
    #[arg(long)]
    pub limit: Option<u32>,
    /// The `next_cursor` of the previous page.
    #[arg(long)]
    pub cursor: Option<String>,
}

/// Options of `loop logs`.
#[derive(Debug, Args)]
pub struct LogsArgs {
    /// The run, for example L-3/run-12.
    #[arg(value_name = "L-n/run-m")]
    pub run: String,
    /// Only entries after this sequence number.
    #[arg(long)]
    pub after_seq: Option<i64>,
    /// Most entries to return.
    #[arg(long)]
    pub limit: Option<u32>,
}

/// `auth` subcommands.
#[derive(Debug, Subcommand)]
pub enum Auth {
    /// Sign in through the browser and keep the token in the OS keychain.
    Login(LoginArgs),
    /// Delete the stored token of the server.
    Logout,
    /// Show the server and whether a token is stored (never the token).
    Status,
}

/// Options of `login`.
#[derive(Debug, Args)]
pub struct LoginArgs {
    /// Print the sign-in URL instead of opening the browser.
    #[arg(long)]
    pub no_browser: bool,
}

/// `refs` subcommands.
#[derive(Debug, Subcommand)]
pub enum Refs {
    /// Resolve references into chips (the same as `get`).
    Resolve(RefsArgs),
}

/// References such as `T-41`.
#[derive(Debug, Args)]
pub struct RefsArgs {
    /// One or more references, for example T-41 or N-7.
    #[arg(required = true, num_args = 1.., value_name = "REF")]
    pub refs: Vec<String>,
}

/// Options of `links`.
#[derive(Debug, Args)]
pub struct LinksArgs {
    /// The entity, for example T-41.
    #[arg(value_name = "REF")]
    pub reference: String,
    /// Which links.
    #[arg(long, value_enum)]
    pub direction: Option<Direction>,
    /// Only this link kind.
    #[arg(long)]
    pub kind: Option<String>,
    /// Page size, 1 to 100.
    #[arg(long)]
    pub limit: Option<u32>,
    /// The `next_cursor` of the previous page.
    #[arg(long)]
    pub cursor: Option<String>,
}

/// `tools` subcommands.
#[derive(Debug, Subcommand)]
pub enum Tools {
    /// List the tools the token may call.
    List,
    /// Call any tool.
    Call(ToolCallArgs),
}

/// Options of `tools call`.
#[derive(Debug, Args)]
pub struct ToolCallArgs {
    /// The tool, as `wrapt.whoami` or `wrapt_whoami`.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// The arguments, a JSON object.
    #[arg(long, conflicts_with = "args_file", value_name = "JSON")]
    pub args: Option<String>,
    /// A file holding the arguments.
    #[arg(long, value_name = "PATH")]
    pub args_file: Option<String>,
}

/// Options of `api`.
#[derive(Debug, Args)]
pub struct ApiArgs {
    /// GET, POST, PUT, PATCH or DELETE.
    #[arg(value_name = "METHOD")]
    pub method: String,
    /// The path, for example /api/v1/me.
    #[arg(value_name = "PATH")]
    pub path: String,
    /// The JSON body.
    #[arg(long, conflicts_with = "data_file", value_name = "JSON")]
    pub data: Option<String>,
    /// A file holding the JSON body.
    #[arg(long, value_name = "PATH")]
    pub data_file: Option<String>,
    /// An extra header, `Name: value`; repeatable.
    #[arg(long = "header", value_name = "K:V")]
    pub headers: Vec<String>,
}

/// Seed pack commands.
#[derive(Debug, Subcommand)]
pub enum Seed {
    /// Apply a seed pack: the built-in `demo`, or a directory with `pack.yaml` and optional
    /// `analytics/metrics.yaml`, `product/insights.yaml` and `product/dashboards.yaml`. Applying
    /// is idempotent: what exists is left as it is.
    Apply(SeedApplyArgs),
}

/// Options of `seed apply`.
#[derive(Debug, Args)]
pub struct SeedApplyArgs {
    /// `demo` (built in) or the path of a pack directory.
    #[arg(value_name = "PACK")]
    pub pack: String,
    /// The project that receives the insights and dashboards (slug or id).
    #[arg(long, value_name = "SLUG")]
    pub project: Option<String>,
}

/// Administrative commands.
#[derive(Debug, Subcommand)]
pub enum Admin {
    /// Search index maintenance.
    #[command(subcommand)]
    Search(AdminSearch),
    /// Privacy service administration.
    #[command(subcommand)]
    Privacy(AdminPrivacy),
}
/// Privacy administration.
#[derive(Debug, Subcommand)]
pub enum AdminPrivacy {
    /// Print the Record of Processing Activities: what each module holds, why, on what legal
    /// basis, for how long, and who enforces the retention. Markdown by default; `--format
    /// json` prints the registry document as the server sends it.
    Ropa,
}
/// Search administration.
#[derive(Debug, Subcommand)]
pub enum AdminSearch {
    /// Enqueue a bulk reindex of all kinds or the selected kinds.
    Reindex(ReindexArgs),
}
/// Backfill selection mode.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ReindexMode {
    /// Rebuild every selected kind.
    Full,
    /// Index only kinds which have never completed a backfill.
    Missing,
}
impl ReindexMode {
    /// Backfill API value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Missing => "missing",
        }
    }
}
/// Search reindex options.
#[derive(Debug, Args)]
pub struct ReindexArgs {
    /// Provider kind to rebuild; repeat for multiple kinds. Omit for all kinds.
    #[arg(long = "kind", value_name = "KIND")]
    pub kinds: Vec<String>,
    /// Whether to rebuild completed kinds.
    #[arg(long, value_enum, default_value = "full")]
    pub mode: ReindexMode,
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory as _;

    /// What Wrapt itself does. The command of a plugin does not belong here: it gets
    /// `cfg_attr(not(feature = "plugin-commands"), command(hide = true))`.
    const OWN: [&str; 19] = [
        "admin",
        "api",
        "auth",
        "get",
        "inbox",
        "links",
        "login",
        "loop",
        "marketplace",
        "plugin",
        "pool",
        "project",
        "refs",
        "runner",
        "search",
        "server",
        "threads",
        "tools",
        "whoami",
    ];

    #[test]
    fn the_help_of_a_release_lists_no_command_of_a_plugin() {
        let cli = Cli::command();
        let mut listed: Vec<_> = cli
            .get_subcommands()
            .filter(|command| !command.is_hide_set())
            .map(clap::Command::get_name)
            .collect();
        listed.sort_unstable();
        if cfg!(feature = "plugin-commands") {
            assert!(OWN.iter().all(|name| listed.contains(name)), "{listed:?}");
            assert!(listed.contains(&"tasks"), "{listed:?}");
        } else {
            assert_eq!(listed, OWN);
        }
    }
}
