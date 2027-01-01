//! Which program must run now, and starting it again when it stopped.
//!
//! One keeper looks after one plugin. It wakes when the plugin's state changes, when the program
//! ends and when somebody needs the program of a plugin that is off. Every step takes the slot's
//! lock, the same lock an install, an update and a purge hold, so a program never starts while its
//! schema changes.
//!
//! While the instance is copied to another server no plugin works: its program stays, paused, and
//! works for a moment only when an erasure needs it. On the new server the same holds until the
//! move is over. Every program that may write is counted ([`Instance`](super::Instance)), and the
//! copy waits until none is.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use sha2::Digest as _;
use tokio::sync::{Mutex, Notify, watch};
use tokio::time::Instant;
use wrapt_db::lease::{AdvisoryKey, CompatLock};
use wrapt_plugin_link::wire::{Describe, Facts, KnownPrefix, PLUGIN, Recheck};
use wrapt_plugin_link::{Call, Mode, Sealer};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_relocation_api::Mode as InstanceMode;

use super::area;
use super::change::NotActive;
use super::problem::Problem;
use super::program::{Launch, Program};
use super::repo::{self as rows, Step};
use super::store::Folder;
use super::{Live, Programs, check};

/// The longest pause between two starts of a program that keeps stopping.
const LONGEST_PAUSE: Duration = Duration::from_secs(300);
/// After this time a start counts as good: the pauses begin small again.
const STEADY: Duration = Duration::from_secs(60);
/// How long the program of a plugin that is off stays after its last piece of work.
const LINGER: Duration = Duration::from_secs(20);
/// How long a program that still writes gets before it is asked to pause again.
const AGAIN: Duration = Duration::from_secs(1);
/// How often the keeper checks that this server still holds the plugin's lock.
const LOCK_CHECK: Duration = Duration::from_secs(10);
/// How many characters of what a plugin said its log keeps for its administrators.
const KEPT: usize = 500;
/// How long a call waits for a program that is starting for privacy work.
const CARE_START: Duration = Duration::from_secs(90);

/// What callers see of a program.
#[derive(Debug, Clone)]
pub(crate) enum Status {
    /// It does not run and should not.
    Stopped,
    /// It will run soon.
    Starting,
    Running(Arc<Live>),
    /// The last start failed. The number tells one failure from the next.
    Failed(u32, Problem),
}

/// The program of one plugin.
pub(crate) struct Slot {
    pub(super) id: String,
    pub(super) state: Mutex<State>,
    pub(super) status: watch::Sender<Status>,
    wake: Notify,
    /// Work of a plugin that is off which needs the program now.
    care: AtomicU32,
}

/// What a change has done to the plugin's data so far, as this server saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Data {
    /// Not known: the server that did it stopped, or a migration saved a part of its work.
    #[default]
    Unknown,
    Untouched,
    /// All migrations of the new version are there.
    Migrated,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) program: Option<Program>,
    /// Says something only while a change is under way.
    pub(super) data: Data,
    /// Whether this server has deleted what a finished change may have left.
    tidy: bool,
    lock: Option<CompatLock>,
    failures: u32,
    not_before: Option<Instant>,
    /// Until when the program of a plugin that is off stays.
    linger: Option<Instant>,
}

/// Keeps the program of a plugin that is off running while it works.
pub(crate) struct Care {
    pub live: Arc<Live>,
    _counted: Counted,
}

/// One piece of work that needs the program.
struct Counted(Arc<Slot>);

impl Counted {
    fn new(slot: &Arc<Slot>) -> Self {
        slot.care.fetch_add(1, Ordering::SeqCst);
        Self(slot.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.care.fetch_sub(1, Ordering::SeqCst);
        self.0.wake.notify_one();
    }
}

/// What must run.
struct Wanted {
    manifest: Manifest,
    /// What the program of this version said when it was installed.
    described: serde_json::Value,
    mode: Mode,
}

impl Slot {
    fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            state: Mutex::default(),
            status: watch::Sender::new(Status::Stopped),
            wake: Notify::new(),
            care: AtomicU32::new(0),
        }
    }
}

