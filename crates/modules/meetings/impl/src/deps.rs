//! Platform handles Meetings needs, the late cell for registrations built before the composition
//! root, and the calendar presence lookup (plan D3a).

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use wrapt_ai_api::AiService;
use wrapt_core::id::UserId;
use wrapt_core::{Clock, Ctx, Timestamp};
use wrapt_crm_api::{CrmService, MatchRequest, Matches, MeetingFeed, Participant};
use wrapt_db::{Db, Tx};
use wrapt_events::Events;
use wrapt_files_api::FilesService;
use wrapt_graph::Graph;
use wrapt_identity::Identity;
use wrapt_integrations_api::dto::{ScopeKind, Status};
use wrapt_integrations_api::{
    GoogleCalendar, GoogleMeetRecordings, GranolaNotes, IntegrationsService, ZoomRecordings,
};
use wrapt_jobs::LateJobs;
use wrapt_meetings_api::MeetingsError;
use wrapt_privacy_api::PrivacyService;
use wrapt_settings::Settings;
use wrapt_shell_api::{InboxService, ProposalService};
use wrapt_tasks_api::TasksService;

/// The Google connector's provider id (the catalog entry of SV3b).
const GOOGLE_PROVIDER: &str = "google";

/// What the calendar can say about a meeting before its note is exposed (plan D3a).
#[async_trait]
pub trait CalendarPresence: Send + Sync {
    /// The users with an active Google Calendar connection, so the calendar may still tell that
    /// an event of theirs is private. Read before a transaction opens: the lookup takes its own
    /// connection, and a job that held one while asking for a second could starve the pool.
    ///
    /// # Errors
    /// [`MeetingsError::Unavailable`] when the lookup fails.
    async fn connected_users(&self) -> Result<Vec<UserId>, MeetingsError>;

    /// Whether the calendar event is in Meetings' cache, read in the caller's transaction.
    ///
    /// # Errors
    /// [`MeetingsError::Unavailable`] when the lookup fails.
    async fn event_cached(&self, tx: &mut Tx, event_id: &str) -> Result<bool, MeetingsError>;
}

/// The production lookup (plan D3a, G6 5): a person is connected when they own an active Google
/// user connection (read through the integrations service as the system), and the event cache is
/// Meetings' own `calendar_event` table.
pub struct DbCalendarPresence {
    clock: Arc<dyn Clock>,
    integrations: Arc<dyn IntegrationsService>,
}

impl DbCalendarPresence {
    /// A lookup over the integrations service.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, integrations: Arc<dyn IntegrationsService>) -> Self {
        Self {
            clock,
            integrations,
        }
    }
}

#[async_trait]
impl CalendarPresence for DbCalendarPresence {
    async fn connected_users(&self) -> Result<Vec<UserId>, MeetingsError> {
        let cx = Ctx::system("meetings.presence", self.clock.clone());
        let connections = self
            .integrations
            .list_connections(&cx)
            .await
            .map_err(|_| MeetingsError::Unavailable)?;
        Ok(connections
            .iter()
            .filter(|c| {
                c.provider == GOOGLE_PROVIDER
                    && c.scope_kind == ScopeKind::User
                    && c.status == Status::Active
            })
            .filter_map(|c| c.owner.as_ref().map(|o| o.id))
            .collect())
    }

    async fn event_cached(&self, tx: &mut Tx, event_id: &str) -> Result<bool, MeetingsError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM meetings.calendar_event WHERE event_id = $1)",
        )
        .bind(event_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|_| MeetingsError::Unavailable)
    }
}

/// The late handle to the shell's Inbox service; the composition root binds it once. Meetings
/// uses it to end the "Connect your Google Calendar" prompt (plan G6 7).
#[derive(Clone, Default)]
pub struct InboxLink(Arc<OnceLock<Arc<dyn InboxService>>>);

impl InboxLink {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the service once. Returns whether this value was bound.
    pub fn bind(&self, inbox: Arc<dyn InboxService>) -> bool {
        self.0.set(inbox).is_ok()
    }

    pub(crate) fn get(&self) -> Option<&Arc<dyn InboxService>> {
        self.0.get()
    }
}

