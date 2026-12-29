//! Adding the earlier records of a creation source (ADR-0126 section 6): an administrator sees
//! the numbers first, one job adds the records, and nothing the source could not create from a
//! new arrival comes in this way.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use jiff::SignedDuration;
use serde_json::{Value, json};
use support::http::{ADMIN, REFUSED};
use support::sources::{Installed, PAYERS, VISITORS, World, declared};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::ManualClock;
use wrapt_db::Tx;
use wrapt_directory::{
    BackfillSource, BackfillSources, DirectoryHttp, DirectoryHttpDeps, source_backfill_job,
};
use wrapt_directory_api::{
    AssertionMethod, BackfillCandidate, BackfillCandidates, BackfillPage, BackfillRequest,
    CreationPolicy, DirectoryError, DirectoryWrites, EnsureOrganization, EnsurePerson,
    OrganizationLink, PluginLabel, PluginLabels, SourceArrival,
};
use wrapt_http::HttpApp;
use wrapt_jobs::{Generation, Jobs, LateJobs};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_testkit::manual_clock;

#[async_trait::async_trait]
impl PluginLabels for Installed {
    async fn labels(&self, ids: &[String]) -> Vec<PluginLabel> {
        ids.iter()
            .map(|id| PluginLabel {
                id: id.clone(),
                name: format!("Plugin {id}"),
                state: "enabled".to_owned(),
            })
            .collect()
    }
}

/// What the list does when it is asked for the page after a place.
type OnPage = Arc<dyn Fn(Option<&str>) -> Result<(), DirectoryError> + Send + Sync>;

/// Whether the list still has the record at a place.
type Still = Arc<dyn Fn(&str) -> Result<bool, DirectoryError> + Send + Sync>;

/// What a plugin has from before: addresses for the visitors, domains for the payers, two to a
/// page.
struct List {
    project: Uuid,
    source: &'static str,
    values: Mutex<Vec<String>>,
    outside_retention: u64,
    on_page: Mutex<OnPage>,
    still: Mutex<Still>,
    asked: AtomicU32,
}

impl List {
    fn request(&self, value: &str) -> BackfillRequest {
        if self.source == VISITORS {
            BackfillRequest::Person(EnsurePerson {
                project: self.project,
                email: value.to_owned(),
                display_name: None,
                policy: CreationPolicy::IfSourceEnabled {
                    source: VISITORS.to_owned(),
                    arrival: SourceArrival::Backfill,
                    evidence: json!({"source": VISITORS}),
                },
                method: AssertionMethod::EmailExact,
                organization: OrganizationLink::ByDomain,
            })
        } else {
            BackfillRequest::Organization(EnsureOrganization {
                project: self.project,
                hint: value.to_owned(),
                name: "Payer Works".to_owned(),
                source: PAYERS.to_owned(),
                arrival: SourceArrival::Backfill,
                evidence: json!({}),
            })
        }
    }
}

#[async_trait::async_trait]
impl BackfillCandidates for List {
    async fn page(
        &self,
        cx: &Ctx,
        after: Option<&str>,
        _: u32,
    ) -> Result<BackfillPage, DirectoryError> {
        // A plugin lists personal data to the platform only, never to who asked for the counts.
        if !cx.principal().is_system() {
            return Err(DirectoryError::Unavailable);
        }
        self.asked.fetch_add(1, Ordering::SeqCst);
        let on_page = Arc::clone(&self.on_page.lock().unwrap());
        on_page(after)?;
        let from = after.map_or(0, |a| a.parse::<usize>().unwrap() + 1);
        let values = self.values.lock().unwrap();
        let candidates: Vec<BackfillCandidate> = values
            .iter()
            .enumerate()
            .skip(from)
            .take(2)
            .map(|(i, value)| BackfillCandidate {
                cursor: i.to_string(),
                request: self.request(value),
            })
            .collect();
        let next = (from + 2 < values.len()).then(|| (from + 1).to_string());
        Ok(BackfillPage {
            candidates,
            outside_retention: if from == 0 { self.outside_retention } else { 0 },
            next,
        })
    }

    async fn still_listed(
        &self,
        _: &Ctx,
        tx: &mut (dyn std::any::Any + Send),
        candidate: &BackfillCandidate,
    ) -> Result<bool, DirectoryError> {
        // The transaction of the record, in the plugin's own schema.
        let tx = tx.downcast_mut::<Tx>().unwrap();
        assert_eq!(*tx.schema(), support::CALLER);
        let still = Arc::clone(&self.still.lock().unwrap());
        still(&candidate.cursor)
    }
}

