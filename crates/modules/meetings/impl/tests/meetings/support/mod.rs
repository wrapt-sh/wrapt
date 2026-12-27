//! Fictional callers and real module wiring for Meetings import tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod ai;
pub mod crm;
pub mod directory;
pub mod google;
pub mod integrations;
pub mod media;
pub mod notes;
pub mod privacy;
pub mod projects;
pub mod proposals;
pub mod recordings;
pub mod tasks;

use std::collections::HashSet;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use async_trait::async_trait;
use crm::FakeCrm;
use google::{Cal, FakeCalendar, FakeInbox};
use integrations::FakeIntegrations;
use notes::{FakeNotes, NoteSpec, ts};
use recordings::{FakeFiles, FakeMeetRecordings, FakePrivacy, FakeZoom};
use serde_json::{Value, json};
use sqlx::Row;
use tasks::FakeTasks;
use uuid::Uuid;
use wrapt_ai_api::testing::ScriptedAi;
use wrapt_core::id::UserId;
use wrapt_core::principal::{
    DataClass, DataClassSet, Principal, PrincipalKind, Role, Scope, ScopeSet,
};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Schema;
use wrapt_events::{Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};
use wrapt_graph::{Graph, GraphRegistry, ModuleGraph, OutboxSink, PrefixSpec};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_integrations_api::events::{
    CONNECTION_CONNECTED, ConnectionConnectedV1, ConnectionFacts, GOOGLE_CALENDAR_EVENT_SYNCED,
    GOOGLE_CALENDAR_RESYNCED, GOOGLE_MEET_RECORDING_SYNCED, GRANOLA_NOTE_SYNCED,
    GoogleCalendarEventSyncedV1, GoogleCalendarResyncedV1, GoogleMeetRecordingSyncedV1,
    GranolaNoteSyncedV1, ZOOM_RECORDING_SYNCED, ZoomRecordingSyncedV1,
};
use wrapt_jobs::{Generation, JobRow, Jobs, LateJobs};
use wrapt_meetings::{
    AclInput, CalendarPresence, CreatedFrom, LateMeetings, MeetingsDeps, NewMeeting,
    create_meeting, meeting_acl,
};
use wrapt_meetings_api::{MeetingsError, MeetingsService};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle};
use wrapt_testkit::{TestDb, manual_clock};

pub fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

/// Presence of Google calendars, set by the test.
#[derive(Default)]
pub struct FakePresence {
    connected: AtomicBool,
    cached: Mutex<HashSet<String>>,
    pub asked: AtomicUsize,
}

impl FakePresence {
    pub fn connect(&self, on: bool) {
        self.connected.store(on, Ordering::SeqCst);
    }
    pub fn cache(&self, event: &str) {
        self.cached.lock().unwrap().insert(event.to_owned());
    }
}

#[async_trait]
impl CalendarPresence for FakePresence {
    async fn connected_users(&self) -> Result<Vec<UserId>, MeetingsError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        // "Connected" stands for every test user.
        Ok(if self.connected.load(Ordering::SeqCst) {
            (1..=50).map(user).collect()
        } else {
            Vec::new()
        })
    }
    async fn event_cached(
        &self,
        _tx: &mut wrapt_db::Tx,
        event_id: &str,
    ) -> Result<bool, MeetingsError> {
        Ok(self.cached.lock().unwrap().contains(event_id))
    }
}

/// Whether Tasks and the CRM are enabled, set by the test (PL5). Everything is on by default.
pub struct FakeAvailability {
    tasks: AtomicBool,
    crm: AtomicBool,
}

impl Default for FakeAvailability {
    fn default() -> Self {
        Self {
            tasks: AtomicBool::new(true),
            crm: AtomicBool::new(true),
        }
    }
}

impl FakeAvailability {
    pub fn set_tasks(&self, on: bool) {
        self.tasks.store(on, Ordering::SeqCst);
    }
    pub fn set_crm(&self, on: bool) {
        self.crm.store(on, Ordering::SeqCst);
    }
}

impl wrapt_meetings::Availability for FakeAvailability {
    fn tasks(&self) -> bool {
        self.tasks.load(Ordering::SeqCst)
    }
    fn crm(&self) -> bool {
        self.crm.load(Ordering::SeqCst)
    }
}

/// The few handles a hook running inside a fetch needs.
#[derive(Clone)]
pub struct Handles {
    pub events: Events,
    pub db: wrapt_db::Db,
    pub clock: Arc<ManualClock>,
}

