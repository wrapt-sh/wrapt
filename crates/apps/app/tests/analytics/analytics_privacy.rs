//! The analytics C15 handler (DT3b B5; plan DT3 D23; ADR-0061 "Erasure", ADR-0068,
//! ADR-0019): `erase` with its tombstones, `erased_subjects` and request ledger, the weekly delete
//! and the weekly purge, `find`, `export`, `expire`, the race with the identity job and the
//! registration with SV7's privacy service.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and `WRAPT_TEST_S3_*` (each
//! test skips without them and fails under `CI`). Time is a manual clock; ClickHouse keeps its own
//! `_inserted_at` and part times (the real time). Every id, address and number is fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Value, json};
use support::analytics_world::{
    World, consent, event as base_event, ms, uuid, world, world_with_files,
};
use uuid::Uuid;
use wrapt_analytics::{
    AnalyticsPrivacy, Candidate, IdentityDeps, TombstoneKind, anonymous_candidates,
    run_erasure_delete, run_erasure_purge, run_identity, tombstoned_among, user_candidates,
};
use wrapt_analytics_ingest::ids::{person_id_for_anonymous, person_id_for_user};
use wrapt_analytics_ingest::rows::{EventRow, IdentifyPiiRow};
use wrapt_core::principal::DataClass;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock as _;
use wrapt_core::{Ctx, Timestamp};
use wrapt_privacy_api::{
    Cutoffs, EraseAction, EraseMode, EraseReport, ExportBundle, LegalHolds, PrivacyCtx,
    PrivacyError, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};

const NS: &str = "acme.example";
const DAY: &str = "2026-10-26T10:00:00Z";
const EARLIER: &str = "2026-10-12T09:00:00Z";
const EARLIEST: &str = "2026-10-05T09:00:00Z";
const ADA_EMAIL: &str = "ada@acme.example";
/// Ada's and Bob's Wrapt user ids (C15 user ids are UUIDs).
const ADA: Uuid = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_00a1);
const BOB: Uuid = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_00b2);
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

struct Fx {
    w: World,
    cx: Ctx,
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        Self::from(world(name).await?).await
    }

    async fn new_with_files(name: &str) -> Option<Self> {
        Self::from(world_with_files(name).await?).await
    }

    async fn from(w: World) -> Option<Self> {
        let cx = Ctx::system("privacy-test", w.t.clock.clone());
        sqlx::query(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             VALUES ('acme-web', 'Acme web', 'web', 'acme.example', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01')",
        )
        .execute(w.t.test.admin())
        .await
        .unwrap();
        Some(Self { w, cx })
    }

    fn pg(&self) -> &sqlx::PgPool {
        self.w.t.test.admin()
    }

    fn deps(&self) -> wrapt_analytics::AnalyticsDeps {
        self.w.deps_with(self.w.handle.clone())
    }

    fn identity_deps(&self) -> IdentityDeps {
        let p = &self.w.t.app.platform;
        IdentityDeps {
            base: self.deps(),
            events: p.events.clone(),
            privacy: Some(Arc::new(p.privacy.clone())),
            email_pepper: None,
        }
    }

    fn handler(&self) -> AnalyticsPrivacy {
        AnalyticsPrivacy::new(self.deps())
    }

    fn pcx(&self, request: Option<Uuid>, holds: LegalHolds) -> PrivacyCtx {
        PrivacyCtx::system("analytics", self.w.t.clock.clone(), holds, request)
    }

    async fn run_identity(&self) {
        run_identity(&self.identity_deps(), &self.cx).await.unwrap();
    }

    async fn events(&self, rows: &[EventRow]) {
        self.w.ch_events(rows).await;
    }

    async fn ch<T>(&self, sql: &str) -> Vec<T>
    where
        T: for<'a> clickhouse::Row<Value<'a> = T> + serde::de::DeserializeOwned + 'static,
    {
        self.w
            .handle
            .client()
            .query_raw(&sql.replace("{db}", &self.w.db))
            .fetch_all::<T>()
            .await
            .unwrap()
    }

    async fn exec(&self, sql: &str) {
        self.w
            .handle
            .execute(&sql.replace("{db}", &self.w.db))
            .await
            .unwrap();
    }

    async fn count(&self, sql: &str) -> u64 {
        self.w.ch_u64(sql).await
    }

    async fn pg_count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.pg())
            .await
            .unwrap()
    }

    async fn session(&self, key: &str, person: Uuid, anon: &str, at: &str) {
        let at_ms = ms(at);
        self.exec(&format!(
            "INSERT INTO `{{db}}`.sessions
               (property_id, namespace, session_key, key_date, person_id, anonymous_id, start, `end`, version, is_deleted)
             VALUES (1, '{NS}', '{key}', toDate(fromUnixTimestamp64Milli({at_ms}, 'UTC')), '{person}', '{anon}',
                     fromUnixTimestamp64Milli({at_ms}, 'UTC'), fromUnixTimestamp64Milli({end}, 'UTC'), 1, 0)",
            end = at_ms + 60_000,
        ))
        .await;
    }

    async fn exposure(&self, n: u128, person: Uuid, anon: &str, at: &str) {
        let at_ms = ms(at);
        self.exec(&format!(
            "INSERT INTO `{{db}}`.experiment_exposures
               (namespace, property_id, experiment_key, person_id, unit_type, unit_id, timestamp, uuid)
             VALUES ('{NS}', 1, 'pricing-page', '{person}', 'visitor', '{anon}',
                     fromUnixTimestamp64Milli({at_ms}, 'UTC'), '{id}')",
            id = uuid(n),
        ))
        .await;
    }

    /// Ada (user `ADA`, email, devices a1 and a2, one account) and Bob (user `BOB`, device b1)
    /// in Postgres and ClickHouse: events in three weeks, sessions, exposures and consent.
    async fn seed(&self) {
        let ada = ADA.to_string();
        let bob = BOB.to_string();
        let mut rows = vec![
            ev(1, "$identify", "a1", &ada, DAY),
            ev(2, "$identify", "b1", &bob, DAY),
            ev(3, "$identify", "a2", &ada, DAY),
            ev(4, "$pageview", "a1", "", EARLIER),
            ev(5, "$pageview", "a2", "", DAY),
            ev(6, "$pageview", "b1", "", EARLIEST),
            ev(7, "$pageview", "a1", &ada, DAY),
            ev(8, "$pageview", "b1", &bob, DAY),
        ];
        rows.push(group(9, &ada, "acct-1", DAY));
        rows.push(group(10, &bob, "acct-1", DAY));
        self.events(&rows).await;
        self.traits(&[trait_row(
            20,
            &ada,
            "a1",
            &json!({"email": " Ada@Acme.Example ", "name": "Ada Lovelace"}),
        )])
        .await;
        self.run_identity().await;
        let person = |anon: &str| person_id_for_anonymous(NS, anon);
        self.session("s-ada", person_id_for_user(NS, &ada), "a1", DAY)
            .await;
        self.session("s-a1", person("a1"), "a1", EARLIER).await;
        self.session("s-bob", person_id_for_user(NS, &bob), "b1", DAY)
            .await;
        self.exposure(30, person_id_for_user(NS, &ada), "a1", DAY)
            .await;
        self.exposure(31, person("a2"), "a2", DAY).await;
        self.exposure(32, person_id_for_user(NS, &bob), "b1", DAY)
            .await;
        let mut c1 = consent(40, 1, 1, DAY, 1);
        c1.anonymous_id = "a1".into();
        let mut c2 = consent(41, 1, 2, DAY, 1);
        c2.anonymous_id = "b1".into();
        self.w.ch_consent(&[c1, c2]).await;
    }

    async fn traits(&self, rows: &[IdentifyPiiRow]) {
        let client = self.w.handle.insert_client().with_database(&self.w.db);
        let mut insert = client
            .insert::<IdentifyPiiRow>("identify_pii_queue")
            .await
            .unwrap();
        for row in rows {
            insert.write(row).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    /// The person ids of Ada's footprint, as `expand_subject` returns them for her email.
    fn ada_persons(&self) -> BTreeSet<Uuid> {
        let ada = ADA.to_string();
        BTreeSet::from([
            person_id_for_user(NS, &ada),
            person_id_for_user(NS, &wrapt_analytics::email_user_id(ADA_EMAIL)),
            person_id_for_anonymous(NS, "a1"),
            person_id_for_anonymous(NS, "a2"),
        ])
    }

    fn ada_list(&self) -> String {
        self.ada_persons()
            .iter()
            .map(|p| format!("'{p}'"))
            .collect::<Vec<_>>()
            .join(",")
    }

    async fn ch_rows_of_ada(&self, table: &str) -> u64 {
        self.count(&format!(
            "SELECT count() FROM `{{db}}`.{table} WHERE person_id IN ({})",
            self.ada_list()
        ))
        .await
    }

    async fn erased_subjects(&self) -> Vec<String> {
        self.ch::<String>("SELECT toString(person_id) FROM `{db}`.erased_subjects FINAL ORDER BY 1")
            .await
    }

    /// Moves the manual clock to `days` after ClickHouse's own clock.
    async fn clock_after_ch(&self, days: i64) {
        let now: Vec<i64> = self
            .ch("SELECT toInt64(toUnixTimestamp64Milli(now64(3)))")
            .await;
        self.w.t.clock.set(Timestamp::from_jiff(
            jiff::Timestamp::from_millisecond(now[0] + days * DAY_MS).unwrap(),
        ));
    }
}

fn ev(n: u128, event: &str, anon: &str, user: &str, at: &str) -> EventRow {
    let mut e = base_event(n, 1, n, at, 1);
    e.event = event.into();
    e.anonymous_id = anon.into();
    e.user_id = user.into();
    e.timestamp = ms(at);
    e.received_at = ms(at);
    e.person_id = if user.is_empty() {
        person_id_for_anonymous(NS, anon)
    } else {
        person_id_for_user(NS, user)
    };
    e
}

fn group(n: u128, user: &str, account: &str, at: &str) -> EventRow {
    let mut e = ev(n, "$groupidentify", "", user, at);
    e.account_id = account.into();
    e.properties = json!({"traits": {"name": "Acme Inc"}}).to_string();
    e
}

fn trait_row(n: u128, user: &str, anon: &str, traits: &Value) -> IdentifyPiiRow {
    IdentifyPiiRow {
        namespace: NS.into(),
        person_id: person_id_for_user(NS, user),
        user_id: user.into(),
        anonymous_id: anon.into(),
        traits: traits.to_string(),
        received_at: ms(DAY),
        uuid: uuid(n),
        batch_id: uuid(1),
    }
}

/// Ada, by the email the request gives.
fn ada_by_email() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Visitor);
    s.emails.push(ADA_EMAIL.to_owned());
    s
}

