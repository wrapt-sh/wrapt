//! Fixtures of the privacy tests (SV7 G2b): a handler registered through `privacy_with`, a
//! composed app with an in-memory object store and a manual clock, and signed-in admins.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use serde_json::json;
use wrapt_app::{AppBuilder, Overrides, ProcessRole, build_with};
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Clock;
use wrapt_files::FilesConfig;
use wrapt_files::store::memory::MemoryStore;
use wrapt_jobs::Generation;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle};
use wrapt_testkit::{TestDb, manual_clock};

use super::settings::{Browser, SettingsApi};
use super::spec::Spec;
use super::{
    MAYA, TOM, TestApp, app_pool, config, grant_platform_roles, http_app, load_fixture_people,
};

/// The fixture module's name and its sweeper rule.
pub const MODULE: &str = "fx_privacy";
pub const RULE: &str = "fx_privacy.old_rows";
/// A job-enforced rule of the fixture: not overridable.
pub const JOB_RULE: &str = "fx_privacy.ledger";

#[derive(Default)]
struct State {
    erased: Vec<(SubjectIdentifiers, EraseMode)>,
    cutoffs: Vec<Cutoffs>,
}

/// A handler that holds three fictional rows about every subject: a personal one, an
/// organisation-wide one and one that needs the `revenue` data class.
pub struct Fixture {
    state: Mutex<State>,
}

impl Fixture {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::default()),
        })
    }

    fn s(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The subjects the handler erased, in order.
    pub fn erased(&self) -> Vec<(SubjectIdentifiers, EraseMode)> {
        self.s().erased.clone()
    }

    /// The cutoffs every `expire` call received.
    pub fn cutoffs(&self) -> Vec<Cutoffs> {
        self.s().cutoffs.clone()
    }
}

#[async_trait]
impl PrivacyHandler for Fixture {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        _cx: &PrivacyCtx,
        _s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        Ok(vec![Finding {
            store: "fx_privacy.row".to_owned(),
            relation: "text".to_owned(),
            count: if self.s().erased.is_empty() { 3 } else { 0 },
        }])
    }

    async fn export(
        &self,
        _cx: &PrivacyCtx,
        _s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let org = |classes: &[DataClass]| RowAcl {
            visibility: RowVisibility::Org,
            principals: Vec::new(),
            data_classes: classes.to_vec(),
            entity_id: None,
        };
        let mut bundle = ExportBundle::new(MODULE);
        bundle.sections.push(ExportSection {
            store: "fx_privacy.row".to_owned(),
            rows: vec![
                ExportRow {
                    acl: None,
                    data: json!({"marker": "personal-plain"}),
                },
                ExportRow {
                    acl: Some(org(&[])),
                    data: json!({"marker": "org-plain"}),
                },
                ExportRow {
                    acl: Some(org(&[DataClass::Revenue])),
                    data: json!({"marker": "revenue-secret"}),
                },
            ],
        });
        Ok(bundle)
    }

    async fn erase(
        &self,
        _cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        let first = self.s().erased.is_empty();
        self.s().erased.push((s.clone(), mode));
        let mut report = EraseReport::new();
        report.add(
            "fx_privacy.row",
            wrapt_privacy_api::EraseAction::Redacted,
            if first { 3 } else { 0 },
        );
        Ok(report)
    }

    async fn expire(
        &self,
        _cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        self.s().cutoffs.push(cutoffs.clone());
        let mut report = ExpireReport::new();
        report.add(RULE, "fx_privacy.row", 2);
        Ok(report)
    }
}

/// The fixture's entry: one sweeper rule and one job-enforced rule.
pub fn entry(fixture: Arc<Fixture>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .category(CategoryUse::new(
            Category::Work,
            "fictional work",
            LegalBasis::LegitimateInterest,
            &["fx_privacy.row"],
        ))
        .rule(RetentionRule::new(
            RULE,
            Category::Work,
            "fictional rows",
            Retention::Days(30),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            JOB_RULE,
            Category::Work,
            "fictional request ledger",
            Retention::Days(7),
            Enforcement::ModuleJob("fx_privacy.purge"),
        ))
        .handler(fixture)
}

/// An adapter in the shape of `src/modules/<m>.rs` that registers the fixture's entry.
pub fn adapter(fixture: Arc<Fixture>) -> super::Adapter {
    Box::new(move |app: &mut AppBuilder| {
        app.privacy_with(move |_| entry(fixture));
    })
}

/// The composed app with the fixture handler, signed-in Maya (admin) and Tom (member), a memory
/// object store and the manual clock.
pub struct PrivacyApi {
    pub api: SettingsApi,
    pub fixture: Arc<Fixture>,
    pub files: Arc<MemoryStore>,
}

impl PrivacyApi {
    pub async fn new() -> Self {
        let files = Arc::new(MemoryStore::new());
        Self::with_store(files.clone(), FilesConfig::new("hns-test"), files).await
    }

    /// As [`Self::new`] over the given store and configuration; `files` is the in-memory store
    /// the `files` field exposes (an unused one when `store` is another kind).
    pub async fn with_store(
        store: Arc<dyn wrapt_files::ObjectStore>,
        files_config: FilesConfig,
        files: Arc<MemoryStore>,
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let cfg = config(&test, &[]);
        let clock = manual_clock();
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let fixture = Fixture::new();
        let app = Box::pin(build_with(
            cfg,
            ProcessRole::Server,
            Overrides {
                db: Some(app_pool(&test).await),
                clock: Some(dyn_clock),
                files: Some((store, files_config)),
                extra: vec![adapter(fixture.clone())],
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        let t = TestApp { test, app, clock };
        load_fixture_people(&t).await;
        let cx = Ctx::system("privacy.test", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        let http = http_app(&t);
        let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
        let maya = Browser::login(&t, &http, MAYA).await;
        let tom = Browser::login(&t, &http, TOM).await;
        let api = SettingsApi {
            t,
            app: http,
            spec,
            maya,
            tom,
        };
        // The jobs definitions (queues, kinds, schedules) are what `wrapt-server migrate` syncs.
        api.t
            .app
            .jobs
            .sync(
                &api.t.app.platform.db,
                &Ctx::system("privacy.test", api.t.clock.clone()),
                Generation(1),
            )
            .await
            .unwrap();
        Self {
            api,
            fixture,
            files,
        }
    }

    pub fn t(&self) -> &TestApp {
        &self.api.t
    }

    /// Runs the workers until nothing is left, moving the manual clock through snoozes.
    pub async fn drain(&self) -> DrainReport {
        let t = self.t();
        drain_until_idle(
            &t.app.jobs,
            &t.app.platform.db,
            DrainOptions::new().with_clock(t.clock.clone()),
        )
        .await
        .unwrap()
    }

    pub fn advance_days(&self, days: i64) {
        self.t()
            .clock
            .advance(jiff::SignedDuration::from_hours(24 * days));
    }

    /// Moves the clock past the step-up window (15 minutes).
    pub fn lose_step_up(&self) {
        super::admin::advance(&self.api);
    }
}
