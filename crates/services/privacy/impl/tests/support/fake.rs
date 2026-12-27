//! A configurable fake `PrivacyHandler`: returns given findings, bundles and reports, fails
//! with `Unavailable` a given number of times, reports `pending`, or "commits" its side effect
//! and then fails (a crash after the commit).

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use serde_json::json;
use wrapt_core::time::Timestamp;
use wrapt_privacy_api::{
    Cutoffs, EraseAction, EraseMode, EraseReport, ExpireReport, ExportBundle, ExportRow,
    ExportSection, Finding, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    SubjectIdentifiers,
};

#[derive(Default)]
struct State {
    /// What `find` reports before the side effect is committed.
    before: Vec<Finding>,
    /// What `find` reports after it.
    after: Vec<Finding>,
    committed: bool,
    bundle: Option<ExportBundle>,
    erase_entries: Vec<(String, u64)>,
    expire_entries: Vec<(String, String, u64)>,
    /// `erase` fails with `Unavailable` this many more times (nothing committed).
    fail_erase: u32,
    /// The first `erase` commits its side effect, then fails with `Unavailable`.
    crash_after_commit: bool,
    invalid_erase: bool,
    /// The next `n` erase runs report a pending cleanup that ends at `pending_until`.
    pending_runs: u32,
    pending_until: Option<Timestamp>,
    /// When set, each pending run's deadline is the run's own clock plus this window (how
    /// threads reports a leased seat: `now + 30 days` on every attempt).
    pending_window: Option<jiff::SignedDuration>,
    fail_expire: u32,
    fail_find: u32,
    // Observations.
    find_calls: u32,
    erase_calls: u32,
    export_calls: u32,
    expire_calls: u32,
    erase_holds: Vec<LegalHolds>,
    expire_cutoffs: Vec<Cutoffs>,
    erase_modes: Vec<EraseMode>,
    seen_identifiers: Vec<SubjectIdentifiers>,
    seen_requests: Vec<Option<uuid::Uuid>>,
}

/// The fake. Clone the `Arc` to keep a handle for assertions.
pub struct Fake {
    module: &'static str,
    state: Mutex<State>,
}

impl Fake {
    pub fn new(module: &'static str) -> Arc<Self> {
        Arc::new(Self {
            module,
            state: Mutex::new(State::default()),
        })
    }