fn entry_count(report: &EraseReport, store: &str) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| e.store == store && !matches!(e.action, EraseAction::Retained { .. }))
        .map(|e| e.count)
        .sum()
}

fn pending_count(report: &EraseReport, store: &str) -> u64 {
    report
        .pending
        .iter()
        .filter(|p| p.store == store)
        .map(|p| p.count)
        .sum()
}

fn section<'a>(bundle: &'a ExportBundle, store: &str) -> &'a wrapt_privacy_api::ExportSection {
    bundle
        .sections
        .iter()
        .find(|s| s.store == store)
        .unwrap_or_else(|| panic!("no section {store}: {:?}", bundle.sections))
}

// -- erase -------------------------------------------------------------------------------------

#[tokio::test]
async fn erase_removes_the_postgres_rows_writes_tombstones_and_erased_subjects_and_records_the_request()
 {
    let Some(fx) = Fx::new("privacy_erase").await else {
        return;
    };
    fx.seed().await;
    // Hand-off records of Web Analytics (DT5c D4): Ada's and Bob's.
    for (n, user, via) in [(0x91_u128, ADA, "form"), (0x92, BOB, "signup")] {
        sqlx::query(
            "INSERT INTO analytics.identification
                 (event_uuid, namespace, person_id, via, occurred_at, ingested_at, created_at)
             VALUES ($1, $2, $3, $4, now(), now(), now())",
        )
        .bind(Uuid::from_u128(n))
        .bind(NS)
        .bind(person_id_for_user(NS, &user.to_string()))
        .bind(via)
        .execute(fx.pg())
        .await
        .unwrap();
    }
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.person").await,
        2
    );
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.identity_link")
            .await,
        3
    );
    let request = Uuid::from_u128(0x77);
    let cx = fx.pcx(Some(request), LegalHolds::empty());
    let report = fx
        .handler()
        .erase(&cx, &ada_by_email(), EraseMode::Delete)
        .await
        .unwrap();

    // Postgres: Ada's person, links and membership are gone; Bob's stay; the account stays.
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.person WHERE user_id = '0190b0a1-0000-7000-8000-0000000000a1'")
            .await,
        0
    );
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.person").await,
        1,
        "Bob is untouched"
    );
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.identity_link")
            .await,
        1
    );
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.account_member")
            .await,
        1
    );
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.account").await,
        1,
        "an account is a company and stays"
    );
    assert_eq!(entry_count(&report, "analytics.person"), 1);
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.identification")
            .await,
        1,
        "only Bob's hand-off record stays"
    );
    assert_eq!(entry_count(&report, "analytics.identification"), 1);
    assert_eq!(entry_count(&report, "analytics.identity_link"), 2);
    assert_eq!(entry_count(&report, "analytics.account_member"), 1);

    // Tombstones for every user id, anonymous id, email and person id of the footprint.
    let ada = ADA.to_string();
    let mut candidates = user_candidates(NS, &ada);
    candidates.extend(anonymous_candidates(NS, "a1"));
    candidates.extend(anonymous_candidates(NS, "a2"));
    candidates.push(Candidate::new(TombstoneKind::Email, "", ADA_EMAIL));
    // The email-only person of the address exists in every namespace (ADR-0062 rule 6).
    candidates.extend(user_candidates(
        NS,
        &wrapt_analytics::email_user_id(ADA_EMAIL),
    ));
    let candidates: Vec<Candidate> = candidates
        .into_iter()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let mut conn = fx.pg().acquire().await.unwrap();
    let found = tombstoned_among(&mut conn, &candidates).await.unwrap();
    assert_eq!(found.len(), candidates.len(), "{found:?}");
    let mut bobs = user_candidates(NS, &BOB.to_string());
    bobs.extend(anonymous_candidates(NS, "b1"));
    assert!(tombstoned_among(&mut conn, &bobs).await.unwrap().is_empty());
    drop(conn);

    // ClickHouse: the person ids are blocked, and the request is on record.
    let want: Vec<String> = fx.ada_persons().iter().map(ToString::to_string).collect();
    assert_eq!(fx.erased_subjects().await, want);
    let (ids, created, ch_done, purge_done): (
        Vec<Uuid>,
        Timestamp,
        Option<Timestamp>,
        Option<Timestamp>,
    ) = sqlx::query_as(
        "SELECT person_ids, created_at, clickhouse_done_at, purge_done_at
           FROM analytics.erasure_request WHERE request_id = $1",
    )
    .bind(request)
    .fetch_one(fx.pg())
    .await
    .unwrap();
    assert_eq!(ids.into_iter().collect::<BTreeSet<_>>(), fx.ada_persons());
    assert!(ch_done.is_none() && purge_done.is_none());

    // The ClickHouse deletes are pending until the weekly job has run, for 30 days.
    for store in [
        "clickhouse:analytics.events",
        "clickhouse:analytics.sessions",
        "clickhouse:analytics.experiment_exposures",
        "clickhouse:analytics.persons",
        "clickhouse:analytics.identity_links",
    ] {
        assert!(pending_count(&report, store) > 0, "{store}: {report:?}");
    }
    let until = Timestamp::from_jiff(
        created
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(24 * 30))
            .unwrap(),
    );
    assert!(report.pending.iter().all(|p| p.until == Some(until)));
    // Consent evidence is kept (ADR-0068): one record of a1.
    assert!(report.entries.iter().any(|e| {
        e.store == "clickhouse:analytics.consent_records"
            && e.count == 1
            && matches!(e.action, EraseAction::Retained { .. })
    }));
    // The data itself waits for the weekly job.
    assert!(fx.ch_rows_of_ada("events").await > 0);

    // A re-run is idempotent and reports what is still pending.
    let again = fx
        .handler()
        .erase(&cx, &ada_by_email(), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
    assert_eq!(again.pending, report.pending);
    assert_eq!(fx.erased_subjects().await, want);
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.erasure_request")
            .await,
        1
    );
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.erasure_tombstone")
            .await,
        i64::try_from(candidates.len()).unwrap()
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn erase_needs_the_system_and_a_reachable_clickhouse_and_maps_every_identifier_kind() {
    let Some(fx) = Fx::new("privacy_erase_edges").await else {
        return;
    };
    fx.seed().await;
    // A non-system principal is refused.
    let mut cx = fx.pcx(Some(Uuid::from_u128(1)), LegalHolds::empty());
    cx.ctx = support::session_cx(&fx.w.t, support::MAYA, Role::Admin, 0);
    let err = fx
        .handler()
        .find(&cx, &ada_by_email())
        .await
        .expect_err("not the system");
    assert_eq!(err, PrivacyError::Forbidden);

    // ClickHouse configured but down: retryable, and nothing is committed.
    let down = AnalyticsPrivacy::new(fx.w.deps_with(fx.w.down()));
    let cx = fx.pcx(Some(Uuid::from_u128(2)), LegalHolds::empty());
    let err = down
        .erase(&cx, &ada_by_email(), EraseMode::Delete)
        .await
        .expect_err("ClickHouse is down");
    assert!(matches!(err, PrivacyError::Unavailable(_)), "{err:?}");
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.erasure_request")
            .await,
        0
    );
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.person").await,
        2
    );

    // Without ClickHouse there is no ClickHouse data: the Postgres part runs, nothing is pending.
    let mut deps = fx.deps();
    deps.clickhouse = None;
    let report = AnalyticsPrivacy::new(deps)
        .erase(&cx, &ada_by_email(), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(entry_count(&report, "analytics.person"), 1);
    assert!(report.pending.is_empty());
    fx.w.cleanup().await;
}