struct Api {
    w: World,
    app: HttpApp,
    jobs: Jobs,
    clock: Arc<ManualClock>,
    visitors: Arc<List>,
}

impl Api {
    /// The routes over a list of earlier visitors and payers; both sources are on.
    async fn new(visitors: &[&str], payers: &[&str]) -> Self {
        let w = World::new().await;
        let list = |source: &'static str, values: &[&str]| {
            Arc::new(List {
                project: w.fx.project,
                source,
                values: Mutex::new(values.iter().map(|v| (*v).to_owned()).collect()),
                outside_retention: 3,
                on_page: Mutex::new(Arc::new(|_| Ok(()))),
                still: Mutex::new(Arc::new(|_| Ok(true))),
                asked: AtomicU32::new(0),
            })
        };
        let (visitors, payers) = (list(VISITORS, visitors), list(PAYERS, payers));
        let wired: Arc<BackfillSources> = Arc::new(
            [
                (
                    VISITORS,
                    Arc::clone(&visitors) as Arc<dyn BackfillCandidates>,
                ),
                (PAYERS, payers),
            ]
            .into_iter()
            .map(|(id, candidates)| {
                let source = BackfillSource {
                    schema: support::CALLER,
                    writer: w.writer("fxdep"),
                    candidates,
                };
                (id.to_owned(), source)
            })
            .collect(),
        );
        let clock = manual_clock();
        let installed = w.installed.clone();
        let db = w.fx.test.db().clone();
        let (spec, handler) = source_backfill_job(
            db.clone(),
            Arc::clone(&wired),
            Arc::new(installed.clone()),
            clock.clone(),
        );
        let jobs = Jobs::builder(clock.clone())
            .job_kind(spec, handler)
            .build()
            .unwrap();
        jobs.sync(
            &db,
            &Ctx::system("directory.tests", clock.clone()),
            Generation(1),
        )
        .await
        .unwrap();
        let late = LateJobs::new();
        assert!(late.bind(&jobs));
        let routes = wrapt_directory::routes(DirectoryHttp::new(DirectoryHttpDeps {
            db: db.clone(),
            access_module: "crm".to_owned(),
            plugins: Arc::new(installed.clone()),
            extensions: Arc::new(installed),
            sections: Vec::new(),
            merges: Arc::new(wrapt_directory::DirectoryMerger::new(
                db,
                w.graph.clone(),
                w.events.clone(),
                "crm".to_owned(),
                None,
            )),
            events: w.events.clone(),
            graph: None,
            projects: None,
            backfills: wired,
            jobs: late,
        }));
        let app = support::http::app(&w.fx, routes, clock.clone());
        w.switch(VISITORS, true).await;
        w.switch(PAYERS, true).await;
        Self {
            w,
            app,
            jobs,
            clock,
            visitors,
        }
    }

    async fn send(&self, who: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let path = format!("/api/v1/directory/{path}");
        let (status, body, _) =
            support::http::send(&self.app, who, method, &path, None, body).await;
        (status, body)
    }

    async fn ask_preview(&self, who: &str, source: &str) -> (u16, Value) {
        self.send(
            who,
            "POST",
            &format!("sources/{source}:previewBackfill"),
            None,
        )
        .await
    }

    async fn preview(&self, source: &str) -> Value {
        let (status, body) = self.ask_preview(ADMIN, source).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn ask_start(&self, who: &str, source: &str, token: &Value) -> (u16, Value) {
        let body = json!({"preview_token": token});
        self.send(
            who,
            "POST",
            &format!("sources/{source}:backfill"),
            Some(body),
        )
        .await
    }

    async fn start(&self, source: &str) -> Value {
        let preview = self.preview(source).await;
        let (status, run) = self
            .ask_start(ADMIN, source, &preview["preview_token"])
            .await;
        assert_eq!(status, 202, "{run}");
        assert_eq!(run["state"], "running");
        assert_eq!(run["source"], source);
        assert_eq!(run["done"], 0);
        run
    }

    async fn run_jobs(&self) {
        let options = DrainOptions::new().with_clock(self.clock.clone());
        drain_until_idle(&self.jobs, self.w.fx.test.db(), options)
            .await
            .unwrap();
    }

    async fn run(&self, id: &Value) -> Value {
        let (status, body) = self
            .send(
                ADMIN,
                "GET",
                &format!("backfills/{}", id.as_str().unwrap()),
                None,
            )
            .await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn count(&self, table: &str) -> i64 {
        self.w
            .fx
            .count(&format!("SELECT count(*) FROM directory.{table}"))
            .await
    }

    async fn audited(&self) -> Vec<(String, Value)> {
        sqlx::query_as(
            "SELECT action, details FROM audit.entry WHERE action LIKE 'directory.%' \
             ORDER BY occurred_at, id",
        )
        .fetch_all(self.w.fx.test.admin())
        .await
        .unwrap()
    }

    /// An address the CRM's rules made a person of.
    async fn known(&self, email: &str) {
        let mut tx = self.w.fx.begin().await;
        let request = EnsurePerson {
            project: self.w.fx.project,
            email: email.to_owned(),
            display_name: None,
            policy: CreationPolicy::Always,
            method: AssertionMethod::EmailExact,
            organization: OrganizationLink::ByDomain,
        };
        self.w
            .writer("crm")
            .ensure_person(&mut tx, &request)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    fn erase(&self, key: &str) {
        self.w.erased.0.lock().unwrap().push(key.to_owned());
    }

    fn on_page(
        &self,
        f: impl Fn(Option<&str>) -> Result<(), DirectoryError> + Send + Sync + 'static,
    ) {
        *self.visitors.on_page.lock().unwrap() = Arc::new(f);
    }

    fn still(&self, f: impl Fn(&str) -> Result<bool, DirectoryError> + Send + Sync + 'static) {
        *self.visitors.still.lock().unwrap() = Arc::new(f);
    }
}

fn numbers(of: &Value, keys: [&str; 4]) -> [i64; 4] {
    keys.map(|k| of[k].as_i64().unwrap())
}

/// Two of the list are new, one of them twice (another spelling), one was erased, one is known
/// and in the trash, one is known, and the rest have an address that is never taken.
const EARLIER: [&str; 9] = [
    "ada@new.example",
    "gone@erased.example",
    "Ada@New.example",
    "trashed@old.example",
    "known@old.example",
    "bot@burner.example",
    "colleague@ours.example",
    "no address",
    "bo@post.example",
];

#[tokio::test]
async fn preview_counts_match_backfill() {
    let api = Api::new(&EARLIER, &[]).await;
    api.erase("gone@erased.example");
    api.known("known@old.example").await;
    api.known("trashed@old.example").await;
    sqlx::query(
        "WITH p AS (UPDATE directory.person SET deleted_at = now(), status = 'trashed' \
            WHERE id IN (SELECT entity_id FROM directory.identifier \
                         WHERE value_norm = 'trashed@old.example') RETURNING id) \
         UPDATE crm.person SET deleted_at = now() WHERE id IN (SELECT id FROM p)",
    )
    .execute(api.w.fx.test.admin())
    .await
    .unwrap();
    let people = api.count("person").await;

    let preview = api.preview(VISITORS).await;
    assert_eq!(
        numbers(&preview, ["eligible", "erased", "known", "excluded"]),
        [2, 1, 3, 3]
    );
    assert_eq!(preview["outside_retention"], 3);
    assert_eq!(
        api.count("person").await,
        people,
        "a preview creates nothing"
    );

    let (status, run) = api
        .ask_start(ADMIN, VISITORS, &preview["preview_token"])
        .await;
    assert_eq!(status, 202, "{run}");
    assert_eq!((&run["total"], &run["done"]), (&json!(9), &json!(0)));
    api.run_jobs().await;
    let run = api.run(&run["id"]).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert!(run["finished_at"].is_string());
    assert_eq!((&run["total"], &run["done"]), (&json!(9), &json!(9)));
    assert_eq!(
        numbers(&run, ["created", "erased", "known", "excluded"]),
        [2, 1, 3, 3]
    );
    assert_eq!(api.count("person").await, people + 2);
    let made = "SELECT count(*) FROM directory.person p JOIN directory.identifier i \
                ON i.entity_id = p.id WHERE p.creation_source = 'fxdep.visitors' \
                AND i.value_norm IN ('ada@new.example', 'bo@post.example')";
    assert_eq!(api.w.fx.count(made).await, 2);

    // The list of sources shows the last run, and a second one finds nothing to add.
    let (_, sources) = api.send(ADMIN, "GET", "sources", None).await;
    assert_eq!(sources["items"][0]["backfill"], true);
    assert_eq!(sources["items"][0]["last_backfill"], run);
    assert_eq!(sources["items"][1]["last_backfill"], Value::Null);
    let again = api.preview(VISITORS).await;
    assert_eq!(
        numbers(&again, ["eligible", "erased", "known", "excluded"]),
        [0, 1, 5, 3]
    );
}

/// The organizations of a source follow the same path: free mail is no company.
#[tokio::test]
async fn a_backfill_of_organizations_counts_and_creates_the_same() {
    let api = Api::new(
        &[],
        &[
            "one.example",
            "someone@post.example",
            "pay@one.example",
            "tool.example",
            "two.example",
        ],
    )
    .await;
    let preview = api.preview(PAYERS).await;
    let expected = [2, 0, 1, 2];
    assert_eq!(
        numbers(&preview, ["eligible", "erased", "known", "excluded"]),
        expected
    );
    let run = api.start(PAYERS).await;
    api.run_jobs().await;
    let run = api.run(&run["id"]).await;
    assert_eq!(
        numbers(&run, ["created", "erased", "known", "excluded"]),
        expected
    );
    assert_eq!(api.count("organization").await, 2);
}

/// Start and end are recorded with the source, its statement and the counts, and neither the
/// record nor the run's row holds an address.
#[tokio::test]
async fn a_backfill_is_recorded_without_personal_data() {
    let api = Api::new(&EARLIER, &[]).await;
    let run = api.start(VISITORS).await;
    api.run_jobs().await;
    let statement = declared().sources[0].statement_version();
    assert_eq!(
        api.audited().await,
        [
            (
                "directory.backfill.started".to_owned(),
                json!({"source": VISITORS, "statement_version": statement,
                       "backfill": run["id"], "records": 9}),
            ),
            (
                "directory.backfill.finished".to_owned(),
                json!({"source": VISITORS, "statement_version": statement,
                       "backfill": run["id"], "requested_by": api.w.fx.user,
                       "outcome": "finished", "created": 5, "erased": 0, "known": 1,
                       "excluded": 3}),
            ),
        ]
    );
    for table in ["directory.creation_backfill", "jobs.job"] {
        let at = format!("SELECT count(*) FROM {table} t WHERE t::text LIKE '%@%'");
        assert_eq!(api.w.fx.count(&at).await, 0, "{table}");
    }
}

#[tokio::test]
async fn preview_token_expires() {
    let api = Api::new(&["ada@new.example"], &["one.example"]).await;
    let refused = async |who: &str, source: &str, token: &Value| {
        let (status, problem) = api.ask_start(who, source, token).await;
        assert_eq!(status, 409, "{problem}");
        assert_eq!(problem["reason"], "preview_expired");
    };
    let preview = api.preview(VISITORS).await;
    let token = &preview["preview_token"];
    // It belongs to its source and to the administrator who saw the numbers.
    refused(ADMIN, PAYERS, token).await;
    refused("other-admin", VISITORS, token).await;
    refused(ADMIN, VISITORS, &json!(Uuid::new_v4())).await;
    api.clock.advance(SignedDuration::from_mins(15));
    refused(ADMIN, VISITORS, token).await;
    assert_eq!(api.count("person").await, 0);

    // It works once.
    let preview = api.preview(VISITORS).await;
    let token = &preview["preview_token"];
    api.clock.advance(SignedDuration::from_mins(14));
    let (status, run) = api.ask_start(ADMIN, VISITORS, token).await;
    assert_eq!(status, 202, "{run}");
    api.run_jobs().await;
    refused(ADMIN, VISITORS, token).await;
}

#[tokio::test]
async fn backfill_refused_while_running() {
    let api = Api::new(&["ada@new.example"], &["one.example"]).await;
    let first = api.preview(VISITORS).await;
    let run = api.start(VISITORS).await;
    let second = api.preview(VISITORS).await;
    for preview in [&first, &second] {
        let (status, problem) = api
            .ask_start(ADMIN, VISITORS, &preview["preview_token"])
            .await;
        assert_eq!(status, 409, "{problem}");
        assert_eq!(problem["reason"], "backfill_running");
    }
    // Another source has its own.
    api.start(PAYERS).await;
    api.run_jobs().await;
    assert_eq!(api.run(&run["id"]).await["state"], "finished");
    let (status, body) = api
        .ask_start(ADMIN, VISITORS, &second["preview_token"])
        .await;
    assert_eq!(status, 202, "{body}");
}

/// Two administrators press the button at the same moment: one back-fill starts.
#[tokio::test]
async fn two_starts_at_once_are_one_backfill() {
    let api = Api::new(&["ada@new.example"], &[]).await;
    let mine = api.preview(VISITORS).await;
    let (_, theirs) = api.ask_preview("other-admin", VISITORS).await;
    let (one, two) = tokio::join!(
        api.ask_start(ADMIN, VISITORS, &mine["preview_token"]),
        api.ask_start("other-admin", VISITORS, &theirs["preview_token"]),
    );
    let mut answers = [one.0, two.0];
    answers.sort_unstable();
    assert_eq!(answers, [202, 409], "{one:?} {two:?}");
}

#[tokio::test]
async fn backfill_refused_when_switch_off() {
    let api = Api::new(&["ada@new.example"], &[]).await;
    let preview = api.preview(VISITORS).await;
    let refused = async |reason: &str| {
        let (status, problem) = api
            .ask_start(ADMIN, VISITORS, &preview["preview_token"])
            .await;
        assert_eq!((status, &problem["reason"]), (409, &json!(reason)));
        let (status, problem) = api.ask_preview(ADMIN, VISITORS).await;
        assert_eq!((status, &problem["reason"]), (409, &json!(reason)));
    };
    api.w.switch(VISITORS, false).await;
    refused("source_off").await;
    // On for a statement the plugin does not make any more is not on.
    api.w.switch_with(VISITORS, true, "0123456789abcdef").await;
    refused("source_off").await;
    api.w.switch(VISITORS, true).await;
    api.w.plugin_off().await;
    refused("plugin_not_enabled").await;
    api.run_jobs().await;
    assert_eq!(api.count("person").await, 0);
    let (status, _) = api.ask_preview(ADMIN, "fxdep.nothing").await;
    assert_eq!(status, 404);
}

/// The worker dies between two pages: the next attempt goes on after the last record, and
/// nobody is created or counted twice.
#[tokio::test]
async fn a_backfill_goes_on_where_it_stopped() {
    let addresses: Vec<String> = (0..7).map(|i| format!("p{i}@new.example")).collect();
    let addresses: Vec<&str> = addresses.iter().map(String::as_str).collect();
    let api = Api::new(&addresses, &[]).await;
    let run = api.start(VISITORS).await;
    let failed = AtomicBool::new(false);
    let places = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&places);
    api.on_page(move |after| {
        seen.lock().unwrap().push(after.map(str::to_owned));
        if after == Some("3") && !failed.swap(true, Ordering::SeqCst) {
            return Err(DirectoryError::Unavailable);
        }
        Ok(())
    });
    api.run_jobs().await;
    let run = api.run(&run["id"]).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(
        numbers(&run, ["created", "erased", "known", "excluded"]),
        [7, 0, 0, 0]
    );
    assert_eq!(api.count("person").await, 7);
    let places: Vec<Option<String>> = places.lock().unwrap().clone();
    let places: Vec<Option<&str>> = places.iter().map(Option::as_deref).collect();
    assert_eq!(places, [None, Some("1"), Some("3"), Some("3"), Some("5")]);
}

/// A second worker that took the same run over (the first one was thought dead) cannot count or
/// create behind it.
#[tokio::test(flavor = "multi_thread")]
async fn two_workers_on_one_run_create_and_count_once() {
    // Neither the rows of a record nor its address can stop the second worker from counting the
    // first ones: nothing is written for them.
    let addresses: Vec<String> = (0..12)
        .map(|i| format!("p{i}@{}.example", if i < 6 { "burner" } else { "new" }))
        .collect();
    let addresses: Vec<&str> = addresses.iter().map(String::as_str).collect();
    let api = Api::new(&addresses, &[]).await;
    let run = api.start(VISITORS).await;
    sqlx::query(
        "INSERT INTO jobs.job SELECT (jsonb_populate_record(j, \
             jsonb_build_object('id', gen_random_uuid(), 'unique_key', NULL))).* \
         FROM jobs.job j",
    )
    .execute(api.w.fx.test.admin())
    .await
    .unwrap();
    // Both have read the same first page before either goes on.
    let readers = Arc::new(AtomicU32::new(0));
    let both = Arc::clone(&readers);
    api.on_page(move |after| {
        if after.is_none() {
            both.fetch_add(1, Ordering::SeqCst);
            let mut waited = 0;
            while both.load(Ordering::SeqCst) < 2 && waited < 500 {
                std::thread::sleep(std::time::Duration::from_millis(10));
                waited += 1;
            }
        }
        Ok(())
    });
    tokio::join!(api.run_jobs(), api.run_jobs());
    assert_eq!(readers.load(Ordering::SeqCst), 2);
    let run = api.run(&run["id"]).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(
        numbers(&run, ["created", "erased", "known", "excluded"]),
        [6, 0, 0, 6]
    );
    assert_eq!(api.count("person").await, 6);
    let ended = api
        .audited()
        .await
        .into_iter()
        .filter(|(a, _)| a == "directory.backfill.finished")
        .count();
    assert_eq!(ended, 1);
}

/// Switching the source or the plugin off ends the run: after it, nothing more is created. What
/// was added stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_backfill_stops_when_its_source_is_switched_off() {
    for off in ["source", "plugin"] {
        let api = Api::new(
            &[
                "a@new.example",
                "b@new.example",
                "c@new.example",
                "d@new.example",
                "e@new.example",
            ],
            &[],
        )
        .await;
        let run = api.start(VISITORS).await;
        let (enabled, admin) = (
            Arc::clone(&api.w.installed.0),
            api.w.fx.test.admin().clone(),
        );
        let whole = off == "plugin";
        api.on_page(move |after| {
            if after.is_some() {
                if whole {
                    enabled.store(false, Ordering::SeqCst);
                } else {
                    let admin = admin.clone();
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(async {
                            sqlx::query("UPDATE directory.creation_source SET enabled = false")
                                .execute(&admin)
                                .await
                                .unwrap();
                        });
                    });
                }
            }
            Ok(())
        });
        api.run_jobs().await;
        let run = api.run(&run["id"]).await;
        assert_eq!(run["state"], "stopped", "{off}: {run}");
        assert_eq!(api.count("person").await, 2, "{off}");
        let (_, last) = api.audited().await.pop().unwrap();
        assert_eq!(last["outcome"], "stopped");
    }
}