impl std::fmt::Debug for InboxLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboxLink")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

/// The late handle to the shell's proposal service (C8); the composition root binds it once. The
/// agents' write tools submit through it (plan D15).
#[derive(Clone, Default)]
pub struct ProposalLink(Arc<OnceLock<Arc<dyn ProposalService>>>);

impl ProposalLink {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the service once. Returns whether this value was bound.
    pub fn bind(&self, proposals: Arc<dyn ProposalService>) -> bool {
        self.0.set(proposals).is_ok()
    }

    pub(crate) fn get(&self) -> Option<&Arc<dyn ProposalService>> {
        self.0.get()
    }
}

impl std::fmt::Debug for ProposalLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProposalLink")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

/// The late handle to the CRM's matching service and its meetings feed (C6). The CRM registers
/// after Meetings, so the composition root binds both once the CRM exists; until then the CRM
/// jobs and consumers retry.
#[derive(Clone, Default)]
pub struct CrmLink(Arc<OnceLock<CrmHandles>>);

type CrmHandles = (Arc<dyn CrmService>, Arc<dyn MeetingFeed>);

impl CrmLink {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the CRM once. Returns whether this value was bound.
    pub fn bind(&self, crm: Arc<dyn CrmService>, feed: Arc<dyn MeetingFeed>) -> bool {
        self.0.set((crm, feed)).is_ok()
    }

    pub(crate) fn service(&self) -> Option<&Arc<dyn CrmService>> {
        self.0.get().map(|(s, _)| s)
    }

    pub(crate) fn feed(&self) -> Option<&Arc<dyn MeetingFeed>> {
        self.0.get().map(|(_, f)| f)
    }
}

impl std::fmt::Debug for CrmLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrmLink")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

/// The late handle to the Tasks service (C1). Tasks is an optional plugin neighbour (PL5): the
/// composition root binds the service when it exists, and every use goes through
/// [`MeetingsDeps::tasks_service`], which also asks the [`Availability`] probe.
#[derive(Clone, Default)]
pub struct TasksLink(Arc<OnceLock<Arc<dyn TasksService>>>);

impl TasksLink {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A handle bound to `tasks`.
    #[must_use]
    pub fn bound(tasks: Arc<dyn TasksService>) -> Self {
        let link = Self::default();
        link.bind(tasks);
        link
    }

    /// Binds the service once. Returns whether this value was bound.
    pub fn bind(&self, tasks: Arc<dyn TasksService>) -> bool {
        self.0.set(tasks).is_ok()
    }

    /// The service, when bound.
    #[must_use]
    pub fn get(&self) -> Option<Arc<dyn TasksService>> {
        self.0.get().cloned()
    }
}

impl std::fmt::Debug for TasksLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TasksLink")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

/// Whether the neighbours Meetings can live without are enabled right now (PL5). The composition
/// root implements it over the plugin gate; a `false` answer makes Meetings skip that neighbour
/// with a log line and never fail or retry for it.
pub trait Availability: Send + Sync {
    /// Whether the Tasks module is enabled.
    fn tasks(&self) -> bool;
    /// Whether the CRM module is enabled.
    fn crm(&self) -> bool;
    /// Whether the Tasks plugin is `purged`: its data is gone and only tombstones remain, so
    /// Meetings' purge settles its task obligations against them (PL7 Tasks). A disabled or
    /// maintenance Tasks is not purged: the obligations still wait.
    fn tasks_purged(&self) -> bool {
        false
    }
}

/// Every neighbour is available (tests and the seed).
#[derive(Debug, Clone, Copy, Default)]
pub struct AllAvailable;

impl Availability for AllAvailable {
    fn tasks(&self) -> bool {
        true
    }
    fn crm(&self) -> bool {
        true
    }
}

/// What the Directory knows about the participants of a meeting while the CRM cannot answer
/// (ADR-0126 section 11, plan DR4 task 3). The composition root implements it over the Directory
/// plugin; Meetings never reads the Directory's tables.
#[async_trait]
pub trait ParticipantDirectory: Send + Sync {
    /// Whether the Directory answers right now: the plugin is enabled and its copy of the CRM's
    /// rows is complete and clean. `false` makes Meetings wait for the CRM as before.
    async fn serves(&self, cx: &Ctx) -> bool;

