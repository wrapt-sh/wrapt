//! The agent's side of `wrapt-agent.v1` (OV4g2 plan D1, D2, D4a): the routes Wrapt calls over
//! the agent stream, and the driver that hands accepted grants to the root helper.
//!
//! A grant is spent when the agent's journal entry exists ([`super::home_journal`]); the entry
//! is written durably before the spool request and before the answer. The driver keeps writing
//! the spool request of an entry the helper does not hold yet.

use std::{
    io::Write,
    net::SocketAddr,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use tokio_util::sync::CancellationToken;
use wrapt_runner_link::agent::{
    AgentHandler, AgentRequest, AgentResponse, GrantContext, GrantOp, HomeCapability, HomeReason,
    InstallState, InstallStatus, MOVE_BODY_CAP, MOVE_PREFIX, ROUTE_HOME, ROUTE_HOME_INSTALLS,
    ROUTE_HOME_REMOVALS, SPOOL_MAX, SignedGrant, SpoolRequest, move_forward_headers,
    parse_install_status_path, verify_grant,
};
use wrapt_runner_pairing::server::Clock;

use super::{
    RunnerKind,
    home_journal::{self, AgentEntry, EntryState},
    state::Paths,
};
use crate::home::{
    HomeEnv, checks, identity::load_identity, journal as helper_journal, journal::valid_grant_id,
};

/// Settings of the home routes. The defaults are the production values.
#[derive(Clone, Debug)]
pub struct HomeTuning {
    /// The helper's paths and programs; `None` is the production layout around the state dir.
    pub env: Option<HomeEnv>,
    /// Where the move forward goes (fixed in production).
    pub move_target: SocketAddr,
    /// The port of the loopback dial (D7).
    pub loopback_port: u16,
    /// How often the spool driver looks.
    pub tick: Duration,
}

impl Default for HomeTuning {
    fn default() -> Self {
        Self {
            env: None,
            move_target: SocketAddr::from(([127, 0, 0, 1], 8080)),
            loopback_port: 443,
            tick: Duration::from_secs(5),
        }
    }
}

/// The agent's home routes and spool driver.
pub struct HomeAgent {
    pub(super) env: HomeEnv,
    kind: RunnerKind,
    pub(super) tuning: HomeTuning,
    clock: Clock,
    /// The agent's state paths: the shared state lock every state write of this module takes.
    paths: Paths,
    /// Serializes the entry writes (accept, commit record, driver).
    lock: Mutex<()>,
    http: reqwest::Client,
}

fn unix(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// The words of a refusal; never a package or a document name.
fn words(reason: HomeReason) -> &'static str {
    match reason {
        HomeReason::GrantSignature => {
            "The request is not signed by the Wrapt this machine is paired with."
        }
        HomeReason::GrantPairing => "The request is for another pairing.",
        HomeReason::GrantFingerprint => "The request is for another machine.",
        HomeReason::GrantExpired => "The request has expired.",
        HomeReason::GrantUsed => "The request was used already.",
        HomeReason::GrantInvalid => "The request is not valid.",
        HomeReason::ImageNotAllowed => "This machine does not allow that Wrapt image.",
        HomeReason::RemoveRefused => "This install cannot be removed.",
        HomeReason::NotReady => "There is no Wrapt running on this machine yet.",
        HomeReason::NotOffered => "This machine does not offer to host Wrapt.",
        _ => "This machine could not do that.",
    }
}

fn refuse(status: u16, reason: HomeReason) -> AgentResponse {
    AgentResponse::json(
        status,
        &serde_json::json!({"reason": reason.as_str(), "message": words(reason)}),
    )
}

const fn refusal_status(reason: HomeReason) -> u16 {
    match reason {
        HomeReason::GrantExpired => 410,
        HomeReason::GrantUsed | HomeReason::RemoveRefused | HomeReason::NotOffered => 409,
        HomeReason::GrantInvalid => 400,
        HomeReason::ImageNotAllowed => 422,
        _ => 403,
    }
}

fn queued(grant: &str) -> InstallStatus {
    InstallStatus {
        grant: grant.to_owned(),
        state: InstallState::Queued,
        reason: None,
        message: None,
    }
}

fn view(entry: &AgentEntry) -> InstallStatus {
    match entry.state {
        EntryState::Accepted | EntryState::Handed => queued(&entry.grant),
        EntryState::Expired => InstallStatus {
            grant: entry.grant.clone(),
            state: InstallState::Failed,
            reason: Some(HomeReason::Interrupted),
            message: Some("The request ran out of time before it started.".to_owned()),
        },
    }
}

/// A path that stays inside the move routes: non-empty segments of a small alphabet, no `.` or
/// `..`, no percent escapes.
fn move_path_ok(rest: &str, query: Option<&str>) -> bool {
    let segment = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b':' | b'@' | b'-')
            })
    };
    rest.split('/').all(segment)
        && query.is_none_or(|q| {
            q.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'.' | b'_' | b'~' | b':' | b'-' | b'=' | b'&' | b',')
            })
        })
}