/// Somebody erased between the preview and the job stays erased.
#[tokio::test]
async fn an_erasure_after_the_preview_is_respected() {
    let api = Api::new(&["ada@new.example", "bo@new.example"], &[]).await;
    let run = api.start(VISITORS).await;
    api.erase("ada@new.example");
    api.run_jobs().await;
    let run = api.run(&run["id"]).await;
    assert_eq!(
        numbers(&run, ["created", "erased", "known", "excluded"]),
        [1, 1, 0, 0]
    );
    let ada = "SELECT count(*) FROM directory.identifier WHERE value_norm = 'ada@new.example'";
    assert_eq!(api.w.fx.count(ada).await, 0);
}

/// A record that left the plugin's list after the page was read is kept out: the plugin says so in
/// the transaction that would create it.
#[tokio::test]
async fn a_record_that_left_the_list_is_not_created() {
    let api = Api::new(
        &["ada@new.example", "bo@new.example", "cy@new.example"],
        &[],
    )
    .await;
    let run = api.start(VISITORS).await;
    api.still(|place| Ok(place != "1"));
    api.run_jobs().await;
    let run = api.run(&run["id"]).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(
        numbers(&run, ["created", "erased", "known", "excluded"]),
        [2, 0, 0, 1]
    );
    let bo = "SELECT count(*) FROM directory.identifier WHERE value_norm = 'bo@new.example'";
    assert_eq!(api.w.fx.count(bo).await, 0);
}