#[tokio::test]
async fn visitor_ids_user_ids_and_person_refs_map_to_the_analytics_identifiers() {
    let Some(fx) = Fx::new("privacy_mapping").await else {
        return;
    };
    fx.seed().await;
    // A user id (UUID) alone reaches the whole footprint but not the email-only person.
    let mut by_user = SubjectIdentifiers::new(SubjectKind::Visitor);
    by_user.user_ids.push(ADA);
    let found = fx
        .handler()
        .find(&fx.pcx(None, LegalHolds::empty()), &by_user)
        .await
        .unwrap();
    let count = |store: &str, relation: &str| {
        found
            .iter()
            .find(|f| f.store == store && f.relation == relation)
            .map_or(0, |f| f.count)
    };
    assert_eq!(count("analytics.person", "subject"), 1);
    assert_eq!(count("analytics.identity_link", "subject"), 2);
    // A visitor id is matched in every namespace; a person ref resolves to nothing until CC5.
    let mut by_visitor = SubjectIdentifiers::new(SubjectKind::Visitor);
    by_visitor.visitor_ids.push("b1".to_owned());
    by_visitor.person_refs.push("P-1".to_owned());
    by_visitor.names.push("Bob".to_owned());
    by_visitor.handles.push("@bob".to_owned());
    by_visitor
        .stripe_customer_ids
        .push("cus_FICTIONAL2".to_owned());
    let found = fx
        .handler()
        .find(&fx.pcx(None, LegalHolds::empty()), &by_visitor)
        .await
        .unwrap();
    let bob_links = found
        .iter()
        .find(|f| f.store == "analytics.identity_link")
        .map(|f| f.count);
    assert_eq!(bob_links, Some(1));
    // Names, handles and Stripe ids alone find nothing.
    let mut other = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    other.names.push("Ada Lovelace".to_owned());
    other.handles.push("@ada".to_owned());
    other.stripe_customer_ids.push("cus_FICTIONAL1".to_owned());
    let found = fx
        .handler()
        .find(&fx.pcx(None, LegalHolds::empty()), &other)
        .await
        .unwrap();
    assert!(found.iter().all(|f| f.count == 0), "{found:?}");
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_subject_with_only_namespaced_ids_reaches_the_same_footprint_as_a_user_id() {
    let Some(fx) = Fx::new("privacy_namespaced").await else {
        return;
    };
    fx.seed().await;
    let mut wide = SubjectIdentifiers::new(SubjectKind::Visitor);
    wide.user_ids_by_namespace
        .insert(NS.to_owned(), vec![ADA.hyphenated().to_string()]);
    let found = fx
        .handler()
        .find(&fx.pcx(None, LegalHolds::empty()), &wide)
        .await
        .unwrap();
    let count = |store: &str, relation: &str| {
        found
            .iter()
            .find(|f| f.store == store && f.relation == relation)
            .map_or(0, |f| f.count)
    };
    assert_eq!(count("analytics.person", "subject"), 1);
    assert_eq!(count("analytics.identity_link", "subject"), 2);
    fx.w.cleanup().await;
}

// -- the blocked paths -------------------------------------------------------------------------

#[tokio::test]
async fn the_exposure_view_and_the_reconciler_skip_an_erased_subject_but_the_consent_record_is_still_loaded()
 {
    let Some(fx) = Fx::new("privacy_blocks").await else {
        return;
    };
    // Visitor "anon-5" (property 7 in the archive fixtures) is erased after its batch was archived.
    let mut subject = SubjectIdentifiers::new(SubjectKind::Visitor);
    subject.visitor_ids.push("anon-5".to_owned());
    // The namespace is known from a person or property: the property row exists.
    let cx = fx.pcx(Some(Uuid::from_u128(5)), LegalHolds::empty());
    fx.handler()
        .erase(&cx, &subject, EraseMode::Delete)
        .await
        .unwrap();
    let erased = person_id_for_anonymous(NS, "anon-5");
    assert_eq!(fx.erased_subjects().await, [erased.to_string()]);
    fx.exec("SYSTEM RELOAD DICTIONARY `{db}`.erased_subjects_dict")
        .await;

    // The exposure view: an exposure event of the erased person is not copied; another's is.
    let exposure_event = |n: u128, person: Uuid| {
        let mut e = ev(n, "experiment_exposure", "x", "", DAY);
        e.person_id = person;
        e.properties = json!({
            "experiment_key": "pricing-page", "experiment_id": uuid(900).to_string(),
            "phase": "1", "variation_key": "b", "variation_index": "1", "unit_type": "visitor",
            "unit_id": "x", "flag_key": "pricing", "hash_version": "1", "sdk": "web",
            "sdk_version": "1", "source": "browser"
        })
        .to_string();
        e
    };
    fx.events(&[
        exposure_event(50, erased),
        exposure_event(51, person_id_for_anonymous(NS, "anon-6")),
    ])
    .await;
    let exposed: Vec<String> = fx
        .ch("SELECT toString(person_id) FROM `{db}`.experiment_exposures")
        .await;
    assert_eq!(exposed, [person_id_for_anonymous(NS, "anon-6").to_string()]);

    // The reconciler: the erased person's event and traits are skipped, its consent record loaded.
    use support::analytics_world::{Parts, event, pod, trait_row as archived_trait};
    let mut e5 = event(11, 7, 5, "2026-10-27T10:00:30Z", 1);
    e5.person_id = erased;
    let e6 = event(12, 7, 6, "2026-10-27T10:00:30Z", 1);
    let parts = Parts {
        events: vec![e5, e6],
        consent: vec![consent(920, 7, 5, "2026-10-27T10:00:29Z", 1)],
        pii: vec![
            archived_trait(921, 5, "2026-10-27T10:00:30Z", 1),
            archived_trait(922, 6, "2026-10-27T10:00:30Z", 1),
        ],
    };
    let entry = fx.w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    fx.w.pod_life(
        &pod(1),
        support::analytics_world::H10,
        3,
        &[(1, entry)],
        true,
    )
    .await;
    fx.w.now("2026-10-27T10:03:00Z");
    let before = fx.w.events().await;
    fx.w.reconcile().await;
    assert_eq!(fx.w.events().await - before, 1, "only person 6's event");
    assert_eq!(fx.w.consent_rows().await, 1, "the consent evidence is kept");
    fx.w.cleanup().await;
}

// -- the weekly delete and the weekly purge ---------------------------------------------------

#[tokio::test]
async fn the_weekly_job_deletes_events_sessions_and_exposures_and_marks_identity_rows_deleted() {
    let Some(fx) = Fx::new("privacy_weekly").await else {
        return;
    };
    fx.seed().await;
    let request = Uuid::from_u128(0x78);
    let cx = fx.pcx(Some(request), LegalHolds::empty());
    let bob_list = [
        person_id_for_user(NS, &BOB.to_string()),
        person_id_for_anonymous(NS, "b1"),
    ]
    .map(|p| format!("'{p}'"))
    .join(",");
    let bobs = format!("SELECT count() FROM `{{db}}`.events WHERE person_id IN ({bob_list})");
    let kept_events = fx.count(&bobs).await;
    assert_eq!(kept_events, 4);
    let report = fx
        .handler()
        .erase(&cx, &ada_by_email(), EraseMode::Delete)
        .await
        .unwrap();
    assert!(report.has_pending());

    let run = run_erasure_delete(&fx.deps(), &fx.cx).await.unwrap();
    assert_eq!(run.requests, 1);
    for table in ["events", "sessions", "experiment_exposures"] {
        assert_eq!(fx.ch_rows_of_ada(table).await, 0, "{table}");
    }
    // Bob's rows are untouched.
    assert_eq!(fx.count(&bobs).await, kept_events);
    assert_eq!(fx.count("SELECT count() FROM `{db}`.sessions").await, 1);
    assert_eq!(
        fx.count("SELECT count() FROM `{db}`.experiment_exposures")
            .await,
        1
    );
    // Identity tables: the live state is empty and deleted versions are written, with a version
    // above the original (the override's `updated_at` moves, so the dictionary sees it).
    let live = |table: &str, column: &str| {
        format!(
            "SELECT count() FROM `{{db}}`.{table} FINAL WHERE {column} IN ({}) AND is_deleted = 0",
            fx.ada_list()
        )
    };
    for (table, column) in [
        ("persons", "person_id"),
        ("identity_links", "person_id"),
        ("account_members", "person_id"),
        ("person_overrides", "old_person_id"),
    ] {
        assert_eq!(fx.count(&live(table, column)).await, 0, "{table}");
    }
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM `{{db}}`.persons WHERE person_id IN ({}) AND is_deleted = 1",
            fx.ada_list()
        ))
        .await,
        1
    );
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM `{{db}}`.person_overrides WHERE old_person_id IN ({}) AND is_deleted = 1",
            fx.ada_list()
        ))
        .await,
        2
    );
    // Consent evidence survives.
    assert_eq!(
        fx.count("SELECT count() FROM `{db}`.consent_records WHERE anonymous_id = 'a1'")
            .await,
        1
    );
    let done: Option<Timestamp> = sqlx::query_scalar(
        "SELECT clickhouse_done_at FROM analytics.erasure_request WHERE request_id = $1",
    )
    .bind(request)
    .fetch_one(fx.pg())
    .await
    .unwrap();
    assert!(done.is_some());

    // erase now reports nothing pending, and the weekly job has nothing left.
    let after = fx
        .handler()
        .erase(&cx, &ada_by_email(), EraseMode::Delete)
        .await
        .unwrap();
    assert!(!after.has_pending(), "{after:?}");
    assert_eq!(
        run_erasure_delete(&fx.deps(), &fx.cx)
            .await
            .unwrap()
            .requests,
        0
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn the_weekly_purge_applies_the_delete_mask_on_the_partitions_that_still_hold_masked_rows() {
    let Some(fx) = Fx::new("privacy_purge").await else {
        return;
    };
    fx.seed().await;
    let cx = fx.pcx(Some(Uuid::from_u128(0x79)), LegalHolds::empty());
    fx.handler()
        .erase(&cx, &ada_by_email(), EraseMode::Delete)
        .await
        .unwrap();
    run_erasure_delete(&fx.deps(), &fx.cx).await.unwrap();

    // Masked rows stay physically in their parts until the mask is applied.
    let physical = |table: &str| {
        format!(
            "SELECT sum(rows) FROM system.parts WHERE database = '{{db}}' AND table = '{table}' AND active"
        )
    };
    let live = |table: &str| format!("SELECT count() FROM `{{db}}`.{table}");
    assert!(fx.count(&physical("events")).await > fx.count(&live("events")).await);

    // The erased subject's tombstoned keys still sit in the override dictionary.
    let dict_has = |anon: &'static str| {
        let sql = format!(
            "SELECT dictHas('{{db}}.person_overrides_dict', tuple(toUUID('{}')))",
            person_id_for_anonymous(NS, anon)
        );
        let fx = &fx;
        async move { fx.ch::<u8>(&sql).await[0] == 1 }
    };
    fx.exec("SYSTEM RELOAD DICTIONARY `{db}`.person_overrides_dict")
        .await;
    assert!(dict_has("a1").await && dict_has("a2").await);

    // Too young: the parts were written minutes ago.
    let young = run_erasure_purge(&fx.deps(), &fx.cx).await.unwrap();
    assert!(young.partitions.is_empty(), "{young:?}");

    // Fifteen days later the purge runs on the partitions with masked rows, and only on those.
    fx.clock_after_ch(15).await;
    let run = run_erasure_purge(&fx.deps(), &fx.cx).await.unwrap();
    assert_eq!(run.requests, 1);
    let events: Vec<&str> = run
        .partitions
        .iter()
        .filter(|(t, _)| t == "events")
        .map(|(_, p)| p.as_str())
        .collect();
    // Ada's events are in the weeks of 2026-10-12 and 2026-10-26; Bob's lone week 2026-10-05 has
    // no masked row.
    assert_eq!(events, ["20261012", "20261026"]);
    assert!(
        run.partitions
            .contains(&("sessions".to_owned(), "202610".to_owned()))
    );
    assert!(
        run.partitions
            .contains(&("experiment_exposures".to_owned(), "202610".to_owned()))
    );
    assert!(
        run.statements
            .iter()
            .any(|s| s.contains("APPLY DELETED MASK IN PARTITION ID '20261012'")),
        "{:?}",
        run.statements
    );
    assert_eq!(
        fx.count(&physical("events")).await,
        fx.count(&live("events")).await
    );
    assert_eq!(
        fx.count(&physical("sessions")).await,
        fx.count(&live("sessions")).await
    );
    // The deleted versions of the identity tables are physically gone too.
    for (table, column) in [
        ("persons", "person_id"),
        ("person_overrides", "old_person_id"),
    ] {
        assert_eq!(
            fx.count(&format!(
                "SELECT count() FROM `{{db}}`.{table} WHERE {column} IN ({})",
                fx.ada_list()
            ))
            .await,
            0,
            "{table}"
        );
    }
    // The purge removed the keys' rows, and the keys left the dictionary with them.
    assert!(!dict_has("a1").await && !dict_has("a2").await);
    let done: Option<Timestamp> =
        sqlx::query_scalar("SELECT purge_done_at FROM analytics.erasure_request")
            .fetch_one(fx.pg())
            .await
            .unwrap();
    assert!(done.is_some());
    assert_eq!(
        run_erasure_purge(&fx.deps(), &fx.cx)
            .await
            .unwrap()
            .requests,
        0
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn the_purge_closes_a_request_only_after_its_masked_rows_are_physically_gone() {
    let Some(fx) = Fx::new("privacy_purge_late").await else {
        return;
    };
    fx.seed().await;
    fx.clock_after_ch(0).await;
    let (first, second) = (Uuid::from_u128(0x79), Uuid::from_u128(0x7a));
    fx.handler()
        .erase(
            &fx.pcx(Some(first), LegalHolds::empty()),
            &ada_by_email(),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    run_erasure_delete(&fx.deps(), &fx.cx).await.unwrap();
    // Ada's delete finished 20 days ago; Bob is erased now, in the same weekly partition, so the
    // part holding Ada's masked rows is modified again just now.
    sqlx::query(
        "UPDATE analytics.erasure_request SET clickhouse_done_at = clickhouse_done_at - interval '20 days'
          WHERE request_id = $1",
    )
    .bind(first)
    .execute(fx.pg())
    .await
    .unwrap();
    let mut bob = SubjectIdentifiers::new(SubjectKind::Visitor);
    bob.user_ids.push(BOB);
    fx.handler()
        .erase(
            &fx.pcx(Some(second), LegalHolds::empty()),
            &bob,
            EraseMode::Delete,
        )
        .await
        .unwrap();
    run_erasure_delete(&fx.deps(), &fx.cx).await.unwrap();

    let physical = |table: &str| {
        format!(
            "SELECT sum(rows) FROM system.parts WHERE database = '{{db}}' AND table = '{table}' AND active"
        )
    };
    let live = |table: &str| format!("SELECT count() FROM `{{db}}`.{table}");
    let fx = &fx;
    let purged = |request: Uuid| async move {
        sqlx::query_scalar::<_, bool>(
            "SELECT purge_done_at IS NOT NULL FROM analytics.erasure_request WHERE request_id = $1",
        )
        .bind(request)
        .fetch_one(fx.pg())
        .await
        .unwrap()
    };
    assert!(fx.count(&physical("events")).await > fx.count(&live("events")).await);

    let run = run_erasure_purge(&fx.deps(), &fx.cx).await.unwrap();
    // Whatever the first run did, a request marked purged has no masked rows left.
    let (first_done, second_done) = (purged(first).await, purged(second).await);
    assert!(!second_done, "Bob's delete finished minutes ago: {run:?}");
    if first_done {
        assert_eq!(
            fx.count(&physical("events")).await,
            fx.count(&live("events")).await,
            "the first request is marked purged while its masked rows remain: {run:?}"
        );
    }

    // Fifteen days on, both are eligible: everything is physically gone and both are marked.
    fx.clock_after_ch(15).await;
    run_erasure_purge(&fx.deps(), &fx.cx).await.unwrap();
    for table in ["events", "sessions", "experiment_exposures"] {
        assert_eq!(
            fx.count(&physical(table)).await,
            fx.count(&live(table)).await,
            "{table}"
        );
    }
    assert!(purged(first).await && purged(second).await);
    fx.w.cleanup().await;
}

// -- find and export ---------------------------------------------------------------------------

#[tokio::test]
async fn find_counts_by_store_and_export_holds_identity_consent_and_events_with_their_classes() {
    let Some(fx) = Fx::new("privacy_export").await else {
        return;
    };
    fx.seed().await;
    let cx = fx.pcx(Some(Uuid::from_u128(0x80)), LegalHolds::empty());
    let found = fx.handler().find(&cx, &ada_by_email()).await.unwrap();
    let count = |store: &str| {
        found
            .iter()
            .filter(|f| f.store == store)
            .map(|f| f.count)
            .sum::<u64>()
    };
    assert_eq!(count("analytics.person"), 1);
    assert_eq!(count("analytics.identity_link"), 2);
    assert_eq!(count("analytics.account_member"), 1);
    assert_eq!(count("clickhouse:analytics.consent_records"), 1);
    assert_eq!(count("clickhouse:analytics.sessions"), 2);
    assert_eq!(count("clickhouse:analytics.experiment_exposures"), 2);
    assert!(count("clickhouse:analytics.events") >= 6);

    let bundle = fx.handler().export(&cx, &ada_by_email()).await.unwrap();
    assert_eq!(bundle.module, "analytics");
    let person = section(&bundle, "analytics.person");
    assert_eq!(person.rows.len(), 1);
    assert_eq!(person.rows[0].data["email"], ADA_EMAIL);
    assert_eq!(person.rows[0].data["name"], "Ada Lovelace");
    let acl = person.rows[0]
        .acl
        .as_ref()
        .expect("identity rows carry an ACL");
    assert_eq!(acl.data_classes, [DataClass::AnalyticsPii]);
    assert_eq!(section(&bundle, "analytics.identity_link").rows.len(), 2);
    let consent_rows = section(&bundle, "clickhouse:analytics.consent_records");
    assert_eq!(consent_rows.rows.len(), 1);
    assert_eq!(consent_rows.rows[0].data["anonymous_id"], "a1");
    let events = section(&bundle, "clickhouse:analytics.events");
    assert!(events.rows.len() >= 6);
    assert!(
        events
            .rows
            .iter()
            .all(|r| r.data["person_id"].as_str().is_some())
    );
    // No secret or other person's data: Bob's events are not in it.
    assert!(!events.rows.iter().any(|r| r.data["anonymous_id"] == "b1"));

    // After erasure and the weekly job the consent record is still there.
    fx.handler()
        .erase(&cx, &ada_by_email(), EraseMode::Delete)
        .await
        .unwrap();
    run_erasure_delete(&fx.deps(), &fx.cx).await.unwrap();
    assert_eq!(
        fx.count("SELECT count() FROM `{db}`.consent_records WHERE anonymous_id = 'a1'")
            .await,
        1
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn an_access_export_withholds_every_analytics_history_row_from_an_admin_without_the_grant() {
    use support::settings::Browser;
    use support::{MAYA, body_json, grant_platform_roles, http_app, load_fixture_people, send};
    use wrapt_jobs::Generation;
    use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

    let Some(fx) = Fx::new_with_files("privacy_export_acl").await else {
        return;
    };
    fx.seed().await;
    grant_platform_roles(&fx.w.t.test).await;
    load_fixture_people(&fx.w.t).await;
    let t = &fx.w.t;
    let cx = Ctx::system("privacy.test", t.clock.clone());
    t.app
        .jobs
        .sync(&t.app.platform.db, &cx, Generation(1))
        .await
        .unwrap();
    let http = http_app(t);
    let maya = Browser::login(t, &http, MAYA).await;
    let made = send(
        &http,
        maya.request(
            "POST",
            "/api/v1/admin/privacy/requests",
            Some(json!({
                "request_type": "access", "subject_kind": "visitor",
                "identifiers": {"emails": [ADA_EMAIL]},
            })),
        ),
        None,
    )
    .await;
    assert_eq!(made.status().as_u16(), 200);
    let id = body_json(made).await["id"].as_str().unwrap().to_owned();
    let verified = send(
        &http,
        maya.request(
            "POST",
            &format!("/api/v1/admin/privacy/requests/{id}:verify"),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(verified.status().as_u16(), 200);
    drain_until_idle(&t.app.jobs, &t.app.platform.db, DrainOptions::new())
        .await
        .unwrap();
    let download = |who: Browser| {
        let http = &http;
        let id = id.clone();
        async move {
            let got = send(
                http,
                who.request(
                    "GET",
                    &format!("/api/v1/admin/privacy/requests/{id}/export"),
                    None,
                ),
                None,
            )
            .await;
            assert_eq!(got.status().as_u16(), 200);
            body_json(got).await
        }
    };
    let rows_of = |export: &Value, store: &str| -> usize {
        export["modules"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["module"] == "analytics")
            .flat_map(|m| m["sections"].as_array().unwrap())
            .filter(|s| s["store"] == store)
            .map(|s| s["rows"].as_array().unwrap().len())
            .sum()
    };
    let history = [
        "clickhouse:analytics.events",
        "clickhouse:analytics.sessions",
        "clickhouse:analytics.experiment_exposures",
        "clickhouse:analytics.consent_records",
    ];

    // Without the grant: no history row, each counted as withheld.
    let denied = download(Browser::login(t, &http, MAYA).await).await;
    let withheld = denied["withheld"].as_array().unwrap();
    for store in history {
        assert_eq!(rows_of(&denied, store), 0, "{store} leaked: {denied}");
        let counted: u64 = withheld
            .iter()
            .filter(|w| w["module"] == "analytics" && w["store"] == store)
            .map(|w| w["count"].as_u64().unwrap())
            .sum();
        assert!(counted > 0, "{store} not counted as withheld: {withheld:?}");
    }
    assert!(!denied.to_string().contains("\"anonymous_id\":\"a1\""));

    // With the analytics personal-data grant: the history is there.
    sqlx::query(
        "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
         granted_by, granted_at) VALUES ($1, 'user', $2, 'analytics.pii', 'because', $2, now())",
    )
    .bind(Uuid::now_v7())
    .bind(MAYA.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    let granted = download(Browser::login(t, &http, MAYA).await).await;
    for store in history {
        assert!(rows_of(&granted, store) > 0, "{store} missing: {granted}");
    }
    fx.w.cleanup().await;
}

// -- expire ------------------------------------------------------------------------------------

#[tokio::test]
async fn expire_removes_identities_inactive_for_25_months_and_keeps_recent_and_held_ones() {
    let Some(fx) = Fx::new("privacy_expire").await else {
        return;
    };
    let now = fx.w.t.clock.now();
    let cutoff = Timestamp::from_jiff(
        now.as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .checked_sub(jiff::Span::new().months(25))
            .unwrap()
            .timestamp(),
    );
    let old = "2024-06-01T00:00:00Z";
    let recent = "2026-10-01T00:00:00Z";
    let people = [
        ("old", old, Some(old)),
        ("recent", old, Some(recent)),
        ("held", old, Some(old)),
        ("never", old, None),
        ("fresh_first", recent, None),
    ];
    let mut ids = std::collections::BTreeMap::new();
    for (user, first, last) in people {
        let pid = person_id_for_user(NS, user);
        ids.insert(user, pid);
        sqlx::query(
            "INSERT INTO analytics.person (person_id, namespace, user_id, first_seen, last_seen_at, seq, created_at, updated_at)
             VALUES ($1, $2, $3, $4::text::timestamptz, $5::text::timestamptz, nextval('analytics.identity_seq'), now(), now())",
        )
        .bind(pid)
        .bind(NS)
        .bind(user)
        .bind(first)
        .bind(last)
        .execute(fx.pg())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO analytics.identity_link (namespace, anonymous_id, person_id, source, seq, first_seen, last_seen_at)
             VALUES ($1, $2, $3, 'identify', nextval('analytics.identity_seq'), $4::text::timestamptz, $5::text::timestamptz)",
        )
        .bind(NS)
        .bind(format!("dev-{user}"))
        .bind(pid)
        .bind(first)
        .bind(last)
        .execute(fx.pg())
        .await
        .unwrap();
        // The ClickHouse copy of the person.
        fx.exec(&format!(
            "INSERT INTO `{{db}}`.persons (namespace, person_id, user_id, first_seen, version, is_deleted)
             VALUES ('{NS}', '{pid}', '{user}', now(), 1, 0)"
        ))
        .await;
    }
    // Accounts: one whose only member expires, one with a recent member, one empty and old.
    for (account, updated) in [
        ("acct-old", old),
        ("acct-live", old),
        ("acct-empty", old),
        ("acct-new", recent),
    ] {
        sqlx::query(
            "INSERT INTO analytics.account (namespace, account_id, name, seq, created_at, updated_at)
             VALUES ($1, $2, $2, nextval('analytics.identity_seq'), $3::text::timestamptz, $3::text::timestamptz)",
        )
        .bind(NS)
        .bind(account)
        .bind(updated)
        .execute(fx.pg())
        .await
        .unwrap();
    }
    for (account, user, last) in [("acct-old", "old", old), ("acct-live", "recent", recent)] {
        sqlx::query(
            "INSERT INTO analytics.account_member (namespace, account_id, person_id, seq, first_seen, last_seen)
             VALUES ($1, $2, $3, nextval('analytics.identity_seq'), $4::text::timestamptz, $4::text::timestamptz)",
        )
        .bind(NS)
        .bind(account)
        .bind(ids[user])
        .bind(last)
        .execute(fx.pg())
        .await
        .unwrap();
    }
    // Tombstones: one 61 days old, one fresh.
    for (id, age_days) in [("t-old", 61), ("t-new", 5)] {
        sqlx::query(
            "INSERT INTO analytics.erasure_tombstone (kind, namespace, id_hash, erased_at)
             VALUES ('user_id', $1, sha256($2::bytea), $3)",
        )
        .bind(NS)
        .bind(id.as_bytes())
        .bind(Timestamp::from_jiff(
            now.as_jiff()
                .checked_sub(jiff::SignedDuration::from_hours(24 * age_days))
                .unwrap(),
        ))
        .execute(fx.pg())
        .await
        .unwrap();
    }

    let tombstone_cutoff = Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24 * 60))
            .unwrap(),
    );
    let cutoffs = Cutoffs {
        now,
        before: [
            ("analytics.identities".to_owned(), cutoff),
            ("analytics.erasure_tombstones".to_owned(), tombstone_cutoff),
        ]
        .into(),
        holds: LegalHolds::new([ids["held"]]),
    };
    let cx = fx.pcx(None, cutoffs.holds.clone());
    let report = fx.handler().expire(&cx, &cutoffs).await.unwrap();

    let users: Vec<String> =
        sqlx::query_scalar("SELECT user_id FROM analytics.person ORDER BY user_id")
            .fetch_all(fx.pg())
            .await
            .unwrap();
    assert_eq!(users, ["fresh_first", "held", "recent"]);
    let links: Vec<String> =
        sqlx::query_scalar("SELECT anonymous_id FROM analytics.identity_link ORDER BY 1")
            .fetch_all(fx.pg())
            .await
            .unwrap();
    assert_eq!(links, ["dev-fresh_first", "dev-held", "dev-recent"]);
    let accounts: Vec<String> =
        sqlx::query_scalar("SELECT account_id FROM analytics.account ORDER BY 1")
            .fetch_all(fx.pg())
            .await
            .unwrap();
    assert_eq!(accounts, ["acct-live", "acct-new"]);
    let members: i64 = fx
        .pg_count("SELECT count(*) FROM analytics.account_member")
        .await;
    assert_eq!(members, 1);
    let tombstones: i64 = fx
        .pg_count("SELECT count(*) FROM analytics.erasure_tombstone")
        .await;
    assert_eq!(tombstones, 1);

    // ClickHouse: deleted versions for the expired persons only.
    let deleted: Vec<String> = fx
        .ch("SELECT user_id FROM `{db}`.persons WHERE is_deleted = 1 ORDER BY user_id")
        .await;
    assert_eq!(deleted, ["never", "old"]);
    let live: Vec<String> = fx
        .ch("SELECT user_id FROM `{db}`.persons FINAL WHERE is_deleted = 0 ORDER BY user_id")
        .await;
    assert_eq!(live, ["fresh_first", "held", "recent"]);
    assert!(report.total_deleted() >= 8, "{report:?}");
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.rule == "analytics.erasure_tombstones" && e.deleted == 1)
    );
    // A second pass finds nothing.
    let again = fx.handler().expire(&cx, &cutoffs).await.unwrap();
    assert_eq!(again.total_deleted(), 0);
    fx.w.cleanup().await;
}

// -- the race with the identity job ------------------------------------------------------------

#[tokio::test]
async fn the_real_erase_racing_the_real_identity_job_leaves_nothing_of_the_subject() {
    let Some(fx) = Fx::new("privacy_race").await else {
        return;
    };
    let ada = ADA.to_string();
    fx.events(&[ev(1, "$identify", "a1", &ada, DAY)]).await;
    fx.traits(&[trait_row(20, &ada, "a1", &json!({"email": ADA_EMAIL}))])
        .await;
    let handler = fx.handler();
    let cx = fx.pcx(Some(Uuid::from_u128(0x81)), LegalHolds::empty());
    let mut subject = SubjectIdentifiers::new(SubjectKind::Visitor);
    subject.user_ids.push(ADA);
    subject.emails.push(ADA_EMAIL.to_owned());
    let deps = fx.identity_deps();
    let job_cx = Ctx::system("race", fx.w.t.clock.clone());
    let (erased, ran) = tokio::join!(
        handler.erase(&cx, &subject, EraseMode::Delete),
        run_identity(&deps, &job_cx)
    );
    erased.unwrap();
    ran.unwrap();
    // Whichever came first, nothing of Ada survives; a later run recreates nothing either.
    fx.run_identity().await;
    assert_eq!(
        fx.pg_count(&format!(
            "SELECT count(*) FROM analytics.person WHERE user_id = '{ada}' OR email = '{ADA_EMAIL}'"
        ))
        .await,
        0
    );
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.identity_link")
            .await,
        0
    );
    // A second erase (the retry path) finds the ledger and stays idempotent.
    let again = handler
        .erase(&cx, &subject, EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
    fx.w.cleanup().await;
}

// -- registration with the privacy service -----------------------------------------------------

#[tokio::test]
async fn an_erasure_request_through_the_privacy_service_reaches_the_analytics_handler_and_completes_after_the_weekly_job()
 {
    use support::settings::Browser;
    use support::{MAYA, body_json, grant_platform_roles, http_app, load_fixture_people, send};
    use wrapt_jobs::Generation;
    use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

    let Some(fx) = Fx::new_with_files("privacy_registered").await else {
        return;
    };
    fx.seed().await;
    grant_platform_roles(&fx.w.t.test).await;
    load_fixture_people(&fx.w.t).await;
    let t = &fx.w.t;
    let cx = Ctx::system("privacy.test", t.clock.clone());
    t.app
        .jobs
        .sync(&t.app.platform.db, &cx, Generation(1))
        .await
        .unwrap();
    let http = http_app(t);
    let maya = Browser::login(t, &http, MAYA).await;
    let registry = t.app.platform.privacy.registry().unwrap();
    assert!(registry.handler("analytics").is_some());

    let made = send(
        &http,
        maya.request(
            "POST",
            "/api/v1/admin/privacy/requests",
            Some(json!({
                "request_type": "erasure", "erase_mode": "delete", "subject_kind": "visitor",
                "identifiers": {"emails": [ADA_EMAIL]},
            })),
        ),
        None,
    )
    .await;
    assert_eq!(made.status().as_u16(), 200);
    let id = body_json(made).await["id"].as_str().unwrap().to_owned();
    let verified = send(
        &http,
        maya.request(
            "POST",
            &format!("/api/v1/admin/privacy/requests/{id}:verify"),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(verified.status().as_u16(), 200);

    // The first pass erases Postgres and the handler reports ClickHouse deletes as pending: the
    // task waits (the clock is not moved, so the snooze does not run).
    drain_until_idle(&t.app.jobs, &t.app.platform.db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.person").await,
        1
    );
    let status = |id: String| {
        let http = &http;
        let maya = &maya;
        async move {
            let got = send(
                http,
                maya.request("GET", &format!("/api/v1/admin/privacy/requests/{id}"), None),
                None,
            )
            .await;
            body_json(got).await
        }
    };
    let detail = status(id.clone()).await;
    assert_ne!(detail["request"]["status"], "completed", "{detail}");
    let task = detail["tasks"]
        .as_array()
        .and_then(|t| t.iter().find(|t| t["module"] == "analytics"))
        .cloned()
        .unwrap_or_else(|| panic!("no analytics task: {detail}"));
    assert_eq!(task["status"], "waiting", "{task}");

    // The weekly job runs; the next pass completes the task and the request.
    run_erasure_delete(&fx.deps(), &fx.cx).await.unwrap();
    drain_until_idle(
        &t.app.jobs,
        &t.app.platform.db,
        DrainOptions::new().with_clock(t.clock.clone()),
    )
    .await
    .unwrap();
    let detail = status(id).await;
    assert_eq!(detail["request"]["status"], "completed", "{detail}");
    assert_eq!(fx.ch_rows_of_ada("events").await, 0);
    fx.w.cleanup().await;
}

// -- the expiry obligation (plan `db-external-calls-analytics` D3, tests X1 to X7 and P3) --------

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::Notify;
use wrapt_analytics::{
    AnalyticsPluginPurge, ExpireGate, ExpireProbe, ExpiryGate, LeaseTiming, lock_key,
};
use wrapt_plugins_api::{PluginPurge, PurgeCtx};

const BOUND: Duration = Duration::from_secs(30);
/// Lease timing of a short test: the lease runs 2 s and is renewed every 0.5 s.
const SHORT: LeaseTiming = LeaseTiming {
    lease: Duration::from_secs(2),
    renew_every: Duration::from_millis(500),
    grace: Duration::from_millis(500),
    settle_every: Duration::from_millis(200),
    settle_bound: Duration::from_secs(10),
};
const EXPIRY_BUSY: &str = "a retention expiry is in flight";
const OLD: &str = "2024-06-01T00:00:00Z";
const RECENT: &str = "2026-10-01T00:00:00Z";

async fn bounded<F: std::future::Future>(what: &str, f: F) -> F::Output {
    match tokio::time::timeout(BOUND, f).await {
        Ok(out) => out,
        Err(_) => panic!("{what} did not finish within 30 s"),
    }
}

/// A gate the test holds an executor at: `entered` fires when it arrives, `open` lets it go. Only
/// the first executor that arrives is held; later ones pass.
#[derive(Default)]
struct Gate {
    entered: Notify,
    open: Notify,
    holder: Mutex<Option<Uuid>>,
    used: AtomicBool,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn hook(self: &Arc<Self>) -> ExpireGate {
        let g = self.clone();
        Arc::new(move |holder| {
            let g = g.clone();
            Box::pin(async move {
                if g.used.swap(true, Ordering::SeqCst) {
                    return;
                }
                *g.holder.lock().unwrap() = Some(holder);
                g.entered.notify_one();
                g.open.notified().await;
            })
        })
    }

    async fn wait_entered(&self) {
        bounded("the executor reaching its gate", self.entered.notified()).await;
    }

    fn release(&self) {
        self.open.notify_one();
    }

    fn holder(&self) -> Uuid {
        self.holder
            .lock()
            .unwrap()
            .expect("the gate held an executor")
    }
}

fn expiry_prefix(holder: Uuid) -> String {
    format!("analytics-expiry-{}-", holder.hyphenated())
}

fn gated(gate: &Arc<Gate>, timing: LeaseTiming, release_on_drop: bool) -> ExpireProbe {
    ExpireProbe {
        before_tombstones: Some(gate.hook()),
        timing,
        release_on_drop,
        ..ExpireProbe::default()
    }
}

/// The identities rule only: 25 months before the manual clock.
fn identity_cutoffs(fx: &Fx) -> Cutoffs {
    let now = fx.w.t.clock.now();
    let cutoff = Timestamp::from_jiff(
        now.as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .checked_sub(jiff::Span::new().months(25))
            .unwrap()
            .timestamp(),
    );
    Cutoffs {
        now,
        before: [("analytics.identities".to_owned(), cutoff)].into(),
        holds: LegalHolds::empty(),
    }
}

type Expiry = tokio::task::JoinHandle<Result<wrapt_privacy_api::ExpireReport, PrivacyError>>;

fn spawn_expire(fx: &Fx, probe: ExpireProbe) -> Expiry {
    let handler = fx.handler();
    let cx = fx.pcx(None, LegalHolds::empty());
    let cutoffs = identity_cutoffs(fx);
    tokio::spawn(async move { handler.expire_with(&cx, &cutoffs, &probe).await })
}

async fn expire_now(fx: &Fx) -> wrapt_privacy_api::ExpireReport {
    let cx = fx.pcx(None, LegalHolds::empty());
    bounded(
        "the expiry",
        fx.handler().expire(&cx, &identity_cutoffs(fx)),
    )
    .await
    .unwrap()
}

async fn until<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what} did not happen within 10 s");
}

impl Fx {
    /// A person and one device older than the retention, in Postgres and ClickHouse.
    async fn old_person(&self, user: &str) -> Uuid {
        let pid = person_id_for_user(NS, user);
        sqlx::query(
            "INSERT INTO analytics.person (person_id, namespace, user_id, first_seen, last_seen_at, seq, created_at, updated_at)
             VALUES ($1, $2, $3, $4::text::timestamptz, $4::text::timestamptz, nextval('analytics.identity_seq'), now(), now())",
        )
        .bind(pid)
        .bind(NS)
        .bind(user)
        .bind(OLD)
        .execute(self.pg())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO analytics.identity_link (namespace, anonymous_id, person_id, source, seq, first_seen, last_seen_at)
             VALUES ($1, $2, $3, 'identify', nextval('analytics.identity_seq'), $4::text::timestamptz, $4::text::timestamptz)",
        )
        .bind(NS)
        .bind(format!("dev-{user}"))
        .bind(pid)
        .bind(OLD)
        .execute(self.pg())
        .await
        .unwrap();
        self.ch_person(user, pid).await;
        pid
    }

    /// The ClickHouse copies of a person and its device (live, version 1).
    async fn ch_person(&self, user: &str, pid: Uuid) {
        self.exec(&format!(
            "INSERT INTO `{{db}}`.persons (namespace, person_id, user_id, first_seen, version, is_deleted)
             VALUES ('{NS}', '{pid}', '{user}', now(), 1, 0)"
        ))
        .await;
        self.exec(&format!(
            "INSERT INTO `{{db}}`.identity_links (namespace, anonymous_id, anon_person_id, person_id, first_seen, version, is_deleted)
             VALUES ('{NS}', 'dev-{user}', '{}', '{pid}', now(), 1, 0)",
            person_id_for_anonymous(NS, &format!("dev-{user}")),
        ))
        .await;
    }

    /// A recent person with a membership older than the retention in an account that stays.
    async fn old_member(&self, user: &str, account: &str) -> Uuid {
        let pid = person_id_for_user(NS, user);
        sqlx::query(
            "INSERT INTO analytics.person (person_id, namespace, user_id, first_seen, last_seen_at, seq, created_at, updated_at)
             VALUES ($1, $2, $3, $4::text::timestamptz, $4::text::timestamptz, nextval('analytics.identity_seq'), now(), now())",
        )
        .bind(pid)
        .bind(NS)
        .bind(user)
        .bind(RECENT)
        .execute(self.pg())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO analytics.account (namespace, account_id, name, seq, created_at, updated_at)
             VALUES ($1, $2, $2, nextval('analytics.identity_seq'), $3::text::timestamptz, $3::text::timestamptz)",
        )
        .bind(NS)
        .bind(account)
        .bind(RECENT)
        .execute(self.pg())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO analytics.account_member (namespace, account_id, person_id, seq, first_seen, last_seen)
             VALUES ($1, $2, $3, nextval('analytics.identity_seq'), $4::text::timestamptz, $4::text::timestamptz)",
        )
        .bind(NS)
        .bind(account)
        .bind(pid)
        .bind(OLD)
        .execute(self.pg())
        .await
        .unwrap();
        self.exec(&format!(
            "INSERT INTO `{{db}}`.account_members (namespace, account_id, person_id, first_seen, last_seen, version, is_deleted)
             VALUES ('{NS}', '{account}', '{pid}', now(), now(), 1, 0)"
        ))
        .await;
        pid
    }

    /// An old account without members, in Postgres and ClickHouse.
    async fn old_account(&self, account: &str) {
        sqlx::query(
            "INSERT INTO analytics.account (namespace, account_id, name, seq, created_at, updated_at)
             VALUES ($1, $2, $2, nextval('analytics.identity_seq'), $3::text::timestamptz, $3::text::timestamptz)",
        )
        .bind(NS)
        .bind(account)
        .bind(OLD)
        .execute(self.pg())
        .await
        .unwrap();
        self.exec(&format!(
            "INSERT INTO `{{db}}`.accounts (namespace, account_id, name, created_at, version, is_deleted)
             VALUES ('{NS}', '{account}', '{account}', now(), 1, 0)"
        ))
        .await;
    }

    async fn obligations(&self) -> i64 {
        self.pg_count("SELECT count(*) FROM analytics.expiry_obligation")
            .await
    }

    async fn obligation_holders(&self) -> Vec<Uuid> {
        sqlx::query_scalar("SELECT holder FROM analytics.expiry_obligation ORDER BY created_at, id")
            .fetch_all(self.pg())
            .await
            .unwrap()
    }

    async fn expire_leases(&self) {
        sqlx::query(
            "UPDATE analytics.expiry_obligation SET lease_until = clock_timestamp() - interval '1 second'",
        )
        .execute(self.pg())
        .await
        .unwrap();
    }

    /// Whether ClickHouse holds a live (`FINAL`) row of `table` by `column`.
    async fn live(&self, table: &str, column: &str, value: &str) -> u64 {
        self.count(&format!(
            "SELECT count() FROM `{{db}}`.{table} FINAL WHERE {column} = '{value}'"
        ))
        .await
    }

    /// Whether ClickHouse holds a tombstone row of `table` by `column`.
    async fn tombstoned(&self, table: &str, column: &str, value: &str) -> u64 {
        self.count(&format!(
            "SELECT count() FROM `{{db}}`.{table} WHERE {column} = '{value}' AND is_deleted = 1"
        ))
        .await
    }

    async fn running(&self, prefix: &str) -> u64 {
        self.count(&format!(
            "SELECT count() FROM system.processes WHERE startsWith(query_id, '{prefix}')"
        ))
        .await
    }

    /// Starts a `sleep(3)` under `prefix` and returns when ClickHouse runs it.
    async fn stray(
        &self,
        prefix: &str,
    ) -> tokio::task::JoinHandle<Result<(), wrapt_clickhouse::ClickHouseError>> {
        let ch = self.w.handle.tagged(prefix);
        let task = tokio::spawn(async move { ch.execute("SELECT sleep(3) FORMAT Null").await });
        until("the stray query running", || async {
            self.running(prefix).await > 0
        })
        .await;
        task
    }

    async fn now_micros(&self) -> i64 {
        sqlx::query_scalar("SELECT (extract(epoch from clock_timestamp()) * 1000000)::bigint")
            .fetch_one(self.pg())
            .await
            .unwrap()
    }

    /// How many statements of `prefix` (the settling `KILL` and `SYSTEM` ones excluded) started
    /// after `since` (microseconds), in this test's ClickHouse database.
    async fn started_after(&self, prefix: &str, since: i64) -> u64 {
        self.w.handle.execute("SYSTEM FLUSH LOGS").await.unwrap();
        self.count(&format!(
            "SELECT count() FROM system.query_log
              WHERE startsWith(query_id, '{prefix}') AND type = 'QueryStart'
                AND has(databases, '{{db}}')
                AND query_start_time_microseconds > fromUnixTimestamp64Micro({since})
                AND NOT startsWith(query, 'KILL') AND NOT startsWith(query, 'SYSTEM')"
        ))
        .await
    }

    /// An obligation row of a holder that is not in this process.
    async fn dead_obligation(&self, holder: Uuid, person: Uuid, lease_seconds: i64) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO analytics.expiry_obligation (id, holder, kind, version, person_ids, created_at, lease_until)
             VALUES ($1, $2, 'persons', nextval('analytics.identity_seq'), ARRAY[$3]::uuid[], clock_timestamp(),
                     clock_timestamp() + $4 * interval '1 second')",
        )
        .bind(id)
        .bind(holder)
        .bind(person)
        .bind(lease_seconds)
        .execute(self.pg())
        .await
        .unwrap();
        id
    }

    async fn ensure_fence_row(&self) {
        sqlx::query("INSERT INTO analytics.purge_fence (id) VALUES (true) ON CONFLICT DO NOTHING")
            .execute(self.pg())
            .await
            .unwrap();
    }

    fn purge_handler(&self) -> AnalyticsPluginPurge {
        let p = &self.w.t.app.platform;
        let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        }));
        AnalyticsPluginPurge::new(self.deps(), search)
    }
}

