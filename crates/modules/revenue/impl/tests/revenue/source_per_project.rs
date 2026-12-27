//! A source key is unique per project (PJ8h T2, ADR-0112 "Per-project uniqueness"): every key
//! lookup resolves `(project, key)`. Since PJ8h-2 the global `source_key_key` is gone, so two
//! projects can hold sources with one key.
//!
//! The project of a request is the explicit `project` parameter; with none, the sources the
//! caller reaches decide, and a key that two reachable sources share is `409
//! revenue.source_key_ambiguous` (never a silent pick). Isolation off: the first project wins.

use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
#[allow(non_upper_case_globals)]
const Revenue: DataClass = DataClass::Revenue;
use wrapt_core::principal::ProjectSet;
use wrapt_core::{Timestamp, Version};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, Project, ProjectDirectory, ProjectId, ProjectStatus, ProjectsError,
    ResolvedProject,
};
use wrapt_revenue::Service;
use wrapt_revenue_api::{
    ConfigQuery, CreateSource, PauseSource, ReplaySource, RevenueAdmin, RevenueConfig,
    RevenueError, SeatSettingsPatch,
};

use crate::support::{World, admin};

/// Projects `alpha` and `beta` beside the Default one.
#[derive(Default)]
struct Directory(Mutex<Vec<Project>>);

impl Directory {
    fn add(&self, id: Uuid, slug: &str) {
        let at: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
        self.0.lock().unwrap().push(Project {
            id: ProjectId::from_uuid(id),
            slug: slug.to_owned(),
            name: slug.to_owned(),
            description: String::new(),
            currency: "USD".to_owned(),
            status: ProjectStatus::Active,
            archived_at: None,
            version: Version::try_from(1).unwrap(),
            created_at: at,
            updated_at: at,
        });
    }
}

#[async_trait]
impl ProjectDirectory for Directory {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.slug == key || p.id.as_uuid().to_string() == key)
            .map(|p| ResolvedProject {
                project: p.clone(),
                renamed_from: None,
            }))
    }
}

struct Fixture {
    w: World,
    deps: wrapt_revenue::RevenueDeps,
    service: Service,
    alpha: Uuid,
    beta: Uuid,
}

async fn fixture() -> Fixture {
    fixture_in(World::new().await).await
}

async fn fixture_in(w: World) -> Fixture {
    let directory = Directory::default();
    directory.add(DEFAULT_PROJECT_ID, "default");
    let mut ids = Vec::new();
    for slug in ["alpha", "beta"] {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(w.test.admin())
            .await
            .unwrap();
        directory.add(id, slug);
        ids.push(id);
    }
    let mut deps = w.deps.clone();
    deps.projects = Some(std::sync::Arc::new(directory));
    let service = wrapt_revenue::service(deps.clone());
    Fixture {
        w,
        deps,
        service,
        alpha: ids[0],
        beta: ids[1],
    }
}

/// A source row with its seat settings; the seat key names the source, so a test can tell which
/// one a call reached.
async fn source(w: &World, key: &str, project: Uuid, seat_key: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
            reporting_timezone, project_id)
         VALUES ($1, $2, $2, $3, $4, '2024-11-20.acacia', 'usd', 'UTC', $5)",
    )
    .bind(id)
    .bind(key)
    .bind(Uuid::now_v7())
    .bind(format!("acct_{id}"))
    .bind(project)
    .execute(w.test.admin())
    .await
    .unwrap();
    sqlx::query("INSERT INTO revenue.seat_setting (source_id, seat_metadata_key) VALUES ($1, $2)")
        .bind(id)
        .bind(seat_key)
        .execute(w.test.admin())
        .await
        .unwrap();
    id
}