impl HomeAgent {
    /// The routes of the agent whose state directory is `state`.
    #[must_use]
    pub fn new(
        state: &Path,
        kind: RunnerKind,
        tuning: &HomeTuning,
        clock: Clock,
        paths: &Paths,
    ) -> Arc<Self> {
        let env = tuning.env.clone().unwrap_or_else(|| {
            HomeEnv::production(
                state,
                &state.join("home-request"),
                Path::new("/var/lib/wrapt-home"),
            )
        });
        // reqwest's rustls needs a process-wide provider; an error only says one is installed.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(55))
            .build()
            .unwrap_or_default();
        Arc::new(Self {
            env,
            kind,
            tuning: tuning.clone(),
            clock,
            paths: paths.clone(),
            lock: Mutex::new(()),
            http,
        })
    }

    fn now(&self) -> i64 {
        unix((self.clock)())
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ---- the spool ----

    fn spool_path(&self, grant: &str) -> PathBuf {
        self.env.spool.join(format!("{grant}.json"))
    }

    /// Writes the spool request of `entry`: a hidden temporary file (the helper skips names that
    /// start with a dot), fsync, rename. Named by the grant, so a second write is the same file.
    fn write_spool(&self, entry: &AgentEntry) -> std::io::Result<()> {
        let bytes = SpoolRequest {
            signed: entry.signed.clone(),
        }
        .to_bytes()
        .map_err(std::io::Error::other)?;
        let tmp = self.env.spool.join(format!(".{}.json.tmp", entry.grant));
        // Under the runner state lock like every other write of the agent's state; this thread
        // holds no `.await` here, and the journal write above has released the lock.
        let _state = self.paths.lock_state();
        let _ = std::fs::remove_file(&tmp);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, self.spool_path(&entry.grant))
    }

    /// One driver pass: for each entry still `accepted`, mark it `handed` once the helper's
    /// journal holds it, give up on one the helper would refuse as expired, and write the spool
    /// request of the rest again (idempotent).
    pub fn tick(&self) {
        let _guard = self.guard();
        let now = self.now();
        for mut entry in home_journal::list(&self.env.state) {
            if entry.state != EntryState::Accepted {
                continue;
            }
            if helper_journal::is_spent(&self.env.home, &entry.grant) {
                entry.state = EntryState::Handed;
            } else if now > entry.valid_until {
                entry.state = EntryState::Expired;
            } else {
                if let Err(error) = self.write_spool(&entry) {
                    tracing::debug!(%error, "the spool request could not be written yet");
                }
                continue;
            }
            if let Err(error) = home_journal::write(&self.paths, &self.env.state, &entry) {
                tracing::warn!(%error, "an install entry could not be updated");
            }
        }
    }