/// A record the Directory refuses is kept out and the others go on. A failure of a store is none
/// of the record's: the run waits and goes on with the same record.
#[tokio::test]
async fn a_record_that_is_refused_does_not_hold_the_others_up() {
    let api = Api::new(
        &["ada@new.example", "bo@new.example", "cy@new.example"],
        &[],
    )
    .await;
    let run = api.start(VISITORS).await;
    let asked = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&asked);
    api.still(move |place| match place {
        "0" => Err(DirectoryError::Invalid("no such record".to_owned())),
        "1" => Err(DirectoryError::Refused("a conflict".to_owned())),
        _ if counted.fetch_add(1, Ordering::SeqCst) < 4 => Err(DirectoryError::Unavailable),
        _ => Ok(true),
    });
    api.run_jobs().await;
    let run = api.run(&run["id"]).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(
        numbers(&run, ["created", "erased", "known", "excluded"]),
        [1, 0, 0, 2]
    );
    assert_eq!(asked.load(Ordering::SeqCst), 5);
}

/// A list that cannot be read ends the run as failed after the job's last attempt, and the
/// administrator can start again.
#[tokio::test]
async fn a_backfill_that_cannot_go_on_is_failed_and_can_be_started_again() {
    let api = Api::new(&["ada@new.example"], &[]).await;
    let run = api.start(VISITORS).await;
    api.on_page(|_| Err(DirectoryError::Unavailable));
    api.run_jobs().await;
    assert_eq!(api.run(&run["id"]).await["state"], "failed");
    api.on_page(|_| Ok(()));
    let run = api.start(VISITORS).await;
    api.run_jobs().await;
    assert_eq!(api.run(&run["id"]).await["state"], "finished");
    assert_eq!(api.count("person").await, 1);
}