// -- X1 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn x1_no_transaction_is_open_while_the_tombstones_are_written() {
    let Some(fx) = Fx::new("privacy_x1").await else {
        return;
    };
    let pid = fx.old_person("old").await;
    let gate = Gate::new();
    let run = spawn_expire(&fx, gated(&gate, SHORT, true));
    gate.wait_entered().await;
    let mut tx = fx.pg().begin().await.unwrap();
    let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(lock_key(NS))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(free, "(a) the namespace lock is free");
    let idle: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
          WHERE datname = current_database() AND pid <> pg_backend_pid()
            AND state LIKE 'idle in transaction%'",
    )
    .fetch_one(fx.pg())
    .await
    .unwrap();
    assert_eq!(idle, 0, "(c) no backend idles in a transaction");
    assert_eq!(fx.obligations().await, 1, "(d) the obligation row exists");
    assert_eq!(
        fx.pg_count(&format!(
            "SELECT count(*) FROM analytics.person WHERE person_id = '{pid}'"
        ))
        .await,
        0,
        "the person is already gone from Postgres"
    );
    gate.release();
    bounded("the expiry", run).await.unwrap().unwrap();
    assert_eq!(fx.obligations().await, 0);
    assert_eq!(
        fx.tombstoned("persons", "person_id", &pid.to_string())
            .await,
        1
    );
    fx.w.cleanup().await;
}