    /// Runs [`Self::tick`] at start and then every `tuning.tick` until `cancel`.
    pub async fn drive(self: Arc<Self>, cancel: CancellationToken) {
        loop {
            self.tick();
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(self.tuning.tick) => {}
            }
        }
    }

    // ---- status ----

    /// What the install's status is: the helper's journal, else the agent's entry.
    fn status(&self, grant: &str) -> Option<InstallStatus> {
        helper_journal::status_of(&self.env.home, grant)
            .or_else(|| home_journal::read(&self.env.state, grant).map(|e| view(&e)))
    }

    /// The installs that are `ready`, were accepted from a verified grant by this agent and that
    /// Wrapt has not left (no `left_at`, OV4g4 D1a).
    pub(super) fn ready_installs(&self) -> Vec<AgentEntry> {
        home_journal::list(&self.env.state)
            .into_iter()
            .filter(|e| e.op == GrantOp::Install && e.left_at.is_none())
            .filter(|e| {
                helper_journal::read_record(&self.env.home, &e.grant)
                    .is_some_and(|r| r.state == InstallState::Ready && !r.removed)
            })
            .collect()
    }

    /// The Wrapt this machine hosts for install `grant` told the runner, on the loopback dial to
    /// that very install, that it moved away: writes `left_at` durably on that one entry when its
    /// helper record is still `ready`, not `removed`, and the entry has no mark yet. True when it
    /// wrote the mark. Never derived from the state files: the caller names the grant of the
    /// connection the notice arrived on.
    pub(super) fn note_left(&self, grant: &str) -> bool {
        let _guard = self.guard();
        let Some(mut entry) = home_journal::read(&self.env.state, grant) else {
            return false;
        };
        let ready = helper_journal::read_record(&self.env.home, grant)
            .is_some_and(|r| r.state == InstallState::Ready && !r.removed);
        if entry.op != GrantOp::Install || entry.left_at.is_some() || !ready {
            return false;
        }
        entry.left_at = Some(self.now());
        match home_journal::write(&self.paths, &self.env.state, &entry) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "the machine could not record that Wrapt left it");
                false
            }
        }
    }

    // ---- the routes ----

    async fn capability(&self) -> AgentResponse {
        let Some(identity) = load_identity(&self.env.state) else {
            return AgentResponse::json(
                200,
                &HomeCapability::Unavailable {
                    reason: HomeReason::NotOffered,
                },
            );
        };
        let (env, kind) = (self.env.clone(), self.kind);
        let capability = tokio::task::spawn_blocking(move || {
            checks::home_capability(&env, kind, &identity.fingerprint)
        })
        .await
        .unwrap_or(HomeCapability::Unavailable {
            reason: HomeReason::NotOffered,
        });
        AgentResponse::json(200, &capability)
    }

    fn install_status(&self, grant: &str) -> AgentResponse {
        if !valid_grant_id(grant) {
            return AgentResponse::status(404);
        }
        self.status(grant).map_or_else(
            || AgentResponse::status(404),
            |s| AgentResponse::json(200, &s),
        )
    }

    /// `POST installs` and `POST removals` (plan D2, D4a).
    fn accept(&self, request: &AgentRequest, op: GrantOp) -> AgentResponse {
        if request.body.len() > SPOOL_MAX {
            return refuse(413, HomeReason::GrantInvalid);
        }
        let Ok(signed) = serde_json::from_slice::<SignedGrant>(&request.body) else {
            return refuse(400, HomeReason::GrantInvalid);
        };
        let Some(identity) = load_identity(&self.env.state) else {
            return refuse(409, HomeReason::NotOffered);
        };
        let Some((server_repository, web_repository)) = checks::allowed_repositories(&self.env)
        else {
            return refuse(409, HomeReason::NotOffered);
        };
        let now = self.now();
        let ctx = GrantContext {
            wrapt_key: &identity.wrapt_key,
            pairing: &identity.pairing,
            fingerprint: &identity.fingerprint,
            now,
            server_repository: &server_repository,
            web_repository: &web_repository,
        };
        let _guard = self.guard();
        let spent = |id: &str| {
            home_journal::exists(&self.env.state, id)
                || helper_journal::is_spent(&self.env.home, id)
        };
        // A grant this agent already accepted answers its install's status whatever the time: the
        // answer to the first post may have been lost, and the window has passed by now. Every
        // other check still runs, with the clock at the grant's own issue time.
        if let Ok(known) =
            serde_json::from_str::<wrapt_runner_link::agent::HomeGrant>(&signed.grant)
            && spent(&known.grant)
        {
            let at_issue = GrantContext {
                now: known.issued_at,
                ..ctx
            };
            if verify_grant(&signed, &at_issue, spent) == Err(HomeReason::GrantUsed) {
                return self.answer_used(&signed, op);
            }
        }
        let grant = match verify_grant(&signed, &ctx, spent) {
            Ok(grant) => grant,
            Err(HomeReason::GrantUsed) => return self.answer_used(&signed, op),
            Err(reason) => return refuse(refusal_status(reason), reason),
        };
        if grant.op != op || !valid_grant_id(&grant.grant) {
            return refuse(400, HomeReason::GrantInvalid);
        }
        if op == GrantOp::Remove {
            let target = grant
                .install
                .as_deref()
                .and_then(|id| home_journal::read(&self.env.state, id))
                .filter(|e| e.op == GrantOp::Install);
            if target.is_none_or(|t| t.commit_forwarded) {
                return refuse(409, HomeReason::RemoveRefused);
            }
        }
        // The entry first: it is what makes the grant spent, and it survives a crash before the
        // spool request exists (the driver writes that).
        let entry = AgentEntry::accepted(&signed, &grant, now);
        if let Err(error) = home_journal::write(&self.paths, &self.env.state, &entry) {
            tracing::warn!(%error, "an accepted grant could not be journaled");
            return refuse(503, HomeReason::StartFailed);
        }
        if let Err(error) = self.write_spool(&entry) {
            tracing::debug!(%error, "the spool request will be written by the next pass");
        }
        AgentResponse::json(200, &queued(&grant.grant))
    }

    /// A grant that is spent: the same one again answers its status, any other is refused.
    fn answer_used(&self, signed: &SignedGrant, op: GrantOp) -> AgentResponse {
        // The signature verified before the spent check, so the grant text is Wrapt's.
        let known = serde_json::from_str::<wrapt_runner_link::agent::HomeGrant>(&signed.grant)
            .ok()
            .filter(|g| g.op == op);
        known.and_then(|g| self.status(&g.grant)).map_or_else(
            || refuse(409, HomeReason::GrantUsed),
            |status| AgentResponse::json(200, &status),
        )
    }

    /// `ANY move/{rest}`: only while an install from a verified grant is `ready`, only to the
    /// move routes of the fixed local address, with allow-listed headers both ways.
    async fn forward(&self, request: AgentRequest) -> AgentResponse {
        let tail = request.path.strip_prefix(MOVE_PREFIX).unwrap_or_default();
        let (rest, query) = match tail.split_once('?') {
            Some((rest, query)) => (rest, Some(query)),
            None => (tail, None),
        };
        if !move_path_ok(rest, query) {
            return AgentResponse::status(404);
        }
        let ready = self.ready_installs();
        if ready.is_empty() {
            return refuse(409, HomeReason::NotReady);
        }
        let url = format!(
            "http://{}/api/move/v1/{rest}{}",
            self.tuning.move_target,
            query.map_or_else(String::new, |q| format!("?{q}"))
        );
        let Ok(method) = reqwest::Method::from_bytes(request.method.as_str().as_bytes()) else {
            return AgentResponse::status(405);
        };
        let mut call = self.http.request(method, url).body(request.body.to_vec());
        for (name, value) in move_forward_headers(&request.headers) {
            if !name.eq_ignore_ascii_case("content-length") {
                call = call.header(name, value);
            }
        }
        let Ok(answer) = call.send().await else {
            return AgentResponse::status(502);
        };
        let status = answer.status().as_u16();
        let headers: Vec<(String, String)> = move_forward_headers(
            &answer
                .headers()
                .iter()
                .filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect::<Vec<_>>(),
        )
        .into_iter()
        .filter(|(n, _)| !n.eq_ignore_ascii_case("content-length"))
        .collect();
        let Ok(body) = answer.bytes().await else {
            return AgentResponse::status(502);
        };
        if body.len() > MOVE_BODY_CAP {
            return AgentResponse::status(502);
        }
        if request.method == http::Method::POST
            && (200..300).contains(&status)
            && rest.starts_with("receives/")
            && rest.ends_with(":commit")
        {
            self.record_commit(&ready);
        }
        AgentResponse {
            status,
            headers,
            body: body.to_vec().into(),
        }
    }

    /// A move commit went through: removing these installs is refused from now on.
    fn record_commit(&self, ready: &[AgentEntry]) {
        let _guard = self.guard();
        for install in ready {
            let Some(mut entry) = home_journal::read(&self.env.state, &install.grant) else {
                continue;
            };
            entry.commit_forwarded = true;
            if let Err(error) = home_journal::write(&self.paths, &self.env.state, &entry) {
                tracing::warn!(%error, "a forwarded commit could not be recorded");
            }
        }
    }
}

#[async_trait::async_trait]
impl AgentHandler for HomeAgent {
    async fn handle(&self, request: AgentRequest) -> AgentResponse {
        let route = request.route().to_owned();
        match (request.method.as_str(), route.as_str()) {
            ("GET", ROUTE_HOME) => self.capability().await,
            ("POST", ROUTE_HOME_INSTALLS) => self.accept(&request, GrantOp::Install),
            ("POST", ROUTE_HOME_REMOVALS) => self.accept(&request, GrantOp::Remove),
            ("GET", path) if parse_install_status_path(path).is_some() => {
                self.install_status(parse_install_status_path(path).unwrap_or_default())
            }
            (_, path) if path.starts_with(MOVE_PREFIX) => self.forward(request).await,
            _ => AgentResponse::status(404),
        }
    }
}