async fn status(w: &World, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM revenue.source WHERE id = $1")
        .bind(id)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn warehouse_id(w: &World, id: Uuid) -> String {
    sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE id = $1")
        .bind(id)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

fn pause() -> PauseSource {
    PauseSource { reason: None }
}

fn reaching(projects: &[Uuid]) -> wrapt_core::principal::Principal {
    admin(&[Revenue]).with_projects(ProjectSet::List(projects.to_vec()))
}

/// Two same-key sources, one per project.
async fn pair(f: &Fixture) -> (Uuid, Uuid) {
    let a = source(&f.w, "same", f.alpha, "a_tier").await;
    let b = source(&f.w, "same", f.beta, "b_tier").await;
    (a, b)
}

#[tokio::test]
async fn a_command_with_a_project_reaches_that_projects_source() {
    let f = fixture().await;
    let (a, b) = pair(&f).await;
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    // By slug, then by id.
    f.service
        .pause_source_in_project(&cx, "same", Some("beta"), pause())
        .await
        .unwrap();
    assert_eq!(
        (status(&f.w, a).await, status(&f.w, b).await),
        ("active".into(), "paused".into())
    );
    f.service
        .resume_source_in_project(&cx, "same", Some(&f.beta.to_string()))
        .await
        .unwrap();
    f.service
        .pause_source_in_project(&cx, "same", Some("alpha"), pause())
        .await
        .unwrap();
    assert_eq!(
        (status(&f.w, a).await, status(&f.w, b).await),
        ("paused".into(), "active".into())
    );
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_caller_in_project_b_cannot_see_or_command_project_as_source() {
    let f = fixture().await;
    let (a, b) = pair(&f).await;
    let cx_b = f.w.cx(reaching(&[f.beta]));
    // Naming the other project: 404, and nothing changed.
    assert_eq!(
        f.service
            .pause_source_in_project(&cx_b, "same", Some("alpha"), pause())
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );
    assert_eq!(
        f.service
            .seat_settings_in_project(&cx_b, "same", Some("alpha"))
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );
    assert_eq!(
        f.service
            .pull_source_in_project(&cx_b, "same", Some("alpha"))
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );
    assert_eq!(status(&f.w, a).await, "active");
    // Naming nothing: the key resolves among the sources the caller reaches, so it is B's.
    f.service
        .pause_source_in_project(&cx_b, "same", None, pause())
        .await
        .unwrap();
    assert_eq!(
        (status(&f.w, a).await, status(&f.w, b).await),
        ("active".into(), "paused".into())
    );
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn two_reachable_sources_with_one_key_and_no_project_are_ambiguous() {
    let f = fixture().await;
    let (a, b) = pair(&f).await;
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    let error = f
        .service
        .pause_source(&cx, "same", pause())
        .await
        .unwrap_err();
    assert_eq!(error, RevenueError::SourceKeyAmbiguous);
    assert_eq!(error.reason(), "source_key_ambiguous");
    assert_eq!(
        f.service.seat_settings(&cx, "same").await.unwrap_err(),
        RevenueError::SourceKeyAmbiguous
    );
    assert_eq!(
        (status(&f.w, a).await, status(&f.w, b).await),
        ("active".into(), "active".into())
    );
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn previous_client_requests_with_no_project_still_resolve_a_unique_key() {
    // A key held by one source is unambiguous, whoever asks and however many projects they reach
    // (B1).
    let f = fixture().await;
    let solo = source(&f.w, "solo", f.beta, "tier").await;
    let several = f.w.cx(reaching(&[f.alpha, f.beta]));
    f.service
        .pause_source(&several, "solo", pause())
        .await
        .unwrap();
    assert_eq!(status(&f.w, solo).await, "paused");
    f.service.resume_source(&several, "solo").await.unwrap();
    // The single reachable project.
    let only = f.w.cx(reaching(&[f.beta]));
    f.service
        .pause_source(&only, "solo", pause())
        .await
        .unwrap();
    // Isolation off (an unscoped caller).
    let off = f.w.cx(admin(&[Revenue]));
    f.service.resume_source(&off, "solo").await.unwrap();
    assert_eq!(status(&f.w, solo).await, "active");
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn with_isolation_off_the_first_project_wins_a_shared_key() {
    let f = fixture().await;
    let home = source(&f.w, "same", DEFAULT_PROJECT_ID, "home").await;
    let other = source(&f.w, "same", f.beta, "other").await;
    let off = f.w.cx(admin(&[Revenue]));
    f.service.pause_source(&off, "same", pause()).await.unwrap();
    assert_eq!(
        (status(&f.w, home).await, status(&f.w, other).await),
        ("paused".into(), "active".into())
    );
    // An explicit project still wins.
    f.service
        .pause_source_in_project(&off, "same", Some("beta"), pause())
        .await
        .unwrap();
    assert_eq!(status(&f.w, other).await, "paused");
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn seat_settings_resolve_by_project() {
    let f = fixture().await;
    pair(&f).await;
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    let read = |project: &'static str| {
        let (service, cx) = (&f.service, &cx);
        async move {
            service
                .seat_settings_in_project(cx, "same", Some(project))
                .await
                .unwrap()
        }
    };
    assert_eq!(read("alpha").await.seat_metadata_key, "a_tier");
    let beta = read("beta").await;
    assert_eq!(beta.seat_metadata_key, "b_tier");
    assert_eq!(beta.source, "same");
    let patched = f
        .service
        .patch_seat_settings_in_project(
            &cx,
            "same",
            Some("beta"),
            SeatSettingsPatch {
                seat_metadata_key: Some("b_changed".to_owned()),
                ..SeatSettingsPatch::default()
            },
            Some(beta.version),
        )
        .await
        .unwrap();
    assert_eq!(patched.seat_metadata_key, "b_changed");
    assert_eq!(
        read("alpha").await.seat_metadata_key,
        "a_tier",
        "alpha's row is untouched"
    );
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_replay_and_a_pull_queue_work_for_the_named_projects_source() {
    let f = fixture().await;
    let (a, b) = pair(&f).await;
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    f.service
        .pull_source_in_project(&cx, "same", Some("beta"))
        .await
        .unwrap();
    let pulled: Vec<(Uuid, bool)> =
        sqlx::query_as("SELECT id, last_pull_at IS NOT NULL FROM revenue.source")
            .fetch_all(f.w.test.admin())
            .await
            .unwrap();
    assert!(pulled.contains(&(b, true)) && pulled.contains(&(a, false)));
    let window = ReplaySource {
        from: "2026-01-01T00:00:00Z".parse().unwrap(),
        to: "2026-01-02T00:00:00Z".parse().unwrap(),
    };
    f.service
        .replay_source_in_project(&cx, "same", Some("alpha"), window)
        .await
        .unwrap();
    let jobs = wrapt_testkit::jobs::jobs_of_kind(&f.w.jobs, f.w.test.db(), "revenue.replay")
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    let args: Value = serde_json::to_value(&jobs[0].args).unwrap();
    assert_eq!(args["source_id"], json!(a));
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_revenue_proposal_names_the_project_of_the_key_among_the_callers_projects() {
    use wrapt_shell_api::{ProposalClass, ProposalId, ProposalState, ProposalView};
    let f = fixture().await;
    pair(&f).await;
    let cx_b = f.w.cx(reaching(&[f.beta]));
    let view = ProposalView {
        id: ProposalId::new(),
        key: "PC-9".parse().unwrap(),
        kind: "revenue.mapping".to_owned(),
        class: ProposalClass::EntityCreate,
        state: ProposalState::Pending,
        target: None,
        base_version: None,
        payload: json!({"kind": "mapping", "source": "same", "customer_id": "cus_X1",
                        "company_key": "C-1", "account_ref": "quince:ws_1", "evidence": "Same billing domain"}),
        edits: None,
        validated: None,
        applied: None,
        proposer: cx_b.actor().clone(),
        created_by: cx_b.actor().user_id(),
    };
    let handlers = wrapt_revenue::apply_handlers(&f.w.late);
    let handler = handlers
        .iter()
        .find(|h| h.kind() == "revenue.mapping")
        .unwrap();
    assert_eq!(
        handler.destination_project(&cx_b, &view).await.unwrap(),
        Some(f.beta)
    );
    // A caller who reaches both projects has no project to name: the key is ambiguous.
    let both = f.w.cx(reaching(&[f.alpha, f.beta]));
    assert!(handler.destination_project(&both, &view).await.is_err());
}

#[tokio::test]
async fn creating_a_source_checks_the_key_in_its_own_project() {
    let f = fixture().await;
    let first = source(&f.w, "same", DEFAULT_PROJECT_ID, "tier").await;
    let cx = f.w.cx(reaching(&[DEFAULT_PROJECT_ID, f.alpha, f.beta]));
    let connect = |n: u128, account: &str| {
        let id = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_00d0_0000 + n);
        f.w.integrations
            .add_stripe(id, account, &json!({"account_id": account}));
        CreateSource {
            connection_id: id,
            key: Some("same".to_owned()),
            label: None,
            project: None,
        }
    };
    // The same key in the same project is refused ...
    let mut same_project = connect(1, "acct_NEW1");
    same_project.project = Some("default".to_owned());
    let refused = f
        .service
        .create_source(&cx, same_project)
        .await
        .unwrap_err();
    assert!(matches!(refused, RevenueError::Invalid(_)), "{refused:?}");
    // ... and in another project it is a second source with its own warehouse identity.
    let mut input = connect(2, "acct_NEW2");
    input.project = Some("beta".to_owned());
    let created = f.service.create_source(&cx, input).await.unwrap();
    assert_eq!(created.key, "same");
    assert_eq!(created.project_id, Some(f.beta));
    let id = created.id;
    assert_ne!(id, first);
    assert_eq!(warehouse_id(&f.w, first).await, "same");
    assert_eq!(
        warehouse_id(&f.w, id).await,
        format!("same_{}", id.simple())
    );
    // The Stripe account stays unique workspace-wide.
    let mut again = connect(3, "acct_NEW2");
    again.project = Some("alpha".to_owned());
    assert!(matches!(
        f.service.create_source(&cx, again).await.unwrap_err(),
        RevenueError::Invalid(_)
    ));
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn two_projects_create_sources_with_the_same_key() {
    let f = fixture().await;
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    let create = |n: u128, account: &str, project: &str| {
        let id = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_00e0_0000 + n);
        f.w.integrations
            .add_stripe(id, account, &json!({"account_id": account}));
        CreateSource {
            connection_id: id,
            key: Some("shared".to_owned()),
            label: None,
            project: Some(project.to_owned()),
        }
    };
    let a = f
        .service
        .create_source(&cx, create(1, "acct_TWO1", "alpha"))
        .await
        .unwrap();
    let b = f
        .service
        .create_source(&cx, create(2, "acct_TWO2", "beta"))
        .await
        .unwrap();
    assert_eq!((a.key.as_str(), b.key.as_str()), ("shared", "shared"));
    assert_eq!((a.project_id, b.project_id), (Some(f.alpha), Some(f.beta)));
    assert_ne!(a.id, b.id);
    // No project: a caller reaching both is told the key is ambiguous; nothing is written.
    let error = f
        .service
        .pause_source(&cx, "shared", pause())
        .await
        .unwrap_err();
    assert_eq!(error, RevenueError::SourceKeyAmbiguous);
    assert_eq!(error.reason(), "source_key_ambiguous");
    assert_eq!(
        (status(&f.w, a.id).await, status(&f.w, b.id).await),
        ("active".into(), "active".into())
    );
    // With a project the key resolves.
    f.service
        .pause_source_in_project(&cx, "shared", Some("beta"), pause())
        .await
        .unwrap();
    assert_eq!(
        (status(&f.w, a.id).await, status(&f.w, b.id).await),
        ("active".into(), "paused".into())
    );
    f.w.test.close().await.unwrap();
}

/// The pre-check of the connect flow misses a same-key source that commits after it: here a
/// trigger inserts the rival inside the create's own transaction, just before its insert. The
/// insert then fails on `source_project_key` (the only unique on the key since PJ8h-2), which
/// must read as `already_connected` on `/key`, not as an unavailable store.
#[tokio::test]
async fn a_lost_race_on_the_project_key_reads_as_already_connected() {
    let f = fixture().await;
    sqlx::raw_sql(
        "CREATE FUNCTION revenue.pj8h2_rival() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF NEW.label = 'racer' THEN
             INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version,
                 currency, reporting_timezone, project_id)
             VALUES (gen_random_uuid(), NEW.key, 'rival', gen_random_uuid(), 'acct_RIVAL',
                 '2024-11-20.acacia', 'usd', 'UTC', NEW.project_id);
           END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER pj8h2_rival BEFORE INSERT ON revenue.source
           FOR EACH ROW EXECUTE FUNCTION revenue.pj8h2_rival();",
    )
    .execute(f.w.test.admin())
    .await
    .unwrap();
    let cx = f.w.cx(reaching(&[f.alpha]));
    let id = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_00f0_0001);
    f.w.integrations
        .add_stripe(id, "acct_RACER", &json!({"account_id": "acct_RACER"}));
    let error = f
        .service
        .create_source(
            &cx,
            CreateSource {
                connection_id: id,
                key: Some("raced".to_owned()),
                label: Some("racer".to_owned()),
                project: Some("alpha".to_owned()),
            },
        )
        .await
        .unwrap_err();
    let RevenueError::Invalid(fields) = &error else {
        panic!("{error:?}")
    };
    assert_eq!(fields[0].pointer, "/key");
    assert_eq!(fields[0].code, "already_connected");
    // The create rolled back, rival included.
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.source WHERE key = 'raced'")
        .fetch_one(f.w.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0);
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_demo_seed_conflicts_per_project() {
    let f = fixture().await;
    // A source of another project already uses the key `demo`.
    let theirs = source(&f.w, "demo", f.beta, "tier").await;
    let id = wrapt_revenue::ensure_demo_source(&f.w.deps).await.unwrap();
    assert_ne!(
        id, theirs,
        "the seed made its own source in the first project"
    );
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM revenue.source WHERE id = $1")
        .bind(id)
        .fetch_one(f.w.test.admin())
        .await
        .unwrap();
    assert_eq!(project, DEFAULT_PROJECT_ID);
    // Idempotent: the second run finds it by (project, key), not the other project's row.
    assert_eq!(
        wrapt_revenue::ensure_demo_source(&f.w.deps).await.unwrap(),
        id
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.source WHERE key = 'demo'")
        .fetch_one(f.w.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 2);
    f.w.test.close().await.unwrap();
}

// ---- PJ8h T3: the methods that take a project, and the keys of jobs and refs -------------------

async fn link_rows(w: &World, id: Uuid, customer: &str) -> Vec<Option<String>> {
    sqlx::query_scalar(
        "SELECT account_ref FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to IS NULL",
    )
    .bind(id)
    .bind(customer)
    .fetch_all(w.test.admin())
    .await
    .unwrap()
}

/// A customer state row, so the customer is known to Revenue (a link needs a known customer).
async fn known(w: &World, source: Uuid, customer: &str) {
    sqlx::query(
        "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, currency)
         VALUES ($1, $2, 100, 'paying', 'usd')",
    )
    .bind(source)
    .bind(customer)
    .execute(w.test.admin())
    .await
    .unwrap();
}

fn account(text: &str) -> wrapt_revenue_api::LinkCustomer {
    wrapt_revenue_api::LinkCustomer {
        account_ref: Some(text.to_owned()),
        company_key: None,
    }
}

#[tokio::test]
async fn link_and_unlink_a_customer_act_on_the_named_projects_source() {
    let f = fixture().await;
    let (a, b) = pair(&f).await;
    for source in [a, b] {
        known(&f.w, source, "cus_DT7cSame01").await;
    }
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    for (project, text) in [("alpha", "ns:acct_a"), ("beta", "ns:acct_b")] {
        f.service
            .link_customer_in_project(&cx, "same", Some(project), "cus_DT7cSame01", account(text))
            .await
            .unwrap();
    }
    assert_eq!(
        link_rows(&f.w, a, "cus_DT7cSame01").await,
        [Some("ns:acct_a".to_owned())]
    );
    assert_eq!(
        link_rows(&f.w, b, "cus_DT7cSame01").await,
        [Some("ns:acct_b".to_owned())]
    );
    f.service
        .unlink_customer_in_project(&cx, "same", Some("beta"), "cus_DT7cSame01")
        .await
        .unwrap();
    assert!(link_rows(&f.w, b, "cus_DT7cSame01").await.is_empty());
    assert_eq!(link_rows(&f.w, a, "cus_DT7cSame01").await.len(), 1);
    // Without a project the two reachable sources are ambiguous, and nothing is written.
    assert_eq!(
        f.service
            .link_customer_in_project(&cx, "same", None, "cus_DT7cSame01", account("ns:x"))
            .await
            .unwrap_err(),
        RevenueError::SourceKeyAmbiguous
    );
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn accepting_a_suggestion_applies_it_to_the_named_projects_source_only() {
    let f = fixture().await;
    let (a, b) = pair(&f).await;
    for source in [a, b] {
        known(&f.w, source, "cus_DT7cSame02").await;
    }
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    let mut ids = Vec::new();
    for source in [a, b] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO revenue.link_suggestion (id, source_id, stripe_customer_id, account_ref, reason, score)
             VALUES ($1, $2, 'cus_DT7cSame02', 'ns:suggested', 'name_match', 0.9)",
        )
        .bind(id)
        .bind(source)
        .execute(f.w.test.admin())
        .await
        .unwrap();
        ids.push(id);
    }
    f.service
        .accept_suggestion_in_project(
            &cx,
            "same",
            Some("beta"),
            "cus_DT7cSame02",
            wrapt_revenue_api::AcceptSuggestion {
                suggestion_id: ids[1],
            },
        )
        .await
        .unwrap();
    assert_eq!(
        link_rows(&f.w, b, "cus_DT7cSame02").await,
        [Some("ns:suggested".to_owned())]
    );
    assert!(link_rows(&f.w, a, "cus_DT7cSame02").await.is_empty());
    // A's suggestion is not reachable through B's project.
    assert_eq!(
        f.service
            .accept_suggestion_in_project(
                &cx,
                "same",
                Some("beta"),
                "cus_DT7cSame02",
                wrapt_revenue_api::AcceptSuggestion {
                    suggestion_id: ids[0]
                },
            )
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_backfill_request_keys_its_job_on_the_warehouse_id() {
    let f = fixture().await;
    let (_, b) = pair(&f).await;
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    // The jobs registry of the test world is the real one; the sources are not connected, so the
    // request only queues the job.
    f.service
        .backfill_source_in_project(
            &cx,
            "same",
            Some("beta"),
            wrapt_revenue_api::BackfillSource { object_kind: None },
        )
        .await
        .unwrap();
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT unique_key FROM jobs.job WHERE kind = 'revenue.backfill' ORDER BY unique_key",
    )
    .fetch_all(f.w.test.admin())
    .await
    .unwrap();
    assert_eq!(keys, [format!("backfill:same_{}", b.simple())]);
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_customer_detail_opens_in_the_named_project() {
    let Some((w, _)) = crate::reads::world("spp_customer").await else {
        return;
    };
    let f = fixture_in(w).await;
    // A second `demo` in another project has no marts rows at all.
    let other = source(&f.w, "demo", f.beta, "tier").await;
    let cx = f.w.cx(reaching(&[DEFAULT_PROJECT_ID, f.beta]));
    let detail = f
        .service
        .customer_in_project(&cx, "demo", "cus_DT7cRdB", Some("default"))
        .await
        .unwrap();
    assert_eq!(detail.customer.customer.source, "demo");
    assert_eq!(
        f.service
            .customer_in_project(&cx, "demo", "cus_DT7cRdB", Some("beta"))
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );
    assert_eq!(
        f.service
            .customer_in_project(&cx, "demo", "cus_DT7cRdB", None)
            .await
            .unwrap_err(),
        RevenueError::SourceKeyAmbiguous
    );
    let _ = other;
    f.w.test.close().await.unwrap();
}

/// A world of two same-key sources, each with its own catalog rows.
#[tokio::test]
async fn the_catalog_of_a_project_reads_its_own_sources_warehouse_rows() {
    use wrapt_revenue::raw::Table;
    use wrapt_revenue_api::RevenueCatalog;
    let Some(w) = World::with_clickhouse("spp_catalog").await else {
        return;
    };
    w.gate(true).await;
    let f = fixture_in(w).await;
    let (a, b) = pair(&f).await;
    let wh = |id: Uuid, key: &str| {
        if key == "same" && id == b {
            format!("same_{}", b.simple())
        } else {
            "same".to_owned()
        }
    };
    let price = |id: &str, nickname: &str| {
        json!({"id": id, "object": "price", "created": 1_790_000_000, "active": true,
               "currency": "usd", "unit_amount": 900, "unit_amount_decimal": "900",
               "billing_scheme": "per_unit", "type": "recurring", "product": "prod_DT7cSame",
               "recurring": {"interval": "month", "interval_count": 1, "usage_type": "licensed"},
               "nickname": nickname, "metadata": {}})
    };
    for (id, nickname) in [(a, "Alpha monthly"), (b, "Beta monthly")] {
        let src = wrapt_revenue::raw::SourceRef {
            id,
            key: wh(id, "same"),
        };
        crate::mapping::put(
            &f.w,
            &src,
            Table::Prices,
            &price("price_DT7cSame01", nickname),
        )
        .await;
        crate::mapping::put(
            &f.w,
            &src,
            Table::Products,
            &json!({"id": "prod_DT7cSame", "object": "product", "created": 1_790_000_000,
                    "active": true, "name": "Same product", "metadata": {}}),
        )
        .await;
    }
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    for (project, nickname) in [("alpha", "Alpha monthly"), ("beta", "Beta monthly")] {
        let got = f
            .service
            .catalog_price_in_project(&cx, Some(project), Some("same"), "price_DT7cSame01", None)
            .await
            .unwrap();
        assert_eq!(got.nickname.as_deref(), Some(nickname), "{project}");
        assert_eq!(
            got.source_key, "same",
            "the public key, not the warehouse id"
        );
    }
    // PJ8h: the row id reads the right source's price, and a system caller (the CRM consumer)
    // names the project to resolve a key.
    for (id, project, nickname) in [(a, "alpha", "Alpha monthly"), (b, "beta", "Beta monthly")] {
        let got = f
            .service
            .catalog_price_by_source_id(&cx, id, "price_DT7cSame01", None)
            .await
            .unwrap();
        assert_eq!(got.nickname.as_deref(), Some(nickname));
        assert_eq!(got.source_id, Some(id));
        let sys = f
            .service
            .catalog_price_in_project(
                &f.w.system_cx(),
                Some(project),
                Some("same"),
                "price_DT7cSame01",
                None,
            )
            .await
            .unwrap();
        assert_eq!(sys.source_id, Some(id), "{project}");
    }
    assert_eq!(
        f.service
            .catalog_price_by_source_id(&cx, Uuid::from_u128(9), "price_DT7cSame01", None)
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );
    f.w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_proposal_names_the_customer_entity_by_the_warehouse_id_in_the_sources_project() {
    #[allow(non_upper_case_globals)]
    const Class: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
    let f = fixture().await;
    let (a, b) = pair(&f).await;
    for source in [a, b] {
        known(&f.w, source, "cus_DT7cSame03").await;
    }
    let late = wrapt_revenue::LateRevenue::new();
    late.set(f.deps.clone());
    let handlers = wrapt_revenue::apply_handlers(&late);
    let handler = handlers
        .iter()
        .find(|h| h.kind() == "revenue.mapping")
        .unwrap();
    let mut refs = Vec::new();
    for (project, source) in [(f.alpha, a), (f.beta, b)] {
        let cx =
            f.w.cx(admin(&[Class]).with_projects(ProjectSet::List(vec![project])));
        let view = crate::agents::view(
            "revenue.mapping",
            json!({"kind": "mapping", "source": "same", "customer_id": "cus_DT7cSame03", "account_ref": "ns:acct", "evidence": "Fictional."}),
        );
        let applied = crate::agents::apply(handler, &cx, &view).await.unwrap();
        refs.push(applied.created_ref.unwrap().to_string());
        let entity_project: Option<Uuid> =
            sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
                .bind(applied.created_id.unwrap())
                .fetch_one(f.w.test.admin())
                .await
                .unwrap();
        assert_eq!(entity_project, Some(project));
        assert_eq!(link_rows(&f.w, source, "cus_DT7cSame03").await.len(), 1);
    }
    // The first source keeps the ref it always had; the second one's is unambiguous.
    assert_eq!(refs[0], "stripe:same:cus_DT7cSame03");
    assert_eq!(
        refs[1],
        format!("stripe:same_{}:cus_DT7cSame03", b.simple())
    );
    f.w.test.close().await.unwrap();
}

/// One price override, one MRR override and one exclusion on a source, each tagged with `tag`.
async fn config_rows(w: &World, source: Uuid, tag: &str) {
    sqlx::query("INSERT INTO revenue.price_override (id, source_id, price_id) VALUES ($1, $2, $3)")
        .bind(Uuid::now_v7())
        .bind(source)
        .bind(format!("price_{tag}"))
        .execute(w.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO revenue.mrr_override (id, source_id, stripe_subscription_id, stripe_customer_id,
            mrr_cents, currency, effective_from, reason)
         VALUES ($1, $2, $3, 'cus_x', 100, 'usd', now(), 'test')",
    )
    .bind(Uuid::now_v7())
    .bind(source)
    .bind(format!("sub_{tag}"))
    .execute(w.test.admin())
    .await
    .unwrap();
    sqlx::query("INSERT INTO revenue.exclusion (id, source_id, pattern) VALUES ($1, $2, $3)")
        .bind(Uuid::now_v7())
        .bind(source)
        .bind(format!("pat_{tag}"))
        .execute(w.test.admin())
        .await
        .unwrap();
}

/// The tags (`a`, `b`) of the rows the three configuration lists return.
async fn config_tags(f: &Fixture, cx: &wrapt_core::Ctx, q: &ConfigQuery) -> Vec<Vec<String>> {
    let mut price: Vec<String> = f
        .service
        .list_price_overrides(cx, q)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|r| r.price_id)
        .collect();
    let mut mrr: Vec<String> = f
        .service
        .list_mrr_overrides(cx, q)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|r| r.stripe_subscription_id)
        .collect();
    let mut ex: Vec<String> = f
        .service
        .list_exclusions(cx, q)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|r| r.pattern)
        .collect();
    price.sort();
    mrr.sort();
    ex.sort();
    vec![price, mrr, ex]
}

fn tags(t: &str) -> Vec<Vec<String>> {
    vec![
        vec![format!("price_{t}")],
        vec![format!("sub_{t}")],
        vec![format!("pat_{t}")],
    ]
}

#[tokio::test]
async fn configuration_lists_of_same_key_sources_stay_in_the_callers_projects() {
    let f = fixture().await;
    let (a, b) = pair(&f).await;
    config_rows(&f.w, a, "a").await;
    config_rows(&f.w, b, "b").await;
    // A caller of project alpha never sees beta's rows, named source or not.
    let cx_a = f.w.cx(reaching(&[f.alpha]));
    assert_eq!(
        config_tags(&f, &cx_a, &ConfigQuery::default()).await,
        tags("a")
    );
    let named = ConfigQuery {
        source: Some("same".into()),
        ..ConfigQuery::default()
    };
    assert_eq!(config_tags(&f, &cx_a, &named).await, tags("a"));
    // A caller of both projects who names the project and the key gets that project's rows, with
    // no false ambiguity.
    let cx = f.w.cx(reaching(&[f.alpha, f.beta]));
    let in_beta = ConfigQuery {
        project: Some("beta".into()),
        source: Some("same".into()),
        ..ConfigQuery::default()
    };
    assert_eq!(config_tags(&f, &cx, &in_beta).await, tags("b"));
    let only_beta = ConfigQuery {
        project: Some("beta".into()),
        ..ConfigQuery::default()
    };
    assert_eq!(config_tags(&f, &cx, &only_beta).await, tags("b"));
    f.w.test.close().await.unwrap();
}

/// A copy of the fixture's `demo` rows under another warehouse id, so two same-key sources hold
/// customers with equal MRR.
async fn copy_demo_rows(w: &World, wh: &str) {
    let ch = w.ch.as_ref().unwrap();
    let db = crate::marts::build_db(ch, 1);
    for (table, columns) in [
        (
            "subscription_mrr_events",
            "subscription_id, customer_id, event_ts, mrr_delta, reason, state_kind, customer_mrr_after, origin, invoice_id",
        ),
        (
            "subscription_mrr",
            "subscription_id, customer_id, status, currency, mrr, quantity, paid_seats, free_seats, unlimited_lines, subscription_created_at",
        ),
        (
            "customer_snapshot",
            "customer_id, email, customer_name, status, current_mrr, total_quantity, currency",
        ),
    ] {
        let sql = format!(
            "INSERT INTO `{db}`.{table} (source_id, {columns}) SELECT '{wh}', {columns} FROM `{db}`.{table} WHERE source_id = 'demo'"
        );
        ch.handle.client().query_raw(&sql).execute().await.unwrap();
    }
}

#[tokio::test]
async fn customer_pages_advance_across_equal_mrr_customers_of_two_same_key_sources() {
    use wrapt_revenue_api::{CustomerQuery, RevenueReads};
    let Some((w, _)) = crate::reads::world("spp_cursor").await else {
        return;
    };
    let f = fixture_in(w).await;
    let other = source(&f.w, "demo", f.beta, "tier").await;
    copy_demo_rows(&f.w, &warehouse_id(&f.w, other).await).await;
    let cx = f.w.cx(reaching(&[DEFAULT_PROJECT_ID, f.beta]));
    let mut seen = Vec::new();
    let mut cursor = None;
    for _ in 0..20 {
        let page = f
            .service
            .customers(
                &cx,
                &CustomerQuery {
                    project: Some("all".into()),
                    limit: Some(1),
                    cursor: cursor.clone(),
                    ..CustomerQuery::default()
                },
            )
            .await
            .unwrap();
        for item in &page.items {
            seen.push((item.mrr_cents, item.customer.customer_id.clone()));
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    // C 7000, D and E 5000, B 4000: each in both sources, every one exactly twice, no repeat loop.
    assert_eq!(seen.len(), 8, "{seen:?}");
    let mut counts = std::collections::BTreeMap::new();
    for key in &seen {
        *counts.entry(key.clone()).or_insert(0) += 1;
    }
    assert!(counts.values().all(|n| *n == 2), "{seen:?}");
    f.w.test.close().await.unwrap();
}

/// Copies customer D of `demo` under `wh` as `cus_DT7cOnlyB`: a customer only that source has.
async fn copy_customer_only_in(w: &World, wh: &str) {
    let ch = w.ch.as_ref().unwrap();
    let db = crate::marts::build_db(ch, 1);
    for (table, columns) in [
        (
            "subscription_mrr_events",
            "subscription_id, event_ts, mrr_delta, reason, state_kind, customer_mrr_after, origin, invoice_id",
        ),
        (
            "subscription_mrr",
            "subscription_id, status, currency, mrr, quantity, paid_seats, free_seats, unlimited_lines, subscription_created_at",
        ),
        (
            "customer_snapshot",
            "email, customer_name, status, current_mrr, total_quantity, currency",
        ),
    ] {
        let sql = format!(
            "INSERT INTO `{db}`.{table} (source_id, customer_id, {columns}) SELECT '{wh}', 'cus_DT7cOnlyB', {columns} FROM `{db}`.{table} WHERE source_id = 'demo' AND customer_id = 'cus_DT7cRdD'"
        );
        ch.handle.client().query_raw(&sql).execute().await.unwrap();
    }
}

#[tokio::test]
async fn a_customer_opens_by_a_reference_that_names_the_warehouse_id() {
    let Some((w, _)) = crate::reads::world("spp_ref").await else {
        return;
    };
    let f = fixture_in(w).await;
    let other = source(&f.w, "demo", f.beta, "tier").await;
    let wh = warehouse_id(&f.w, other).await;
    assert_ne!(wh, "demo");
    copy_customer_only_in(&f.w, &wh).await;
    let both = f.w.cx(reaching(&[DEFAULT_PROJECT_ID, f.beta]));
    // `stripe:<warehouse id>:<customer>`, as a proposal makes it: the segment is no key.
    let got = f
        .service
        .customer_in_project(&both, &wh, "cus_DT7cOnlyB", None)
        .await
        .unwrap();
    assert_eq!(got.customer.customer.source, "demo");
    // A shared key with no project is still ambiguous; naming the project decides.
    assert_eq!(
        f.service
            .customer_in_project(&both, "demo", "cus_DT7cRdD", None)
            .await
            .unwrap_err(),
        RevenueError::SourceKeyAmbiguous
    );
    f.service
        .customer_in_project(&both, "demo", "cus_DT7cRdD", Some("default"))
        .await
        .unwrap();
    assert_eq!(
        f.service
            .customer_in_project(&both, "demo", "cus_DT7cOnlyB", Some("default"))
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );
    // A caller who does not reach the source's project never confirms it.
    let alone = f.w.cx(reaching(&[DEFAULT_PROJECT_ID]));
    assert_eq!(
        f.service
            .customer_in_project(&alone, &wh, "cus_DT7cOnlyB", None)
            .await
            .unwrap_err(),
        RevenueError::NotFound
    );
    // A caller of beta alone opens it too, by the warehouse id or by the key.
    let beta = f.w.cx(reaching(&[f.beta]));
    f.service
        .customer_in_project(&beta, &wh, "cus_DT7cOnlyB", None)
        .await
        .unwrap();
    f.service
        .customer_in_project(&beta, "demo", "cus_DT7cOnlyB", None)
        .await
        .unwrap();
    f.w.test.close().await.unwrap();
}