impl State {
    /// The pause before the next start.
    fn failed(&mut self, first: Duration) {
        let pause = first
            .saturating_mul(1 << self.failures.min(16))
            .min(LONGEST_PAUSE);
        self.failures += 1;
        self.not_before = Some(Instant::now() + pause);
    }

    /// When the next start may be.
    fn pause_left(&self) -> Duration {
        self.not_before.map_or(LOCK_CHECK, |t| {
            t.saturating_duration_since(Instant::now())
                .max(Duration::from_millis(10))
        })
    }

    /// When to look at a running program again.
    fn look_again(&self) -> Duration {
        self.linger.map_or(LOCK_CHECK, |t| {
            t.saturating_duration_since(Instant::now())
                .clamp(Duration::from_millis(10), LOCK_CHECK)
        })
    }

    /// Stops the program, if one runs.
    pub(super) async fn stop(&mut self) {
        if let Some(program) = self.program.take() {
            program.stop().await;
        }
    }
}

/// The number of a plugin's lock in the database: one server runs its program.
fn lock_key(id: &str) -> AdvisoryKey {
    let digest = sha2::Sha256::digest(format!("wrapt plugin program {id}"));
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    AdvisoryKey::One(i64::from_be_bytes(bytes))
}

impl Programs {
    pub(super) fn folder(&self, id: &str) -> Folder {
        Folder::of(&self.0.policy.store_dir(), id)
    }

    /// The plugin's slot; its keeper starts with it once the server runs programs.
    pub(super) fn slot(&self, id: &str) -> Arc<Slot> {
        let mut slots = self
            .0
            .slots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = slots.get(id) {
            return slot.clone();
        }
        let slot = Arc::new(Slot::new(id));
        slots.insert(id.to_owned(), slot.clone());
        if *self.0.running.borrow() {
            self.keep(slot.clone());
        }
        slot
    }