/// A run whose job is gone does not block the source for ever.
#[tokio::test]
async fn a_run_without_a_job_gives_way_after_a_day() {
    let api = Api::new(&["ada@new.example"], &[]).await;
    let lost = api.start(VISITORS).await;
    for sql in [
        "DELETE FROM jobs.job",
        "UPDATE directory.creation_backfill SET moved_at = now() - interval '25 hours'",
    ] {
        sqlx::query(sql)
            .execute(api.w.fx.test.admin())
            .await
            .unwrap();
    }
    api.start(VISITORS).await;
    assert_eq!(api.run(&lost["id"]).await["state"], "failed");
}

#[tokio::test]
async fn agent_and_service_account_refused() {
    let api = Api::new(&["ada@new.example"], &[]).await;
    let preview = api.preview(VISITORS).await;
    for who in REFUSED {
        let (status, body) = api.ask_preview(who, VISITORS).await;
        assert_eq!(status, 403, "{who} previews: {body}");
        let (status, body) = api
            .ask_start(who, VISITORS, &preview["preview_token"])
            .await;
        assert_eq!(status, 403, "{who} starts: {body}");
        let path = format!("backfills/{}", preview["preview_token"].as_str().unwrap());
        let (status, body) = api.send(who, "GET", &path, None).await;
        assert_eq!(status, 403, "{who} reads: {body}");
    }
    // A preview is no back-fill.
    let path = format!("backfills/{}", preview["preview_token"].as_str().unwrap());
    let (status, _) = api.send(ADMIN, "GET", &path, None).await;
    assert_eq!(status, 404);
}