impl Handles {
    pub async fn emit_synced_at(&self, note_id: &str, updated_at: Timestamp) {
        let payload = GranolaNoteSyncedV1 {
            connection_id: Uuid::from_u128(7),
            note_id: note_id.to_owned(),
            created_at: ts("2026-10-20T09:00:00Z"),
            updated_at,
            deleted_at: None,
        };
        let cx = Ctx::system("meetings.tests", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&self.db, Schema::new("integrations"), &cx)
            .await
            .unwrap();
        let subject = Subject {
            reference: format!("granola:note:{}", note_id.to_lowercase())
                .parse()
                .unwrap(),
            id: Uuid::now_v7(),
            version: None,
        };
        self.events
            .emit(
                &mut tx,
                EventDraft::new(
                    GRANOLA_NOTE_SYNCED,
                    subject,
                    &payload,
                    wrapt_events::AclSnapshot::org(),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn drain_events(&self) {
        wrapt_testkit::events::drain(&self.events, &self.db)
            .await
            .unwrap();
    }
}

pub struct Fx {
    pub test: TestDb,
    pub graph: Graph,
    pub events: Events,
    pub clock: Arc<ManualClock>,
    pub deps: MeetingsDeps,
    pub jobs: Jobs,
    pub notes: Arc<FakeNotes>,
    pub presence: Arc<FakePresence>,
    pub identity: Identity,
    pub ai: Arc<ScriptedAi>,
    pub hold: Arc<ai::HoldAi>,
    pub tasks: Arc<FakeTasks>,
    pub integrations: Arc<FakeIntegrations>,
    pub google: Arc<FakeCalendar>,
    pub inbox: Arc<FakeInbox>,
    pub meet: Arc<FakeMeetRecordings>,
    pub zoom: Arc<FakeZoom>,
    pub files: Arc<FakeFiles>,
    pub privacy: Arc<FakePrivacy>,
    pub crm: Arc<FakeCrm>,
    pub directory: Arc<directory::FakeDirectory>,
    pub proposals: Arc<proposals::FakeProposals>,
    pub projects: Arc<projects::FakeProjects>,
    pub availability: Arc<FakeAvailability>,
    pub svc: Arc<dyn MeetingsService>,
}

fn integrations_events() -> ModuleEvents {
    // The importer's input event, registered the way the integrations service does it; the
    // integrations implementation crate is not a dependency of a module (arch-check).
    ModuleEvents {
        schema: Schema::new("integrations"),
        module: "integrations",
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(GRANOLA_NOTE_SYNCED).version::<GranolaNoteSyncedV1>(1),
            EventSpec::new(GOOGLE_CALENDAR_EVENT_SYNCED).version::<GoogleCalendarEventSyncedV1>(1),
            EventSpec::new(GOOGLE_CALENDAR_RESYNCED).version::<GoogleCalendarResyncedV1>(1),
            EventSpec::new(CONNECTION_CONNECTED).version::<ConnectionConnectedV1>(1),
            EventSpec::new(GOOGLE_MEET_RECORDING_SYNCED).version::<GoogleMeetRecordingSyncedV1>(1),
            EventSpec::new(ZOOM_RECORDING_SYNCED).version::<ZoomRecordingSyncedV1>(1),
        ],
        describer: None,
    }
}

/// The registry's archive event, registered the way the projects service does it.
fn projects_events() -> ModuleEvents {
    ModuleEvents {
        schema: Schema::new("projects"),
        module: "projects",
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(wrapt_projects_api::events::PROJECT_ARCHIVED)
                .version::<wrapt_projects_api::events::ProjectArchivedV1>(1),
        ],
        describer: None,
    }
}

/// The CRM's two domain events, registered the way the CRM does it.
fn crm_events() -> ModuleEvents {
    use wrapt_crm_api::{
        CompanyCreatedV1, CompanyDomainAddedV1, CompanyDomainRemovedV1, CompanyMergedV1,
        PersonMergedV1,
    };
    ModuleEvents {
        schema: Schema::new("crm"),
        module: "crm",
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("crm.company.created").version::<CompanyCreatedV1>(1),
            EventSpec::new("crm.company.domain_added").version::<CompanyDomainAddedV1>(1),
            EventSpec::new("crm.company.domain_removed").version::<CompanyDomainRemovedV1>(1),
            EventSpec::new("crm.company.merged").version::<CompanyMergedV1>(1),
            EventSpec::new("crm.person.merged").version::<PersonMergedV1>(1),
        ],
        describer: None,
    }
}

/// The Directory's merge events, registered the way the Directory does it (a module does not
/// depend on another module's implementation crate).
fn directory_events() -> ModuleEvents {
    use wrapt_directory_api::EntityMergedV1;
    ModuleEvents {
        schema: Schema::new("directory"),
        module: "directory",
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("directory.person.merged").version::<EntityMergedV1>(1),
            EventSpec::new("directory.organization.merged").version::<EntityMergedV1>(1),
        ],
        describer: None,
    }
}