    /// Links the external participants to the people and organizations the Directory already
    /// knows, by the same rules, overrides and domains the CRM applies, and creates the person of
    /// a participant at a known organization under the CRM's rules (not for a private or
    /// recruiting meeting, the workspace's own, service or disposable domains, an erased address
    /// or a meeting overridden to nobody; release R2, ADR-0126 section 5). It raises no
    /// suggestion, records no decision, and the organizations carry no relationship (those are
    /// CRM facets).
    ///
    /// # Errors
    /// [`DirectoryLinkError`].
    async fn link(
        &self,
        cx: &Ctx,
        request: MatchRequest,
    ) -> Result<DirectoryLinks, DirectoryLinkError>;

    /// Records Meetings as a source of the people the CRM matched (the CRM made or found them;
    /// Meetings asserts that it knows them, which is what a purge of the CRM keeps). Creates
    /// nothing. Idempotent. The default does nothing.
    ///
    /// # Errors
    /// [`DirectoryLinkError`].
    async fn assert_matched(
        &self,
        _cx: &Ctx,
        _emails: &[String],
    ) -> Result<(), DirectoryLinkError> {
        Ok(())
    }

    /// Creates the people of the guests no rule creates, while an administrator has the source
    /// "Meeting guests" on and for a meeting that starts after it was switched on (ADR-0126
    /// section 6). Never the workspace's own, service or disposable domains, an erased address
    /// or a meeting overridden to nobody. Somebody known gains nothing. While the source is off
    /// nothing is read. Idempotent. The default does nothing.
    ///
    /// # Errors
    /// [`DirectoryLinkError`].
    async fn create_guests(
        &self,
        _cx: &Ctx,
        _meeting: &GuestMeeting,
    ) -> Result<(), DirectoryLinkError> {
        Ok(())
    }

    /// Ends what the source wrote about an address that no meeting it takes keeps any more
    /// ([`kept_guests`](crate::kept_guests)); returns how many statements ended. What Meetings
    /// said by another rule and what other plugins say stay, and so does the person. Works while
    /// Meetings is off. The default does nothing.
    ///
    /// # Errors
    /// [`DirectoryLinkError`]; nothing ends for a meeting that could not be read.
    async fn end_unkept_guests(&self, _cx: &Ctx) -> Result<u64, DirectoryLinkError> {
        Ok(0)
    }
}

/// A matched meeting whose guests a creation source may make people of: never a private or a
/// recruiting one, nor one that was cancelled or is to be left alone.
#[derive(Debug, Clone, PartialEq)]
pub struct GuestMeeting {
    /// The key, `M-n`.
    pub meeting_ref: String,
    /// The meeting's project (ADR-0112).
    pub project: Option<uuid::Uuid>,
    /// When it starts.
    pub start: Timestamp,
    /// Its external participants with an address.
    pub guests: Vec<Participant>,
}

/// What [`ParticipantDirectory::link`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryLinks {
    /// The organizations (never a suggestion, never a relationship) and the primary one.
    pub matches: Matches,
    /// The known person of each address: `address -> (key, name)`.
    pub persons: std::collections::HashMap<String, (String, String)>,
}

/// Why the Directory could not link a meeting's participants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryLinkError {
    /// The Directory failed; the job retries.
    Unavailable,
    /// The caller may not read people and organizations.
    Forbidden,
}

/// No Directory: it never serves (tests and the seed).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDirectory;

#[async_trait]
impl ParticipantDirectory for NoDirectory {
    async fn serves(&self, _: &Ctx) -> bool {
        false
    }

    async fn link(&self, _: &Ctx, _: MatchRequest) -> Result<DirectoryLinks, DirectoryLinkError> {
        Err(DirectoryLinkError::Unavailable)
    }
}