/// A purge of the plugin takes its back-fills too, and a run that is on its way creates nothing
/// more.
#[tokio::test]
async fn a_purge_of_the_plugin_ends_its_backfill() {
    let api = Api::new(&["ada@new.example"], &[]).await;
    api.start(VISITORS).await;
    let mut tx = api.w.fx.begin().await;
    api.w.writer("fxdep").purge_source(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(api.count("creation_backfill").await, 0);
    api.run_jobs().await;
    assert_eq!(api.count("person").await, 0);
}

/// While the Directory is purged nothing is previewed, started or created.
#[tokio::test]
async fn nothing_is_added_while_the_directory_is_purged() {
    let api = Api::new(&["ada@new.example"], &[]).await;
    let preview = api.preview(VISITORS).await;
    let run = api.start(VISITORS).await;
    sqlx::query("UPDATE directory.purge_fence SET purging_since = now()")
        .execute(api.w.fx.test.admin())
        .await
        .unwrap();
    let (status, _) = api.ask_preview(ADMIN, VISITORS).await;
    assert_eq!(status, 503);
    let (status, _) = api
        .ask_start(ADMIN, VISITORS, &preview["preview_token"])
        .await;
    assert_eq!(status, 503);
    api.run_jobs().await;
    assert_eq!(api.count("person").await, 0);
    assert_eq!(api.run(&run["id"]).await["state"], "failed");
}