/// Tasks' two suggestion events, registered the way the Tasks module does it (a module does not
/// depend on another module's implementation crate).
fn tasks_events() -> ModuleEvents {
    use wrapt_tasks_api::{SuggestionAcceptedV1, SuggestionDismissedV1};
    ModuleEvents {
        schema: Schema::new("tasks"),
        module: "tasks",
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("tasks.task.suggestion_accepted").version::<SuggestionAcceptedV1>(1),
            EventSpec::new("tasks.task.suggestion_dismissed").version::<SuggestionDismissedV1>(1),
            EventSpec::new("tasks.task.status_changed")
                .version::<wrapt_tasks_api::TaskStatusChangedV1>(1),
            EventSpec::new("tasks.task.restored").version::<wrapt_tasks_api::TaskRestoredV1>(1),
        ],
        describer: None,
    }
}

impl Fx {
    /// Emits a Tasks event about `task` (`T-n`, id) as a person.
    pub async fn emit_task_event(&self, kind: &str, key: &str, task: Uuid, payload: Value) {
        self.emit_task_event_at(kind, key, task, payload, None)
            .await;
    }

    /// As [`emit_task_event`](Self::emit_task_event), with the task's version after the change
    /// (`subject.version`).
    pub async fn emit_task_event_at(
        &self,
        kind: &str,
        key: &str,
        task: Uuid,
        payload: Value,
        version: Option<i64>,
    ) {
        let cx = Ctx::system("meetings.tests", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, Schema::new("tasks"), &cx)
            .await
            .unwrap();
        let subject = Subject {
            reference: key.parse().unwrap(),
            id: task,
            version: version.map(|v| v.try_into().unwrap()),
        };
        self.events
            .emit(
                &mut tx,
                EventDraft::new(kind, subject, &payload, wrapt_events::AclSnapshot::org()).unwrap(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn new() -> Self {
        Self::build(false).await
    }

    /// As [`new`](Self::new), with the production presence lookup: connections come from the
    /// fake integrations service and the event cache from Meetings' table (plan G6 5).
    pub async fn calendar() -> Self {
        Self::build(true).await
    }

    async fn build(real_presence: bool) -> Self {
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let mut config = IdentityConfig::new("https://wrapt.example".parse().unwrap());
        config.workspace_domains = vec!["wrapt.example".to_owned()];
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            config,
            &RuntimeEnv {
                env_name: "development".into(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        // As the application wires it: the resolver and Pass A look people up inside their
        // transactions.
        identity.set_lookup_db(wrapt_db::Db::from_pool(
            wrapt_db::Db::pool_options(2, std::time::Duration::from_secs(2))
                .connect_lazy_with(test.connect_options()),
            test.db().statement_timeout(),
        ));
        let people = [
            (1, "ada@wrapt.example", "@ada", "Ada Example"),
            (2, "ben@wrapt.example", "@ben", "Ben Example"),
            (3, "cleo@wrapt.example", "@cleo", "Cleo Example"),
            (4, "dev@wrapt.example", "@dev", "Dev Example"),
        ];
        let seeds: Vec<_> = people
            .iter()
            .map(|(n, email, handle, name)| SeedUser {
                id: user(*n),
                email,
                handle,
                display_name: name,
                role: Role::Member,
            })
            .collect();
        identity.seed_users(&seeds).await.unwrap();
        identity
            .seed_users(&[SeedUser {
                id: user(5),
                email: "gina@partner.example",
                handle: "@gina",
                display_name: "Gina Example",
                role: Role::Guest,
            }])
            .await
            .unwrap();
        let late = LateMeetings::new();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_meetings::module_events())
            .module(integrations_events())
            .module(tasks_events())
            .module(crm_events())
            .module(directory_events())
            .module(projects_events())
            .consumer(wrapt_meetings::project_archived_consumer(late.clone()))
            .consumer(wrapt_meetings::task_state_consumer(late.clone()))
            .consumer(wrapt_meetings::crm_feed_consumer(late.clone()))
            .consumer(wrapt_meetings::crm_domain_consumer(late.clone()))
            .consumer(wrapt_meetings::crm_merged_consumer(late.clone()))
            .consumer(wrapt_meetings::import_consumer(late.clone()))
            .consumer(wrapt_meetings::calendar_ingest_consumer(late.clone()))
            .consumer(wrapt_meetings::calendar_connected_consumer(late.clone()))
            .consumer(wrapt_meetings::recording_ingest_consumer(late.clone()))
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_meetings::module_graph())
                .module(crm_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("meetings.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_meetings::settings()
                    .into_iter()
                    .map(|s| ("meetings".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let notes = Arc::new(FakeNotes::default());
        let presence = Arc::new(FakePresence::default());
        let ai = Arc::new(ScriptedAi::new());
        let hold = Arc::new(ai::HoldAi::new(ai.clone()));
        let tasks = FakeTasks::new();
        let integrations = Arc::new(FakeIntegrations::default());
        let google = Arc::new(FakeCalendar::default());
        let inbox = Arc::new(FakeInbox::default());
        let meet = Arc::new(FakeMeetRecordings::default());
        let zoom = Arc::new(FakeZoom::default());
        let files = Arc::new(FakeFiles::default());
        let privacy = Arc::new(FakePrivacy::default());
        let inbox_link = wrapt_meetings::InboxLink::new();
        inbox_link.bind(inbox.clone());
        let presence_dyn: Arc<dyn CalendarPresence> = if real_presence {
            Arc::new(wrapt_meetings::DbCalendarPresence::new(
                clock.clone(),
                integrations.clone(),
            ))
        } else {
            presence.clone()
        };
        let late_jobs = LateJobs::new();
        let crm = Arc::new(FakeCrm::default());
        let directory = Arc::new(directory::FakeDirectory::default());
        let crm_link = wrapt_meetings::CrmLink::new();
        crm_link.bind(crm.clone(), crm.clone());
        let proposals = Arc::new(proposals::FakeProposals::default());
        let proposal_link = wrapt_meetings::ProposalLink::new();
        proposal_link.bind(proposals.clone());
        let projects = Arc::new(projects::FakeProjects::default());
        let availability = Arc::new(FakeAvailability::default());
        let deps = MeetingsDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            events: events.clone(),
            identity: identity.clone(),
            settings,
            clock: clock.clone(),
            ai: hold.clone(),
            granola: notes.clone(),
            integrations: integrations.clone(),
            presence: presence_dyn,
            google: google.clone(),
            inbox: inbox_link,
            tasks: wrapt_meetings::TasksLink::bound(tasks.clone()),
            availability: availability.clone(),
            jobs: late_jobs.clone(),
            files: files.clone(),
            privacy: privacy.clone(),
            meet: meet.clone(),
            zoom: zoom.clone(),
            crm: crm_link,
            directory: directory.clone(),
            proposals: proposal_link,
            projects: projects.clone(),
            directory_reads: None,
        };
        late.set(deps.clone());
        let svc = wrapt_meetings::service(deps.clone());
        let (import_spec, import) = wrapt_meetings::import_job(deps.clone());
        let (classify_spec, classify) = wrapt_meetings::classify_job(deps.clone());
        let (restrict_spec, restrict) = wrapt_meetings::restrict_job(deps.clone());
        let (cal_spec, cal_job) = wrapt_meetings::calendar_event_job(deps.clone());
        let (expand_spec, expand_job) = wrapt_meetings::expand_series_job(deps.clone());
        let (horizon_spec, horizon_job) = wrapt_meetings::series_horizon_job(deps.clone());
        let (held_spec, held_job) = wrapt_meetings::held_job(deps.clone());
        let (fetch_spec, fetch_job) = wrapt_meetings::fetch_recording_job(deps.clone());
        let (package_spec, package_job) = wrapt_meetings::package_recording_job(deps.clone());
        let (sweep_spec, sweep_job) = wrapt_meetings::recordings_sweep_job(deps.clone());
        let (reconnect_spec, reconnect_job) = wrapt_meetings::reconnect_google_job(deps.clone());
        let (crm_match_spec, crm_match) = wrapt_meetings::crm_match_job(deps.clone());
        let (crm_rematch_spec, crm_rematch) = wrapt_meetings::crm_rematch_job(deps.clone());
        let (crm_sweep_spec, crm_sweep) = wrapt_meetings::crm_sweep_job(deps.clone());
        let (crm_domain_spec, crm_domain) = wrapt_meetings::rematch_domain_job(deps.clone());
        let (crm_merged_spec, crm_merged) = wrapt_meetings::crm_merged_job(deps.clone());
        let (zoom_host_spec, zoom_host) = wrapt_meetings::zoom_host_job(deps.clone());
        let (revoke_spec, revoke) = wrapt_meetings::revoke_media_job(deps.clone());
        let (backfill_spec, backfill) = wrapt_meetings::task_status_backfill_job(deps.clone());
        let (pbackfill_spec, pbackfill) = wrapt_meetings::project_backfill_job(deps.clone());
        let (shared_spec, shared_sync) = wrapt_meetings::shared_projects_sync_job(deps.clone());
        let jobs = Jobs::builder(clock.clone())
            .job_kind(shared_spec, shared_sync)
            .job_kind(crm_match_spec, crm_match)
            .job_kind(crm_rematch_spec, crm_rematch)
            .job_kind(crm_sweep_spec, crm_sweep)
            .job_kind(crm_domain_spec, crm_domain)
            .job_kind(crm_merged_spec, crm_merged)
            .job_kind(zoom_host_spec, zoom_host)
            .job_kind(revoke_spec, revoke)
            .job_kind(backfill_spec, backfill)
            .job_kind(pbackfill_spec, pbackfill)
            .job_kind(cal_spec, cal_job)
            .job_kind(expand_spec, expand_job)
            .job_kind(horizon_spec, horizon_job)
            .job_kind(held_spec, held_job)
            .job_kind(fetch_spec, fetch_job)
            .job_kind(package_spec, package_job)
            .job_kind(sweep_spec, sweep_job)
            .job_kind(reconnect_spec, reconnect_job)
            .job_kind(import_spec, import)
            .job_kind(classify_spec, classify)
            .job_kind(restrict_spec, restrict)
            .workflow_registration(wrapt_meetings::process_workflow(deps.clone()))
            .build()
            .unwrap();
        jobs.sync(test.db(), &cx, Generation(1)).await.unwrap();
        late_jobs.bind(&jobs);
        Self {
            test,
            graph,
            events,
            clock,
            deps,
            jobs,
            notes,
            presence,
            identity,
            ai,
            hold,
            tasks,
            integrations,
            google,
            inbox,
            meet,
            zoom,
            files,
            privacy,
            crm,
            directory,
            proposals,
            projects,
            availability,
            svc,
        }
    }

    /// A browser session of user `n`.
    pub fn session(&self, n: u128, role: Role) -> Ctx {
        self.session_with(n, role, &[])
    }

    /// A browser session of user `n` holding data classes.
    pub fn session_with(&self, n: u128, role: Role, classes: &[DataClass]) -> Ctx {
        let principal = Principal::new(user(n), role, PrincipalKind::Session)
            .with_data_classes(classes.iter().copied().collect::<DataClassSet>());
        Ctx::builder(
            wrapt_core::Actor::User { user_id: user(n) },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    /// An agent acting for user `n` with `scopes` (such as `meetings:read`, `dc:recordings.private`).
    pub fn agent(&self, n: u128, scopes: &[&str], classes: &[DataClass]) -> Ctx {
        let set: ScopeSet = scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect();
        let principal = Principal::new(user(n), Role::Member, PrincipalKind::Agent)
            .with_scopes(set)
            .with_data_classes(classes.iter().copied().collect::<DataClassSet>());
        Ctx::builder(
            wrapt_core::Actor::User { user_id: user(n) },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    /// A meeting that exists only on the calendar: restricted to Ada (its owner), awaiting notes.
    pub async fn calendar_meeting(&self, title: &str, start: &str) -> Uuid {
        self.calendar_meeting_for(title, start, None).await
    }

    /// As [`calendar_meeting`](Self::calendar_meeting), for the calendar event `event`: a note of
    /// that event lands on this meeting.
    pub async fn calendar_meeting_for(
        &self,
        title: &str,
        start: &str,
        event: Option<&str>,
    ) -> Uuid {
        let cx = self.cx();
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, Schema::new("meetings"), &cx)
            .await
            .unwrap();
        let acl = meeting_acl(&AclInput {
            has_content: false,
            has_media: false,
            classified: true,
            private: false,
            participants: vec![user(1)],
            owner: Some(user(1)),
        });
        let (id, _) = create_meeting(
            &self.graph,
            &mut tx,
            &cx,
            NewMeeting {
                title: title.to_owned(),
                created_from: CreatedFrom::Calendar,
                source_event_id: event.map(str::to_owned),
                acl,
                project_id: None,
            },
        )
        .await
        .unwrap();
        let start: Timestamp = start.parse().unwrap();
        sqlx::query(
            "UPDATE meetings.meeting SET scheduled_start = $2, \
               scheduled_end = $2 + interval '30 minutes', owner_user_id = $3 WHERE id = $1",
        )
        .bind(id.as_uuid())
        .bind(start)
        .bind(user(1).as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id.as_uuid()
    }

    pub async fn add_participant(
        &self,
        meeting: Uuid,
        name: &str,
        email: &str,
        user_number: Option<u128>,
        internal: bool,
    ) {
        sqlx::query(
            "INSERT INTO meetings.participant (id, meeting_id, display_name, email, user_id, internal, role) \
             VALUES ($1, $2, $3, $4, $5, $6, 'invitee')",
        )
        .bind(Uuid::now_v7())
        .bind(meeting)
        .bind(name)
        .bind(email)
        .bind(user_number.map(|n| user(n).as_uuid()))
        .bind(internal)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    pub fn cx(&self) -> Ctx {
        Ctx::system("meetings.tests", self.clock.clone())
    }

    /// Emits `integrations.granola_note.synced` for the fake's current copy of the note.
    pub async fn emit_synced(&self, note_id: &str) {
        let Some(note) = self.notes.get(note_id) else {
            panic!("the fake holds no note {note_id}")
        };
        self.emit_synced_at(note_id, note.updated_at).await;
    }

    pub fn handles(&self) -> Handles {
        Handles {
            events: self.events.clone(),
            db: self.test.db().clone(),
            clock: self.clock.clone(),
        }
    }

    pub async fn emit_synced_at(&self, note_id: &str, updated_at: Timestamp) {
        self.handles().emit_synced_at(note_id, updated_at).await;
    }

    pub async fn drain_events(&self) {
        self.handles().drain_events().await;
    }

    /// Runs the retention rules once at their default windows with the entities now held in the
    /// fake privacy service, purging at most `batch` meetings; returns how many meetings'
    /// content was purged.
    pub async fn expire_batch(&self, batch: i64) -> u32 {
        let mut cutoffs = self.cutoffs();
        cutoffs.holds = wrapt_privacy_api::LegalHolds::new(
            self.privacy.held_ids.lock().unwrap().iter().copied(),
        );
        let done = wrapt_meetings::expire_with(&self.deps, &self.cx(), &cutoffs, batch)
            .await
            .unwrap();
        u32::try_from(done.meetings_total()).unwrap()
    }

    /// Runs the retention rules once with the given cutoffs and the entities now held in the
    /// fake privacy service; returns what was purged.
    pub async fn expire_with(
        &self,
        mut cutoffs: wrapt_privacy_api::Cutoffs,
    ) -> wrapt_meetings::Expired {
        cutoffs.holds = wrapt_privacy_api::LegalHolds::new(
            self.privacy.held_ids.lock().unwrap().iter().copied(),
        );
        wrapt_meetings::expire_with(&self.deps, &self.cx(), &cutoffs, 200)
            .await
            .unwrap()
    }

    /// The cutoffs the sweeper would hand over at the rule defaults, now.
    pub fn cutoffs(&self) -> wrapt_privacy_api::Cutoffs {
        wrapt_meetings::default_cutoffs(self.now(), wrapt_privacy_api::LegalHolds::empty())
    }

    pub async fn drain_jobs(&self) -> DrainReport {
        drain_until_idle(
            &self.jobs,
            self.test.db(),
            DrainOptions::new().with_clock(self.clock.clone()),
        )
        .await
        .unwrap()
    }

    /// One pass of the worker without moving the clock (snoozed jobs stay pending).
    pub async fn drain_jobs_now(&self) -> DrainReport {
        drain_until_idle(&self.jobs, self.test.db(), DrainOptions::new())
            .await
            .unwrap()
    }

    pub async fn set_setting(&self, key: &str, value: Value) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, $4) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(key)
            .bind(value)
            .bind(json!({"type": "user", "user_id": user(1)}))
            .bind(self.clock.now())
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    /// Event, consumer and jobs, as production runs them.
    pub async fn sync(&self, note_id: &str) -> DrainReport {
        self.emit_synced(note_id).await;
        self.drain_events().await;
        self.drain_jobs().await
    }

    pub async fn jobs_of(&self, kind: &str) -> Vec<JobRow> {
        wrapt_testkit::jobs::jobs_of_kind(&self.jobs, self.test.db(), kind)
            .await
            .unwrap()
    }

    pub async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM meetings.{table}"
        )))
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// A follow-up draft row, as an accepted `meetings.add_draft` proposal leaves it.
    pub async fn insert_draft(&self, meeting: Uuid, title: &str, body: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO meetings.meeting_draft \
               (id, meeting_id, title, body_md, proposal_id, created_by, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, now())",
        )
        .bind(id)
        .bind(meeting)
        .bind(title)
        .bind(body)
        .bind(Uuid::now_v7())
        .bind(user(2).as_uuid())
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }

    pub async fn meeting_for_event(&self, event: &str) -> Option<Uuid> {
        sqlx::query_scalar("SELECT id FROM meetings.meeting WHERE source_event_id = $1")
            .bind(event)
            .fetch_optional(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn meeting_of_note(&self, note: &str) -> Uuid {
        sqlx::query_scalar("SELECT meeting_id FROM meetings.capture WHERE provider_ref = lower($1)")
            .bind(note)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn meeting(&self, id: Uuid) -> sqlx::postgres::PgRow {
        sqlx::query("SELECT * FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn graph_acl(&self, id: Uuid) -> (String, Vec<Uuid>, Option<String>) {
        let row = sqlx::query(
            "SELECT visibility, acl_principals, data_class FROM graph.entity WHERE id = $1",
        )
        .bind(id)
        .fetch_one(self.test.admin())
        .await
        .unwrap();
        (
            row.get("visibility"),
            row.get("acl_principals"),
            row.get("data_class"),
        )
    }

    pub async fn outbox(&self, kind: &str) -> Vec<Value> {
        sqlx::query_scalar("SELECT payload FROM events.outbox WHERE type = $1 ORDER BY id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn outbox_rows(&self, kind: &str) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM events.outbox WHERE type = $1 ORDER BY id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn gate(&self, on: bool) {
        let value = json!({"all": on, "groups": [], "users": [], "percentage": 0});
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('meetings.enabled', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(value)
            .bind(json!({"type": "user", "user_id": user(1)}))
            .bind(self.clock.now())
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    /// As [`put_and_sync`](Self::put_and_sync) without moving the clock: delayed jobs (the
    /// classify job) stay pending.
    pub async fn put_and_sync_now(&self, spec: &NoteSpec) -> DrainReport {
        self.notes.put(spec.build());
        self.emit_synced(spec.id).await;
        self.drain_events().await;
        self.drain_jobs_now().await
    }

    pub async fn put_and_sync(&self, spec: &NoteSpec) -> DrainReport {
        self.notes.put(spec.build());
        self.sync(spec.id).await
    }

    // ---- Google Calendar (plan G6) ----------------------------------------------------------

    /// Emits `integrations.google_calendar_event.synced` for `cal` (not drained).
    pub async fn emit_cal(&self, cal: &Cal) {
        self.emit_cal_listing(cal, None).await;
    }

    pub async fn emit_cal_listing(&self, cal: &Cal, listing: Option<Uuid>) {
        self.emit_integration(
            GOOGLE_CALENDAR_EVENT_SYNCED,
            &format!(
                "google:sub{}:event:{}",
                cal.owner,
                cal.id
                    .replace('_', "-")
                    .chars()
                    .take(100)
                    .collect::<String>()
            ),
            &cal.payload(listing),
        )
        .await;
    }

    pub async fn emit_resynced(&self, owner: u128, listing: Uuid, window_start: &str) {
        self.emit_integration(
            GOOGLE_CALENDAR_RESYNCED,
            &format!("google:sub{owner}:calendar:primary"),
            &google::resynced(owner, listing, window_start),
        )
        .await;
    }

    pub async fn emit_connected(&self, owner: u128) {
        let _ = owner;
        self.emit_integration(
            CONNECTION_CONNECTED,
            &format!("google:sub{owner}:connection:primary"),
            &ConnectionConnectedV1 {
                connection: ConnectionFacts {
                    connection_id: google::connection_of(owner),
                    provider: "google".to_owned(),
                    scope_kind: wrapt_integrations_api::ScopeKind::User,
                    display_name: "Fictional account".to_owned(),
                },
            },
        )
        .await;
    }

    async fn emit_integration(&self, kind: &str, reference: &str, payload: &impl serde::Serialize) {
        let cx = Ctx::system("meetings.tests", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, Schema::new("integrations"), &cx)
            .await
            .unwrap();
        let subject = Subject {
            reference: reference.parse().unwrap(),
            id: Uuid::now_v7(),
            version: None,
        };
        self.events
            .emit(
                &mut tx,
                EventDraft::new(kind, subject, payload, wrapt_events::AclSnapshot::org()).unwrap(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// A calendar event as production runs it: event, consumer, jobs (the clock does not move).
    pub async fn cal(&self, cal: &Cal) -> DrainReport {
        self.emit_cal(cal).await;
        self.drain_events().await;
        self.drain_jobs_now().await
    }

    /// Emits a CRM domain event about company `C-1`: `crm.company.domain_added` or
    /// `crm.company.domain_removed` (not drained).
    pub async fn emit_crm_domain(&self, added: bool, domain: &str) {
        let cx = Ctx::system("meetings.tests", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, Schema::new("crm"), &cx)
            .await
            .unwrap();
        let subject = Subject {
            reference: "C-1".parse().unwrap(),
            id: Uuid::from_u128(0xc1),
            version: None,
        };
        let draft = if added {
            EventDraft::new(
                "crm.company.domain_added",
                subject,
                &wrapt_crm_api::CompanyDomainAddedV1 {
                    domain: domain.to_owned(),
                    primary: false,
                },
                wrapt_events::AclSnapshot::org(),
            )
        } else {
            EventDraft::new(
                "crm.company.domain_removed",
                subject,
                &wrapt_crm_api::CompanyDomainRemovedV1 {
                    domain: domain.to_owned(),
                },
                wrapt_events::AclSnapshot::org(),
            )
        };
        self.events.emit(&mut tx, draft.unwrap()).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Emits a Directory merge event (`directory.organization.merged` or
    /// `directory.person.merged`, ADR-0126 section 8) about the surviving record `subject_ref`
    /// (not drained).
    pub async fn emit_directory_merged(
        &self,
        event_type: &'static str,
        subject_ref: &str,
        payload: Value,
    ) {
        let cx = Ctx::system("meetings.tests", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, Schema::new("directory"), &cx)
            .await
            .unwrap();
        let subject = Subject {
            reference: subject_ref.parse().unwrap(),
            id: Uuid::from_u128(0xc7),
            version: None,
        };
        self.events
            .emit(
                &mut tx,
                EventDraft::new(
                    event_type,
                    subject,
                    &payload,
                    wrapt_events::AclSnapshot::org(),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Emits `meetings.meeting.updated` about meeting `id` (not drained): a trigger for the
    /// consumers that read the meeting afresh.
    pub async fn emit_meeting_updated(&self, id: Uuid) {
        let number: i64 = sqlx::query_scalar("SELECT number FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(self.test.admin())
            .await
            .unwrap();
        let cx = Ctx::system("meetings.tests", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, Schema::new("meetings"), &cx)
            .await
            .unwrap();
        let payload = wrapt_meetings_api::events::MeetingUpdatedV1 {
            meeting_id: id,
            meeting: format!("M-{number}"),
            fields: vec!["title".to_owned()],
            kind: wrapt_meetings_api::MeetingKind::External,
            category: wrapt_meetings_api::MeetingCategory::Unknown.into(),
            visibility: wrapt_meetings_api::MeetingVisibility::Standard,
            title: None,
            evidence: None,
        };
        let subject = Subject {
            reference: format!("M-{number}").parse().unwrap(),
            id,
            version: None,
        };
        self.events
            .emit(
                &mut tx,
                EventDraft::new(
                    wrapt_meetings_api::events::MEETING_UPDATED,
                    subject,
                    &payload,
                    wrapt_events::AclSnapshot::org(),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Events, then jobs, until nothing moves (the clock does not).
    pub async fn settle(&self) {
        for _ in 0..4 {
            self.drain_events().await;
            self.drain_jobs_now().await;
        }
    }

    /// Emits `crm.company.created` about company `C-1` with `domains` (not drained).
    pub async fn emit_crm_created(&self, domains: &[&str]) {
        let cx = Ctx::system("meetings.tests", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, Schema::new("crm"), &cx)
            .await
            .unwrap();
        let subject = Subject {
            reference: "C-1".parse().unwrap(),
            id: Uuid::from_u128(0xc1),
            version: None,
        };
        let payload: wrapt_crm_api::CompanyCreatedV1 = serde_json::from_value(json!({
            "number": 1, "name": "Northwind Traders", "status": "active", "origin": "manual",
            "domains": domains, "custom": {}
        }))
        .unwrap();
        self.events
            .emit(
                &mut tx,
                EventDraft::new(
                    "crm.company.created",
                    subject,
                    &payload,
                    wrapt_events::AclSnapshot::org(),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn enqueue(&self, kind: &str, args: Value) {
        let cx = self.cx();
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, Schema::new("meetings"), &cx)
            .await
            .unwrap();
        self.jobs
            .enqueue(&mut tx, wrapt_jobs::JobDraft::new(kind, &args))
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Runs the calendar-evidence job for `held` once.
    pub async fn run_held(&self) {
        self.enqueue(wrapt_meetings::HELD_KIND, json!({})).await;
        self.drain_jobs_now().await;
    }

    /// Live (not merged) meetings.
    pub async fn live_meetings(&self) -> Vec<Uuid> {
        sqlx::query_scalar(
            "SELECT id FROM meetings.meeting WHERE merged_into IS NULL AND deleted_at IS NULL ORDER BY number",
        )
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn meeting_of_calendar_event(&self, owner: u128, event: &str) -> Option<Uuid> {
        sqlx::query_scalar(
            "SELECT l.meeting_id FROM meetings.calendar_event_link l \
             JOIN meetings.calendar_event e ON e.id = l.calendar_event_id \
             WHERE e.owner_user_id = $1 AND e.event_id = $2",
        )
        .bind(user(owner).as_uuid())
        .bind(event)
        .fetch_optional(self.test.admin())
        .await
        .unwrap()
    }
}

/// The CRM's company and person prefixes, so the graph resolves `C-n` and `P-n` (a test double of
/// `wrapt_crm::module_graph`; the entities themselves are inserted by the tests).
fn crm_graph() -> ModuleGraph {
    ModuleGraph {
        schema: Schema::new("crm"),
        module: "crm",
        prefixes: &[
            PrefixSpec {
                prefix: wrapt_crm_api::COMPANY,
                module: "crm",
                entity_type: "company",
                children: &[],
                autodetect: false,
                route: "/crm/companies/{key}",
                previous_owner: None,
            },
            PrefixSpec {
                prefix: wrapt_crm_api::PERSON,
                module: "crm",
                entity_type: "person",
                children: &[],
                autodetect: false,
                route: "/crm/people/{key}",
                previous_owner: None,
            },
        ],
        namespaces: &[],
        link_kinds: &[],
    }
}

impl Fx {
    /// A CRM graph entity (`prefix` is `C` or `P`), live or merged into `merged_into`.
    pub async fn crm_entity(
        &self,
        id: Uuid,
        prefix: &str,
        number: i64,
        title: &str,
        merged_into: Option<Uuid>,
    ) {
        let kind = if prefix == "C" { "company" } else { "person" };
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, \
               state, merged_into) \
             VALUES ($1, $2, $3, 'crm', $4, $5, 'org', $6, $7)",
        )
        .bind(id)
        .bind(prefix)
        .bind(number)
        .bind(kind)
        .bind(if merged_into.is_some() { "" } else { title })
        .bind(if merged_into.is_some() {
            "merged"
        } else {
            "active"
        })
        .bind(merged_into)
        .execute(self.test.admin())
        .await
        .unwrap();
    }
}