// -- X2 ----------------------------------------------------------------------------------------

/// Runs one expiry whose executor dies at its gate (a dead process), expires its lease, and lets
/// a plain `expire` drain it.
async fn die_at_the_gate(fx: &Fx) -> Uuid {
    let gate = Gate::new();
    let run = spawn_expire(fx, gated(&gate, SHORT, false));
    gate.wait_entered().await;
    run.abort();
    let _ = run.await;
    assert_eq!(fx.obligations().await, 1, "the obligation stays");
    fx.expire_leases().await;
    gate.holder()
}

#[tokio::test]
async fn x2_a_dead_executor_leaves_an_obligation_that_the_next_expire_drains() {
    let Some(fx) = Fx::new("privacy_x2").await else {
        return;
    };
    // A persons page.
    let pid = fx.old_person("old").await;
    die_at_the_gate(&fx).await;
    assert_eq!(fx.live("persons", "person_id", &pid.to_string()).await, 1);
    expire_now(&fx).await;
    assert_eq!(fx.obligations().await, 0);
    let pid = pid.to_string();
    assert_eq!(fx.live("persons", "person_id", &pid).await, 0);
    assert_eq!(fx.tombstoned("persons", "person_id", &pid).await, 1);
    assert_eq!(fx.tombstoned("identity_links", "person_id", &pid).await, 1);
    assert_eq!(fx.live("identity_links", "person_id", &pid).await, 0);

    // A members page.
    let member = fx.old_member("member", "acct-keep").await.to_string();
    die_at_the_gate(&fx).await;
    assert_eq!(fx.live("account_members", "person_id", &member).await, 1);
    expire_now(&fx).await;
    assert_eq!(fx.obligations().await, 0);
    assert_eq!(fx.live("account_members", "person_id", &member).await, 0);
    assert_eq!(
        fx.tombstoned("account_members", "person_id", &member).await,
        1
    );

    // An accounts page.
    fx.old_account("acct-old").await;
    die_at_the_gate(&fx).await;
    assert_eq!(fx.live("accounts", "account_id", "acct-old").await, 1);
    expire_now(&fx).await;
    assert_eq!(fx.obligations().await, 0);
    assert_eq!(fx.live("accounts", "account_id", "acct-old").await, 0);
    assert_eq!(fx.tombstoned("accounts", "account_id", "acct-old").await, 1);
    fx.w.cleanup().await;
}