    fn s(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `find` reports `rows` rows of `<module>.items` before the erasure and none after.
    pub fn holds_rows(self: &Arc<Self>, rows: u64) -> Arc<Self> {
        let store = format!("{}.items", self.module);
        let mut s = self.s();
        s.before = vec![Finding {
            store: store.clone(),
            relation: "text".to_owned(),
            count: rows,
        }];
        s.after = vec![Finding {
            store,
            relation: "text".to_owned(),
            count: 0,
        }];
        s.erase_entries = vec![(format!("{}.items", self.module), rows)];
        drop(s);
        self.clone()
    }

    /// The bundle `export` returns: one section with `rows`.
    pub fn exports(self: &Arc<Self>, rows: Vec<ExportRow>) -> Arc<Self> {
        let mut b = ExportBundle::new(self.module);
        b.sections.push(ExportSection {
            store: format!("{}.items", self.module),
            rows,
        });
        self.s().bundle = Some(b);
        self.clone()
    }

    pub fn exports_plain(self: &Arc<Self>, n: usize) -> Arc<Self> {
        let rows = (0..n)
            .map(|i| ExportRow {
                acl: None,
                data: json!({"n": i}),
            })
            .collect();
        self.exports(rows)
    }

    pub fn expires(self: &Arc<Self>, rule: &str, store: &str, deleted: u64) -> Arc<Self> {
        self.s()
            .expire_entries
            .push((rule.to_owned(), store.to_owned(), deleted));
        self.clone()
    }

    pub fn fail_erase(self: &Arc<Self>, times: u32) -> Arc<Self> {
        self.s().fail_erase = times;
        self.clone()
    }

    pub fn crash_after_commit(self: &Arc<Self>) -> Arc<Self> {
        self.s().crash_after_commit = true;
        self.clone()
    }

    pub fn invalid_erase(self: &Arc<Self>) -> Arc<Self> {
        self.s().invalid_erase = true;
        self.clone()
    }

    pub fn pending_runs(self: &Arc<Self>, runs: u32, until: Option<Timestamp>) -> Arc<Self> {
        let mut s = self.s();
        s.pending_runs = runs;
        s.pending_until = until;
        drop(s);
        self.clone()
    }

    /// Like `pending_runs`, but each run reports `until = its own now + window`.
    pub fn pending_rolling(self: &Arc<Self>, runs: u32, window: jiff::SignedDuration) -> Arc<Self> {
        let mut s = self.s();
        s.pending_runs = runs;
        s.pending_window = Some(window);
        drop(s);
        self.clone()
    }

    pub fn fail_expire(self: &Arc<Self>, times: u32) -> Arc<Self> {
        self.s().fail_expire = times;
        self.clone()
    }

    pub fn fail_find(self: &Arc<Self>, times: u32) -> Arc<Self> {
        self.s().fail_find = times;
        self.clone()
    }

    pub fn find_calls(&self) -> u32 {
        self.s().find_calls
    }
    pub fn erase_calls(&self) -> u32 {
        self.s().erase_calls
    }
    pub fn export_calls(&self) -> u32 {
        self.s().export_calls
    }
    pub fn expire_calls(&self) -> u32 {
        self.s().expire_calls
    }
    pub fn erase_holds(&self) -> Vec<LegalHolds> {
        self.s().erase_holds.clone()
    }
    pub fn expire_cutoffs(&self) -> Vec<Cutoffs> {
        self.s().expire_cutoffs.clone()
    }
    pub fn erase_modes(&self) -> Vec<EraseMode> {
        self.s().erase_modes.clone()
    }
    pub fn seen_identifiers(&self) -> Vec<SubjectIdentifiers> {
        self.s().seen_identifiers.clone()
    }
    pub fn seen_requests(&self) -> Vec<Option<uuid::Uuid>> {
        self.s().seen_requests.clone()
    }
    pub fn committed(&self) -> bool {
        self.s().committed
    }
}

#[async_trait]
impl PrivacyHandler for Fake {
    fn module(&self) -> &'static str {
        self.module
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        assert!(cx.ctx.principal().is_system(), "handlers run as the system");
        let mut st = self.s();
        st.find_calls += 1;
        st.seen_identifiers.push(s.clone());
        if st.fail_find > 0 {
            st.fail_find -= 1;
            return Err(PrivacyError::Unavailable("find is down".to_owned()));
        }
        Ok(if st.committed {
            st.after.clone()
        } else {
            st.before.clone()
        })
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        _s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        assert!(cx.ctx.principal().is_system());
        let mut st = self.s();
        st.export_calls += 1;
        Ok(st
            .bundle
            .clone()
            .unwrap_or_else(|| ExportBundle::new(self.module)))
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        _s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        assert!(cx.ctx.principal().is_system());
        let mut st = self.s();
        st.erase_calls += 1;
        st.erase_holds.push(cx.holds.clone());
        st.erase_modes.push(mode);
        st.seen_requests.push(cx.request);
        if st.invalid_erase {
            return Err(PrivacyError::Invalid("cannot erase".to_owned()));
        }
        if st.fail_erase > 0 {
            st.fail_erase -= 1;
            return Err(PrivacyError::Unavailable("store is down".to_owned()));
        }
        // Idempotent: the first run that commits reports the counts, later runs report zeros.
        let first = !st.committed;
        st.committed = true;
        if st.crash_after_commit {
            st.crash_after_commit = false;
            return Err(PrivacyError::Unavailable(
                "connection lost after commit".to_owned(),
            ));
        }
        let mut report = EraseReport::new();
        if first {
            for (store, n) in st.erase_entries.clone() {
                report.add(store, EraseAction::Deleted, n);
            }
        }
        report.add(
            format!("{}.audit", self.module),
            EraseAction::Retained {
                reason: "legitimate interest".to_owned(),
            },
            2,
        );
        if st.pending_runs > 0 {
            st.pending_runs -= 1;
            let until = match st.pending_window {
                Some(w) => Some(Timestamp::from_jiff(cx.ctx.now().as_jiff() + w)),
                None => st.pending_until,
            };
            report.add_pending(format!("{}.blobs", self.module), 3, until);
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        assert!(cx.ctx.principal().is_system());
        assert_eq!(cx.request, None);
        let mut st = self.s();
        st.expire_calls += 1;
        st.expire_cutoffs.push(cutoffs.clone());
        if st.fail_expire > 0 {
            st.fail_expire -= 1;
            return Err(PrivacyError::Unavailable("store is down".to_owned()));
        }
        let mut report = ExpireReport::new();
        for (rule, store, deleted) in st.expire_entries.clone() {
            report.add(rule, store, deleted);
        }
        Ok(report)
    }
}