/// Platform handles needed by Meetings; contains no composition-root dependency.
#[derive(Clone)]
pub struct MeetingsDeps {
    /// Application pool.
    pub db: Db,
    /// Graph handle, including its outbox sink.
    pub graph: Graph,
    /// Events emitted inside Meetings transactions.
    pub events: Events,
    /// User lookup and workspace configuration.
    pub identity: Identity,
    /// Runtime values and the kill switch.
    pub settings: Settings,
    /// The clock all operations and jobs use.
    pub clock: Arc<dyn Clock>,
    /// The in-product model API (`meetings.insights`, `meetings.topics`).
    pub ai: Arc<dyn AiService>,
    /// Granola note reads (system contexts only).
    pub granola: Arc<dyn GranolaNotes>,
    /// Connection health for the recorder status (statuses only).
    pub integrations: Arc<dyn IntegrationsService>,
    /// What the calendar can say (plan D3a).
    pub presence: Arc<dyn CalendarPresence>,
    /// Google Calendar reads for the series expansion (system contexts only).
    pub google: Arc<dyn GoogleCalendar>,
    /// The Inbox service, for ending a prompt (bound by the composition root).
    pub inbox: InboxLink,
    /// Tasks (C1): suggested tasks for the action items. Optional (PL5).
    pub tasks: TasksLink,
    /// Whether Tasks and the CRM are enabled now (PL5).
    pub availability: Arc<dyn Availability>,
    /// The jobs handle, bound after the registry is built.
    pub jobs: LateJobs,
    /// Files: the streaming ingest and purge of recording originals (system contexts only).
    pub files: Arc<dyn FilesService>,
    /// Privacy: consent evidence for stored recordings (used by the recording sweep).
    pub privacy: Arc<dyn PrivacyService>,
    /// Google Meet recordings in Drive (system contexts only).
    pub meet: Arc<dyn GoogleMeetRecordings>,
    /// Zoom cloud recordings (system contexts only).
    pub zoom: Arc<dyn ZoomRecordings>,
    /// The CRM's matching service and meetings feed, bound by the composition root (C6).
    pub crm: CrmLink,
    /// What the Directory knows about participants, used while the CRM cannot answer (DR4).
    pub directory: Arc<dyn ParticipantDirectory>,
    /// The shell's proposal service, bound by the composition root (C8, plan D15).
    pub proposals: ProposalLink,
    /// The projects registry's lookup: the project of a background insert and of a read
    /// (ADR-0112, PJ4).
    pub projects: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    /// The Directory's reads: whether a merge is already undone (the merge path skips one that
    /// is). `None` skips the check (demo and seed contexts apply no merge).
    pub directory_reads: Option<Arc<dyn wrapt_directory_api::DirectoryReads>>,
}

impl MeetingsDeps {
    /// Tasks, when it is bound and enabled; `None` makes the caller skip its Tasks work.
    pub(crate) fn tasks_service(&self) -> Option<Arc<dyn TasksService>> {
        if self.availability.tasks() {
            self.tasks.get()
        } else {
            None
        }
    }

    /// The CRM matching service, when bound and enabled.
    pub(crate) fn crm_service(&self) -> Option<&Arc<dyn CrmService>> {
        if self.availability.crm() {
            self.crm.service()
        } else {
            None
        }
    }

    /// The CRM meetings feed, when bound and enabled.
    pub(crate) fn crm_feed(&self) -> Option<&Arc<dyn MeetingFeed>> {
        if self.availability.crm() {
            self.crm.feed()
        } else {
            None
        }
    }
}

impl std::fmt::Debug for MeetingsDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeetingsDeps").finish_non_exhaustive()
    }
}

/// Meetings dependencies filled once by an app factory in server and worker roles, for
/// registrations that are built before the platform handles exist (consumers).
#[derive(Debug, Clone, Default)]
pub struct LateMeetings(Arc<OnceLock<MeetingsDeps>>);

impl LateMeetings {
    /// An empty cell, safe to give to consumers before app construction.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the dependencies once. Returns whether this value was installed.
    pub fn set(&self, deps: MeetingsDeps) -> bool {
        self.0.set(deps).is_ok()
    }

    pub(crate) fn get(&self) -> Option<&MeetingsDeps> {
        self.0.get()
    }
}