// -- X3 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn x3_a_failed_tombstone_write_keeps_the_postgres_deletes_and_the_obligation() {
    let Some(fx) = Fx::new("privacy_x3").await else {
        return;
    };
    let pid = fx.old_person("old").await;
    let cx = fx.pcx(None, LegalHolds::empty());
    let failed = bounded(
        "the failing expiry",
        fx.handler().expire_with(
            &cx,
            &identity_cutoffs(&fx),
            &ExpireProbe {
                fail_tombstones: true,
                ..ExpireProbe::default()
            },
        ),
    )
    .await;
    assert!(failed.is_err(), "the error returns: {failed:?}");
    assert_eq!(
        fx.pg_count(&format!(
            "SELECT count(*) FROM analytics.person WHERE person_id = '{pid}'"
        ))
        .await,
        0,
        "the Postgres rows stay deleted"
    );
    assert_eq!(
        fx.pg_count("SELECT count(*) FROM analytics.identity_link")
            .await,
        0
    );
    assert_eq!(fx.obligations().await, 1, "the obligation stays");
    assert_eq!(fx.live("persons", "person_id", &pid.to_string()).await, 1);
    fx.expire_leases().await;
    expire_now(&fx).await;
    assert_eq!(fx.obligations().await, 0);
    assert_eq!(fx.live("persons", "person_id", &pid.to_string()).await, 0);
    assert_eq!(
        fx.tombstoned("persons", "person_id", &pid.to_string())
            .await,
        1
    );
    fx.w.cleanup().await;
}