    pub(super) fn known(&self, id: &str) -> Option<Arc<Slot>> {
        self.0
            .slots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Runs the programs of this instance until `stop`. Call it from the process that serves.
    pub async fn run(&self, stop: tokio_util::sync::CancellationToken) {
        while !*self.0.running.borrow() {
            match self.known_programs().await {
                Ok(ids) => {
                    if let Err(problem) = self.load_offers().await {
                        tracing::error!(problem, "the installed plugins cannot be read");
                    }
                    for id in &ids {
                        self.slot(id);
                    }
                    self.keep_all();
                    self.follow_the_instance();
                }
                Err(problem) => {
                    tracing::error!(problem, "the installed plugins cannot be started yet");
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_secs(5)) => {}
                        () = stop.cancelled() => return,
                    }
                }
            }
        }
        stop.cancelled().await;
        self.0.stop.cancel();
        self.0.keepers.close();
        self.0.keepers.wait().await;
    }

    async fn known_programs(&self) -> Result<Vec<String>, String> {
        let mut tx = self.begin().await?;
        let all = rows::all(&mut tx)
            .await
            .map_err(|e| format!("the installed plugins cannot be read: {e}"))?;
        Ok(all.into_iter().map(|r| r.plugin_id).collect())
    }

    /// The plugin was switched on or off, removed or purged.
    pub(crate) async fn changed(&self, id: &str) {
        if let Err(problem) = self.load_offers().await {
            tracing::error!(problem, "the installed plugins cannot be read");
        }
        self.wake(id);
    }

    /// Tells the keeper to look at the plugin's state again.
    pub(crate) fn wake(&self, id: &str) {
        if let Some(slot) = self.known(id) {
            slot.wake.notify_one();
        }
    }

    /// Lets every keeper look again when the instance begins to move, or stops moving.
    fn follow_the_instance(&self) {
        let programs = self.clone();
        self.0.keepers.spawn(async move {
            let instance = &programs.0.deps.instance;
            loop {
                let seen = instance.mode();
                let slots: Vec<_> = programs
                    .0
                    .slots
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .values()
                    .cloned()
                    .collect();
                for slot in slots {
                    slot.wake.notify_one();
                }
                tokio::select! {
                    () = programs.0.stop.cancelled() => return,
                    () = instance.changed(seen) => {}
                }
            }
        });
    }

    /// Starts the keepers of the slots there are. From now on each new slot starts its own.
    fn keep_all(&self) {
        let slots = self
            .0
            .slots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in slots.values() {
            self.keep(slot.clone());
        }
        self.0.running.send_replace(true);
    }

    /// Waits until [`run`](Self::run) knows the installed plugins. What asks for a program
    /// before that gets none.
    pub async fn know_all(&self) {
        let mut running = self.0.running.subscribe();
        let _ = running.wait_for(|running| *running).await;
    }

    fn keep(&self, slot: Arc<Slot>) {
        let programs = self.clone();
        self.0.keepers.spawn(async move {
            let stop = programs.0.stop.clone();
            loop {
                let mut state = slot.state.lock().await;
                if stop.is_cancelled() {
                    state.stop().await;
                    if let Some(lock) = state.lock.take() {
                        lock.release().await;
                    }
                    return;
                }
                let again = programs.settle(&slot, &mut state).await;
                let end = state.program.as_ref().map(Program::end);
                drop(state);
                tokio::select! {
                    () = stop.cancelled() => {}
                    () = slot.wake.notified() => {}
                    () = async { match end { Some(end) => end.await, None => std::future::pending().await } } => {}
                    () = tokio::time::sleep(again) => {}
                }
            }
        });
    }

    /// Brings the program to what the plugin's state asks for; answers when to look again.
    async fn settle(&self, slot: &Slot, state: &mut State) -> Duration {
        const LATER: Duration = Duration::from_secs(60);
        if !self.hold_lock(&slot.id, state).await {
            slot.status.send_replace(Status::Stopped);
            return LOCK_CHECK;
        }
        if let Some(ended) = state.program.as_ref().and_then(Program::ended) {
            let steady = state
                .program
                .take()
                .is_some_and(|p| p.since.elapsed() > STEADY);
            if steady {
                state.failures = 0;
            }
            state.failed(self.0.deps.first_pause);
            tracing::warn!(plugin = slot.id, %ended, "a plugin's program stopped");
            self.note(slot, state.failures, Some(ended.to_string().into()))
                .await;
        }
        match self.step(&slot.id).await {
            Ok(Step::Ready) => {
                // An update that a crash ended right after its last word left the dump.
                if !state.tidy {
                    state.tidy = self.folder(&slot.id).remove_dump().is_ok();
                }
            }
            Ok(step) => {
                // A crash or a failure left a change half done, or a purge is asked for.
                if state.not_before.is_some_and(|t| t > Instant::now()) {
                    return state.pause_left();
                }
                let _hold = self.0.deps.instance.hold();
                if self.0.deps.instance.mode() != InstanceMode::Normal {
                    // It goes on when the move is over.
                    state.stop().await;
                    slot.status.send_replace(Status::Stopped);
                    return LATER;
                }
                let done = match step {
                    Step::Purging => self.finish_purge(slot, state).await,
                    Step::Activating => match self.activate(slot, state).await {
                        Ok(()) => Ok(()),
                        Err(NotActive::Yet(problem)) => Err(problem),
                        Err(NotActive::Never(why)) => {
                            self.take_back(&slot.id, state, Some(why)).await
                        }
                    },
                    _ => self.take_back(&slot.id, state, None).await,
                };
                if self.0.stop.is_cancelled() {
                    return Duration::ZERO;
                }
                if let Err(problem) = done {
                    tracing::error!(plugin = slot.id, %problem, "a change is still unfinished");
                    state.failed(self.0.deps.first_pause);
                    self.note(slot, state.failures, Some(problem)).await;
                    return state.pause_left();
                }
            }
            Err(problem) => {
                tracing::error!(plugin = slot.id, %problem, "the plugin's state is unknown");
                return LOCK_CHECK;
            }
        }
        let wanted = match self.wanted(slot, state).await {
            Ok(wanted) => wanted,
            Err(problem) => {
                tracing::error!(plugin = slot.id, %problem, "the plugin's state is unknown");
                return LOCK_CHECK;
            }
        };
        let Some(wanted) = wanted else {
            state.stop().await;
            state.failures = 0;
            state.not_before = None;
            slot.status.send_replace(Status::Stopped);
            return LATER;
        };
        let version = wanted.manifest.plugin.version.to_string();
        if let Some(program) = state.program.as_mut() {
            if program.version == version && program.is(wanted.mode) {
                self.deliver_facts(program).await;
                return state.look_again();
            }
            let still = wanted.mode == Mode::Paused;
            if program.version == version {
                match self.begin_work(state, wanted.mode).await {
                    Ok(()) => {
                        publish(slot, state);
                        return state.look_again();
                    }
                    // It finishes what it has begun, and the move waits for it.
                    Err(problem) if still && state.program.as_ref().is_some_and(Program::runs) => {
                        tracing::info!(plugin = slot.id, %problem, "a plugin is not quiet yet");
                        publish(slot, state);
                        return AGAIN;
                    }
                    Err(_) => {}
                }
            }
            state.stop().await;
        }
        let urgent = slot.care.load(Ordering::SeqCst) > 0;
        if !urgent && state.not_before.is_some_and(|t| t > Instant::now()) {
            return state.pause_left();
        }
        slot.status.send_replace(Status::Starting);
        // A start writes down the plugin's rights.
        let _hold = self.0.deps.instance.hold();
        let started = async {
            let program = self.start(&wanted.manifest, Some(wanted.described)).await?;
            state.program = Some(program);
            self.begin_work(state, wanted.mode).await
        }
        .await;
        match started {
            Ok(()) => {
                publish(slot, state);
                self.note(slot, state.failures, None).await;
                state.look_again()
            }
            // Not the program's failure.
            Err(_) if self.0.stop.is_cancelled() => Duration::ZERO,
            Err(problem) => {
                state.stop().await;
                state.failed(self.0.deps.first_pause);
                tracing::error!(
                    plugin = slot.id,
                    %problem,
                    "a plugin's program did not start"
                );
                self.note(slot, state.failures, Some(problem)).await;
                state.pause_left()
            }
        }
    }

    /// Whether this server may run the plugin's program. A server that lost the lock stops it.
    pub(super) async fn hold_lock(&self, id: &str, state: &mut State) -> bool {
        if let Some(lock) = state.lock.as_mut() {
            if matches!(lock.check().await, Ok(true)) {
                return true;
            }
            tracing::error!(plugin = id, "this server lost the lock of a plugin");
            state.lock = None;
            state.stop().await;
        }
        match CompatLock::try_acquire(&self.0.deps.db, lock_key(id)).await {
            Ok(Some(lock)) => {
                state.lock = Some(lock);
                true
            }
            Ok(None) => {
                tracing::debug!(plugin = id, "another server runs this plugin");
                false
            }
            Err(error) => {
                tracing::error!(plugin = id, %error, "the lock of a plugin cannot be taken");
                false
            }
        }
    }

    /// Keeps the reason why a program does not run, or that it runs again.
    async fn note(&self, slot: &Slot, failures: u32, problem: Option<Problem>) {
        let saved = async {
            let mut tx = self.begin().await?;
            // What an administrator should know about an update stays until the next one.
            let kept = rows::one(&mut tx, &slot.id)
                .await
                .map_err(|e| e.to_string())?
                .and_then(|r| r.problem)
                .is_some_and(|p| p.starts_with(super::change::TAKEN_BACK));
            if problem.is_some() || !kept {
                let text = problem.as_ref().map(Problem::for_administrators);
                rows::set_problem(&mut tx, &slot.id, text.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
            }
            tx.commit().await.map_err(|e| e.to_string())
        }
        .await;
        if let Err(error) = saved {
            tracing::error!(
                plugin = slot.id,
                error,
                "the plugin's state cannot be saved"
            );
        }
        if let Some(problem) = problem {
            slot.status.send_replace(Status::Failed(failures, problem));
        }
    }

    pub(super) async fn step(&self, id: &str) -> Result<Step, Problem> {
        let mut tx = self.begin().await?;
        let row = rows::one(&mut tx, id).await.map_err(|e| e.to_string())?;
        Ok(row.map_or(Step::Ready, |r| r.step()))
    }

    async fn wanted(&self, slot: &Slot, state: &mut State) -> Result<Option<Wanted>, Problem> {
        let mut tx = self.begin().await?;
        let row: Option<(String, serde_json::Value, Option<serde_json::Value>)> = sqlx::query_as(
            "SELECT p.state, v.manifest, g.described FROM plugins.plugin p \
             JOIN plugins.plugin_version v \
               ON v.plugin_id = p.id AND v.version = p.installed_version \
             JOIN plugins.program g ON g.plugin_id = p.id \
             WHERE p.id = $1 AND p.tier = 'process' AND g.step = 'ready'",
        )
        .bind(&slot.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let _ = tx.rollback().await;
        let Some((plugin_state, manifest, described)) = row else {
            return Ok(None);
        };
        let instance = self.0.deps.instance.mode();
        let mode = match plugin_state.as_str() {
            "enabled" | "disabled" | "maintenance" if instance != InstanceMode::Normal => {
                match self.while_moving(slot, state, instance, plugin_state == "enabled") {
                    Some(mode) => mode,
                    None => return Ok(None),
                }
            }
            "enabled" => {
                state.linger = None;
                Mode::Normal
            }
            "disabled" | "maintenance" => {
                let lingers = state.linger.is_some_and(|t| t > Instant::now());
                if slot.care.load(Ordering::SeqCst) > 0
                    || (!lingers && self.own_work_waits(&slot.id).await)
                    || (!lingers && state.program.is_some() && self.privacy_work_waits(slot).await)
                {
                    state.linger = Some(Instant::now() + LINGER);
                }
                if state.linger.is_none_or(|t| t <= Instant::now()) {
                    state.linger = None;
                    return Ok(None);
                }
                Mode::Maintenance
            }
            _ => return Ok(None),
        };
        let manifest = serde_json::from_value(manifest)
            .map_err(|e| Problem::with("the stored manifest cannot be read", e))?;
        let described =
            described.ok_or_else(|| "what the program offers was never saved".to_owned())?;
        Ok(Some(Wanted {
            manifest,
            described,
            mode,
        }))
    }

    /// What the program does while the instance moves.
    fn while_moving(
        &self,
        slot: &Slot,
        state: &mut State,
        instance: InstanceMode,
        enabled: bool,
    ) -> Option<Mode> {
        let needed = slot.care.load(Ordering::SeqCst) > 0;
        if needed {
            state.linger = Some(Instant::now() + LINGER);
        }
        let stays = match instance {
            // People still read here.
            InstanceMode::Normal | InstanceMode::Moving => enabled,
            // The new server shows that each of them runs.
            InstanceMode::Receiving => true,
            InstanceMode::Moved => false,
        };
        let lingers = state.linger.is_some_and(|t| t > Instant::now());
        if !lingers {
            state.linger = None;
        }
        (stays || lingers).then_some(if needed {
            Mode::Maintenance
        } else {
            Mode::Paused
        })
    }

    /// Whether a privacy request is under way. It asks a plugin more than once, with other parts
    /// of Wrapt in between, so a program that was started for it stays until the request is over.
    async fn privacy_work_waits(&self, slot: &Slot) -> bool {
        match self.0.deps.shared.privacy_work_waits().await {
            Ok(waits) => waits,
            Err(problem) => {
                tracing::error!(plugin = slot.id, problem, "the privacy work cannot be read");
                false
            }
        }
    }

    /// Whether a job waits that the plugin also does while it is off, such as its retention.
    async fn own_work_waits(&self, id: &str) -> bool {
        let kinds: Vec<String> = self
            .offers()
            .iter()
            .filter(|o| o.id == id)
            .flat_map(|o| &o.describe.jobs)
            .filter(|j| j.maintenance)
            .map(|j| j.kind.clone())
            .collect();
        if kinds.is_empty() {
            return false;
        }
        match self.0.deps.shared.work_waits(&kinds).await {
            Ok(waits) => waits,
            Err(problem) => {
                tracing::error!(plugin = id, problem, "the plugin's jobs cannot be read");
                false
            }
        }
    }

    /// Starts the program of a version, paused, and writes down its rights. `described` is what
    /// the version said about itself when it was installed; without it the program says it now,
    /// and it must match the approved manifest.
    pub(super) async fn start(
        &self,
        manifest: &Manifest,
        described: Option<serde_json::Value>,
    ) -> Result<Program, Problem> {
        let deps = &self.0.deps;
        let id = &manifest.plugin.id;
        let folder = self.folder(id);
        let database = {
            let mut conn = area::admin(&deps.migrator_url).await?;
            self.area(&manifest.plugin.id)
                .open(&mut conn, &deps.migrator_url)
                .await?
        };
        let core = deps.core.clone();
        let new = described.is_none();
        let program = Program::start(Launch {
            plugin: id,
            version: &manifest.plugin.version.to_string(),
            folder: &folder,
            program: &folder.program(manifest),
            database_url: database.expose().to_owned(),
            origin: deps.origin.clone(),
            wrapt: deps.wrapt.clone(),
            clock: deps.clock.clone(),
            described,
            core: &|sealer: &Sealer| core.router(manifest, sealer),
            stop: &self.0.stop,
        })
        .await?;
        let differences = if new {
            let web = self.web(manifest).await;
            let addresses = super::addresses(id, web.as_ref());
            check::differences(manifest, &program.describe, &addresses)
        } else {
            Vec::new()
        };
        let rights = if differences.is_empty() {
            self.write_rights(manifest, &program).await
        } else {
            Err(Problem::with(
                "the program does not match its approved manifest",
                differences.join("; "),
            ))
        };
        match rights {
            Ok(()) => Ok(program),
            Err(problem) => {
                program.stop().await;
                Err(problem)
            }
        }
    }

    /// Lets a program that was started work in `mode`, or pauses it. An instance that has begun to
    /// move in between lets it stay paused.
    pub(super) async fn begin_work(&self, state: &mut State, mode: Mode) -> Result<(), Problem> {
        self.load_offers().await?;
        let Some(program) = state.program.as_mut() else {
            return Err("the program is not running".into());
        };
        let hold = self.0.deps.instance.hold();
        let moves = self.0.deps.instance.mode() != InstanceMode::Normal;
        if mode == Mode::Paused || (mode == Mode::Normal && moves) {
            if program.is(Mode::Paused) {
                return Ok(());
            }
            return program.pause().await;
        }
        let facts = self.facts_for(&program.describe, true).await?;
        program.resume(mode, facts, hold).await
    }

    /// What the program may know without asking. `fresh`: with the settings as the database has
    /// them now.
    pub(super) async fn facts_for(
        &self,
        describe: &Describe,
        fresh: bool,
    ) -> Result<Facts, Problem> {
        let keys: Vec<String> = describe
            .settings
            .iter()
            .map(|s| s.key.clone())
            .chain(describe.uses_settings.iter().cloned())
            .collect();
        let settings = if keys.is_empty() {
            Vec::new()
        } else {
            self.0
                .deps
                .shared
                .settings(&keys, fresh)
                .await
                .map_err(no_setting)?
        };
        let mut prefixes = self.0.deps.shared.prefixes();
        for offer in self.offers().iter() {
            let module = offer.manifest.namespace();
            prefixes.extend(offer.describe.records.iter().map(|r| KnownPrefix {
                prefix: r.prefix.clone(),
                module: module.clone(),
                autodetect: r.autodetect,
            }));
        }
        prefixes.sort();
        prefixes.dedup();
        Ok(Facts { settings, prefixes })
    }

    /// Tells a running program what changed since the last time.
    async fn deliver_facts(&self, program: &mut Program) {
        let delivered = match self.facts_for(&program.describe, false).await {
            Ok(facts) => program.deliver(facts).await,
            Err(problem) => Err(problem),
        };
        // The keeper looks again in a few seconds.
        if let Err(problem) = delivered {
            tracing::error!(
                version = program.version,
                %problem,
                "a plugin has old settings"
            );
        }
    }

    /// Tells every running program what changed and returns when they know it. In a server the keeper
    /// of each plugin does this; a test waits for it here.
    #[doc(hidden)]
    pub async fn deliver_now(&self) {
        let slots: Vec<_> = {
            let slots = self.0.slots.read();
            let slots = slots.unwrap_or_else(std::sync::PoisonError::into_inner);
            slots.values().cloned().collect()
        };
        for slot in slots {
            if let Some(program) = slot.state.lock().await.program.as_mut() {
                self.deliver_facts(program).await;
            }
        }
    }

    /// Settings have changed: the programs that read one of them hear of it.
    pub fn settings_changed(&self, keys: &[String]) {
        for offer in self.offers().iter() {
            let own = offer.describe.settings.iter().map(|s| &s.key);
            let mut reads = own.chain(&offer.describe.uses_settings);
            if reads.any(|key| keys.contains(key)) {
                self.wake(&offer.id);
            }
        }
    }

    /// Somebody signed out or may do more or less than before (`None`: it may be anybody): the
    /// running programs hear of it, each by itself. One that is not reached looks after a minute
    /// anyway.
    pub fn recheck(&self, user: Option<uuid::Uuid>) {
        const PATIENCE: Duration = Duration::from_secs(5);
        let slots = self.0.slots.read();
        let slots = slots.unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in slots.values() {
            let Status::Running(live) = slot.status.borrow().clone() else {
                continue;
            };
            let id = slot.id.clone();
            tokio::spawn(async move {
                let path = format!("{PLUGIN}/recheck");
                let call = Call::post(&path, &Recheck { user }).timeout(PATIENCE);
                if let Err(error) = live.link.send(call).await {
                    tracing::warn!(plugin = id, %error, "a plugin did not hear of changed rights");
                }
            });
        }
    }

    async fn write_rights(&self, manifest: &Manifest, program: &Program) -> Result<(), Problem> {
        use sqlx::Connection as _;
        let doing = |e| Problem::from(format!("writing the plugin's rights failed: {e}"));
        let area = self.area(&manifest.plugin.id);
        let mut conn = area::admin(&self.0.deps.migrator_url).await?;
        let mut tx = conn.begin().await.map_err(doing)?;
        self.0
            .deps
            .shared
            .register(
                &mut tx,
                manifest,
                &program.describe,
                area.login(),
                area.owner(),
            )
            .await
            .map_err(|e| Problem::with("the plugin's rights cannot be written", e))?;
        tx.commit().await.map_err(doing)
    }

    /// The program for privacy work, retention and purge: started when the plugin is off.
    pub(crate) async fn care(&self, id: &str) -> Result<Care, Problem> {
        let slot = self
            .known(id)
            .ok_or_else(|| "this server does not run the plugin".to_owned())?;
        let counted = Counted::new(&slot);
        let mut status = slot.status.subscribe();
        let seen = match &*status.borrow_and_update() {
            Status::Failed(n, _) => *n,
            _ => 0,
        };
        slot.wake.notify_one();
        let settled = status.wait_for(|s| match s {
            Status::Running(live) => live.mode != Mode::Paused,
            Status::Failed(n, _) => *n > seen,
            Status::Stopped | Status::Starting => false,
        });
        match tokio::time::timeout(CARE_START, settled).await {
            Ok(Ok(status)) => match &*status {
                Status::Running(live) => Ok(Care {
                    live: live.clone(),
                    _counted: counted,
                }),
                Status::Failed(_, problem) => Err(problem.clone()),
                Status::Stopped | Status::Starting => Err("the program stopped".into()),
            },
            Ok(Err(_)) | Err(_) => Err("the program did not start in time".into()),
        }
    }

    /// The program of an enabled plugin. A start that is under way gets a moment. A program that is
    /// paused because the instance moves still answers who reads.
    pub(crate) async fn live(&self, id: &str, patience: Duration) -> Option<Arc<Live>> {
        let slot = self.known(id)?;
        let mut status = slot.status.subscribe();
        let running =
            |s: &Status| matches!(s, Status::Running(live) if live.mode != Mode::Maintenance);
        if matches!(&*status.borrow(), Status::Stopped) {
            return None;
        }
        let settled = tokio::time::timeout(patience, status.wait_for(running)).await;
        match settled {
            Ok(Ok(status)) => match &*status {
                Status::Running(live) => Some(live.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// What administrators see about the program: the state, and the version that runs.
    pub(crate) fn status(&self, id: &str) -> (&'static str, Option<String>) {
        let status = self
            .known(id)
            .map_or(Status::Stopped, |slot| slot.status.borrow().clone());
        match status {
            Status::Stopped => ("stopped", None),
            Status::Starting => ("starting", None),
            Status::Failed(..) => ("failed", None),
            Status::Running(live) => (
                match live.mode {
                    Mode::Normal => "running",
                    Mode::Maintenance => "maintenance",
                    Mode::Paused => "paused",
                },
                Some(live.version.clone()),
            ),
        }
    }

    /// Puts a line of Wrapt into the log of the program of `id`, when it runs.
    pub(super) fn add_to_log(&self, id: &str, line: String) {
        if let Some(slot) = self.known(id)
            && let Status::Running(live) = &*slot.status.borrow()
            && let Some(log) = live.log.upgrade()
        {
            let _ = log.try_send(line);
        }
    }

    /// Keeps what the program of `id` said where its administrators find it, in its own log:
    /// Wrapt goes on with words of its own, because these may name people.
    pub(super) fn keep_words(&self, id: &str, about: &str, said: &str) {
        let said: String = said.chars().take(KEPT).collect();
        self.add_to_log(id, format!("{about}; the plugin said: {said:?}"));
    }

    /// The last lines the program of `id` wrote.
    pub(crate) async fn log(&self, id: &str, lines: usize) -> String {
        let folder = self.folder(id);
        tokio::task::spawn_blocking(move || folder.last_lines(lines))
            .await
            .unwrap_or_default()
    }
}

/// The reason names a setting, as the plugin calls it.
pub(super) fn no_setting(why: String) -> Problem {
    Problem::with("the settings for the plugin cannot be read", why)
}

/// Shows the running program to callers.
pub(super) fn publish(slot: &Slot, state: &State) {
    if let Some(program) = &state.program {
        slot.status.send_replace(Status::Running(Arc::new(Live {
            link: program.link.clone(),
            sealer: program.sealer.clone(),
            mode: program.seen(),
            version: program.version.clone(),
            log: program.log.clone(),
        })));
    }
}