// -- X4 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn x4_an_executor_whose_obligation_was_taken_over_sends_nothing_and_deletes_nothing() {
    let Some(fx) = Fx::new("privacy_x4").await else {
        return;
    };
    let pid = fx.old_person("old").await.to_string();
    let gate = Gate::new();
    let run = spawn_expire(&fx, gated(&gate, SHORT, true));
    gate.wait_entered().await;
    let a = gate.holder();
    assert_eq!(fx.obligation_holders().await, [a]);
    fx.expire_leases().await;
    let since = fx.now_micros().await;
    // A drain takes it over, settles A's prefix and completes.
    let cx = fx.pcx(None, LegalHolds::empty());
    let drain = SHORT;
    bounded(
        "the drain",
        fx.handler().expire_with(
            &cx,
            &identity_cutoffs(&fx),
            &ExpireProbe {
                timing: drain,
                ..ExpireProbe::default()
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(fx.obligations().await, 0);
    assert_eq!(fx.tombstoned("persons", "person_id", &pid).await, 1);
    // A resumes after its own deadline: it sends nothing and deletes nothing.
    tokio::time::sleep(SHORT.lease + Duration::from_millis(500)).await;
    gate.release();
    let ended = bounded("the paused executor", run).await.unwrap();
    assert!(ended.is_err(), "A stopped: {ended:?}");
    assert_eq!(fx.started_after(&expiry_prefix(a), since).await, 0);
    assert_eq!(fx.obligations().await, 0);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn x4b_the_old_executors_delete_leaves_the_new_holders_row() {
    let Some(fx) = Fx::new("privacy_x4b").await else {
        return;
    };
    let pid = fx.old_person("old").await.to_string();
    let gate_a = Gate::new();
    let run_a = spawn_expire(&fx, gated(&gate_a, SHORT, true));
    gate_a.wait_entered().await;
    let a = gate_a.holder();
    fx.expire_leases().await;
    let since = fx.now_micros().await;
    // B takes the obligation over and is held at its own gate.
    let gate_b = Gate::new();
    let run_b = spawn_expire(&fx, gated(&gate_b, SHORT, true));
    gate_b.wait_entered().await;
    let b = gate_b.holder();
    assert_ne!(a, b);
    assert_eq!(fx.obligation_holders().await, [b], "the holder changed");
    // A resumes: its prefix sends nothing and B's row stays.
    tokio::time::sleep(SHORT.lease + Duration::from_millis(500)).await;
    gate_a.release();
    let ended = bounded("the old executor", run_a).await.unwrap();
    assert!(ended.is_err(), "A stopped: {ended:?}");
    assert_eq!(fx.started_after(&expiry_prefix(a), since).await, 0);
    assert_eq!(fx.obligation_holders().await, [b], "B's row is still there");
    // B completes and deletes its own row.
    gate_b.release();
    bounded("the new holder", run_b).await.unwrap().unwrap();
    assert_eq!(fx.obligations().await, 0);
    assert_eq!(fx.tombstoned("persons", "person_id", &pid).await, 1);
    fx.w.cleanup().await;
}

// -- X5 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn x5_an_expiry_page_during_a_purge_parks_its_obligation_and_sends_nothing() {
    let Some(fx) = Fx::new("privacy_x5").await else {
        return;
    };
    let pid = fx.old_person("old").await;
    // The purge set the fence (its step 0 passed).
    fx.ensure_fence_row().await;
    sqlx::query("UPDATE analytics.purge_fence SET purging_since = clock_timestamp() WHERE id")
        .execute(fx.pg())
        .await
        .unwrap();
    let since = fx.now_micros().await;
    let report = expire_now(&fx).await;
    assert!(report.total_deleted() >= 2, "{report:?}");
    assert_eq!(
        fx.pg_count(&format!(
            "SELECT count(*) FROM analytics.person WHERE person_id = '{pid}'"
        ))
        .await,
        0,
        "the Postgres rows go (privacy work is exempt)"
    );
    assert_eq!(fx.obligations().await, 1, "the obligation is parked");
    assert_eq!(
        fx.pg_count(
            "SELECT count(*) FROM analytics.expiry_obligation WHERE lease_until <= clock_timestamp()"
        )
        .await,
        1
    );
    assert_eq!(fx.started_after("analytics-expiry-", since).await, 0);
    let parked = fx.obligation_holders().await;
    // The drain takes nothing over while the fence is set.
    expire_now(&fx).await;
    assert_eq!(fx.obligation_holders().await, parked);
    assert_eq!(fx.started_after("analytics-expiry-", since).await, 0);
    assert_eq!(fx.live("persons", "person_id", &pid.to_string()).await, 1);
    // The plugin is enabled again: the fence clears and the next sweep drains.
    // After the stamp the fence got from the database clock.
    let later = Timestamp::from_jiff("2100-01-01T00:00:00Z".parse().unwrap());
    wrapt_analytics::clear_purge_fence_before(&fx.deps(), &fx.cx, later)
        .await
        .unwrap();
    expire_now(&fx).await;
    assert_eq!(fx.obligations().await, 0);
    assert_eq!(fx.live("persons", "person_id", &pid.to_string()).await, 0);
    assert_eq!(
        fx.tombstoned("persons", "person_id", &pid.to_string())
            .await,
        1
    );
    fx.w.cleanup().await;
}

// -- X6 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn x6_a_drain_settles_the_old_holders_queries_before_its_statements() {
    let Some(fx) = Fx::new("privacy_x6").await else {
        return;
    };
    let pid = person_id_for_user(NS, "gone");
    fx.ch_person("gone", pid).await;
    let dead = Uuid::now_v7();
    fx.dead_obligation(dead, pid, 120).await;
    let stray = fx.stray(&format!("{}stray-", expiry_prefix(dead))).await;
    fx.expire_leases().await;
    expire_now(&fx).await;
    let ended = bounded("the stray query", stray).await.unwrap();
    assert!(
        ended.is_err(),
        "the dead holder's query was killed: {ended:?}"
    );
    assert_eq!(fx.obligations().await, 0);
    assert_eq!(fx.live("persons", "person_id", &pid.to_string()).await, 0);
    assert_eq!(
        fx.tombstoned("persons", "person_id", &pid.to_string())
            .await,
        1
    );
    fx.w.cleanup().await;
}

// -- P3 (the Analytics plugin purge, step 0) -----------------------------------------------------

#[tokio::test]
async fn p3_the_plugin_purge_refuses_a_live_obligation_and_settles_a_dead_one() {
    let Some(fx) = Fx::new("privacy_p3").await else {
        return;
    };
    let handler = fx.purge_handler();
    let cx = Ctx::system("purge-test", fx.w.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };
    let pid = person_id_for_user(NS, "gone");
    fx.ch_person("gone", pid).await;
    let old = Uuid::now_v7();
    fx.dead_obligation(old, pid, 120).await;
    let err = bounded("the purge", handler.purge(ctx()))
        .await
        .expect_err("a live obligation fails the purge");
    assert_eq!(err.0, EXPIRY_BUSY, "{err:?}");
    assert_eq!(fx.obligations().await, 1);

    let stray = fx.stray(&format!("{}stray-", expiry_prefix(old))).await;
    fx.expire_leases().await;
    let since = fx.now_micros().await;
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = &settled {
        assert_ne!(e.0, EXPIRY_BUSY, "{e:?}");
    }
    let ended = bounded("the stray query", stray).await.unwrap();
    assert!(ended.is_err(), "its query was killed: {ended:?}");
    // The purge settled it and did not run it.
    assert_eq!(fx.started_after(&expiry_prefix(old), since).await, 0);
    if settled.is_ok() {
        for table in ["crm_sync_claim", "reconcile_claim", "expiry_obligation"] {
            assert_eq!(
                fx.pg_count(&format!("SELECT count(*) FROM analytics.{table}"))
                    .await,
                0,
                "{table} is empty after a successful purge"
            );
        }
    }
    fx.w.cleanup().await;
}

// -- X11 ---------------------------------------------------------------------------

#[tokio::test]
async fn x11_an_obligation_that_expires_during_the_purge_checks_blocks_it() {
    let Some(fx) = Fx::new("privacy_x11").await else {
        return;
    };
    let pid = person_id_for_user(NS, "gone");
    fx.ch_person("gone", pid).await;
    let old = Uuid::now_v7();
    // Live when the purge enumerates the expired rows, so recovery does not touch it.
    fx.dead_obligation(old, pid, 120).await;
    let stray = fx.stray(&format!("{}stray-", expiry_prefix(old))).await;
    let pg = fx.pg().clone();
    // Its lease ends after the enumeration and before the final count.
    let gate: ExpiryGate = Arc::new(move || {
        let pg = pg.clone();
        Box::pin(async move {
            sqlx::query(
                "UPDATE analytics.expiry_obligation SET lease_until = clock_timestamp() - interval '1 second'",
            )
            .execute(&pg)
            .await
            .unwrap();
        })
    });
    let handler = fx.purge_handler().with_expiry_gate(gate);
    let cx = Ctx::system("purge-test", fx.w.t.clock.clone());
    let err = bounded(
        "the purge",
        handler.purge(PurgeCtx {
            plugin: "analytics",
            cx: &cx,
        }),
    )
    .await
    .expect_err("an obligation whose settlement is unproven blocks the purge");
    assert_eq!(err.0, EXPIRY_BUSY, "{err:?}");
    assert_eq!(fx.obligations().await, 1, "the row stays");
    drop(stray);
    fx.w.cleanup().await;
}

// -- X8 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn x8_a_drain_that_cannot_settle_hands_the_obligation_back_to_the_old_holder() {
    let Some(fx) = Fx::new("privacy_x8").await else {
        return;
    };
    let pid = person_id_for_user(NS, "gone");
    fx.ch_person("gone", pid).await;
    let dead = Uuid::now_v7();
    fx.dead_obligation(dead, pid, 120).await;
    fx.expire_leases().await;
    wrapt_analytics::settle_hold::hold(dead);

    for _ in 0..2 {
        // Nothing runs while the old prefix is not settled; the row is the old holder's again.
        let _ = expire_now(&fx).await;
        assert_eq!(fx.obligation_holders().await, vec![dead]);
        let expired: bool = sqlx::query_scalar(
            "SELECT lease_until <= clock_timestamp() FROM analytics.expiry_obligation",
        )
        .fetch_one(fx.pg())
        .await
        .unwrap();
        assert!(expired, "and expired");
        assert_eq!(fx.live("persons", "person_id", &pid.to_string()).await, 1);
    }

    // Settled at last: the next drain proceeds.
    wrapt_analytics::settle_hold::release(dead);
    fx.expire_leases().await;
    expire_now(&fx).await;
    assert_eq!(fx.obligations().await, 0);
    assert_eq!(
        fx.tombstoned("persons", "person_id", &pid.to_string())
            .await,
        1
    );
    fx.w.cleanup().await;
}

// -- X10 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn x10_an_interrupted_recovery_does_not_lose_the_old_prefix() {
    let Some(fx) = Fx::new("privacy_x10").await else {
        return;
    };
    let handler = fx.purge_handler();
    let cx = Ctx::system("purge-test", fx.w.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };
    let pid = person_id_for_user(NS, "gone");
    fx.ch_person("gone", pid).await;
    let old = Uuid::now_v7();
    fx.dead_obligation(old, pid, 120).await;
    fx.expire_leases().await;
    wrapt_analytics::settle_hold::hold(old);

    // Cancel only once the takeover has committed (polled, so a loaded machine cannot race it).
    let watch = async {
        for _ in 0..400 {
            if fx.obligation_holders().await != vec![old] {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    };
    let took_over = tokio::select! {
        r = handler.purge(ctx()) => panic!("the held recovery finished: {:?}", r.is_ok()),
        t = watch => t,
    };
    assert!(took_over, "the takeover committed");

    fx.expire_leases().await;
    let err = bounded("the purge", handler.purge(ctx()))
        .await
        .expect_err("the old prefix is still unsettled");
    assert_eq!(err.0, EXPIRY_BUSY, "{err:?}");
    assert_eq!(fx.obligations().await, 1, "the obligation is not released");

    wrapt_analytics::settle_hold::release(old);
    fx.expire_leases().await;
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = settled {
        assert_ne!(e.0, EXPIRY_BUSY, "{e:?}");
    }
    assert_eq!(fx.obligations().await, 0);
    fx.w.cleanup().await;
}

// -- X9 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn x9_the_purge_does_not_pass_an_obligation_whose_old_holder_was_not_settled() {
    let Some(fx) = Fx::new("privacy_x9").await else {
        return;
    };
    let handler = fx.purge_handler();
    let cx = Ctx::system("purge-test", fx.w.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };
    let pid = person_id_for_user(NS, "gone");
    fx.ch_person("gone", pid).await;
    let old = Uuid::now_v7();
    fx.dead_obligation(old, pid, 120).await;
    fx.expire_leases().await;
    wrapt_analytics::settle_hold::hold(old);

    let err = bounded("the purge", handler.purge(ctx()))
        .await
        .expect_err("an unsettled obligation fails the purge");
    assert_eq!(err.0, EXPIRY_BUSY, "{err:?}");
    assert_eq!(fx.obligation_holders().await, vec![old]);

    wrapt_analytics::settle_hold::release(old);
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = settled {
        assert_ne!(e.0, EXPIRY_BUSY, "{e:?}");
    }
    assert_eq!(fx.obligations().await, 0);
    fx.w.cleanup().await;
}
