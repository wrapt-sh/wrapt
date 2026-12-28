//! Web Analytics identification, company signals and attribution, the Analytics side (DT5c): the company on sessions (task 2), the
//! last non-direct touch (task 3, in `wrapt-analytics` tests) and what later tasks add.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (each test skips without
//! them and fails under `CI`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use sqlx::Row;
use support::analytics_world::{World, event as base_event, ms, uuid, world_in_memory};
use wrapt_analytics::{
    AnalyticsPrivacy, IdentityDeps, email_user_id, run_identity, run_sessions, run_sessions_nightly,
};
use wrapt_analytics_api::{
    AnalyticsError, EarlierPersons, IdentifiedVia, PersonDirectory, email_hmac,
};
use wrapt_analytics_ingest::ids::{person_id_for_anonymous, person_id_for_user};
use wrapt_analytics_ingest::rows::{EventRow, IdentifyPiiRow};
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::{Actor, Ctx, Timestamp};
use wrapt_privacy_api::{
    Cutoffs, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};

const KESTREL: u128 = 0xc1;
const PERSON_IDENTIFIED: u128 = 0x31;
const PERSON_ANONYMOUS: u128 = 0x32;
const PERSON_NEWCO: u128 = 0x33;

struct Fx {
    w: World,
    cx: Ctx,
    property: u16,
    dim: String,
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        let w = world_in_memory(name).await?;
        let cx = Ctx::system("dt5c-test", w.t.clock.clone());
        let property: i16 = sqlx::query_scalar(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             VALUES ('acme-web', 'Acme web', 'web', 'acme.example', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        let dim = w.handle.databases().get("dim").unwrap().to_owned();
        Some(Self {
            w,
            cx,
            property: u16::try_from(property).unwrap(),
            dim,
        })
    }

    fn identity_deps(&self) -> IdentityDeps {
        IdentityDeps {
            base: self.w.deps_with(self.w.handle.clone()),
            events: self.w.t.app.platform.events.clone(),
            privacy: None,
            email_pepper: Some(b"fictional-test-pepper".to_vec()),
        }
    }

    async fn identity(&self) {
        run_identity(&self.identity_deps(), &self.cx).await.unwrap();
    }

    /// An `$identify` event and its trait row, as the collector writes them.
    async fn identify(&self, n: u128, anon: &str, user: &str, traits: &Value) {
        let at = "2026-10-26T10:00:00Z";
        self.identify_on(self.property, (at, at), n, anon, user, traits)
            .await;
    }

    /// The same from any property, with the times the event happened and was received.
    async fn identify_on(
        &self,
        property: u16,
        (happened, received): (&str, &str),
        n: u128,
        anon: &str,
        user: &str,
        traits: &Value,
    ) {
        let mut e = base_event(n, property, n, happened, 1);
        e.event = "$identify".into();
        e.anonymous_id = anon.into();
        e.user_id = user.into();
        e.timestamp = ms(happened);
        self.w.ch_events(&[e]).await;
        let row = IdentifyPiiRow {
            namespace: "acme.example".into(),
            person_id: uuid(n),
            user_id: user.into(),
            anonymous_id: anon.into(),
            traits: traits.to_string(),
            received_at: ms(received),
            uuid: uuid(n),
            batch_id: uuid(1),
        };
        let client = self.w.handle.insert_client().with_database(&self.w.db);
        let mut insert = client
            .insert::<IdentifyPiiRow>("identify_pii_queue")
            .await
            .unwrap();
        insert.write(&row).await.unwrap();
        insert.end().await.unwrap();
    }

    async fn signup(&self, n: u128, user: &str) {
        let mut e: EventRow = base_event(n, self.property, n, "2026-10-26T10:05:00Z", 1);
        e.event = "signup_completed".into();
        e.anonymous_id = String::new();
        e.user_id = user.into();
        e.timestamp = ms("2026-10-26T10:05:00Z");
        self.w.ch_events(&[e]).await;
    }

    /// `via|event_uuid|person_id`, in `seq` order.
    async fn identifications(&self) -> Vec<String> {
        sqlx::query("SELECT via, event_uuid, person_id FROM analytics.identification ORDER BY seq")
            .fetch_all(self.w.t.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| {
                format!(
                    "{}|{}|{}",
                    r.get::<String, _>("via"),
                    r.get::<uuid::Uuid, _>("event_uuid"),
                    r.get::<uuid::Uuid, _>("person_id")
                )
            })
            .collect()
    }

    async fn exec(&self, sql: &str) {
        self.w
            .handle
            .execute(&sql.replace("{a}", &self.w.db).replace("{d}", &self.dim))
            .await
            .unwrap();
    }

    async fn strings(&self, sql: &str) -> Vec<String> {
        self.w
            .handle
            .client()
            .query_raw(&sql.replace("{a}", &self.w.db).replace("{d}", &self.dim))
            .fetch_all::<String>()
            .await
            .unwrap()
    }

    async fn person(&self, n: u128, domain: &str) {
        self.exec(&format!(
            "INSERT INTO {{a}}.persons (namespace, person_id, user_id, properties, email_domain, \
             email_sha256, email_hmac, first_seen, version, is_deleted) VALUES ('acme.example', '{}', \
             'user-{n}', '{{}}', '{domain}', repeat('0', 64), repeat('0', 64), \
             fromUnixTimestamp64Milli({}), 1, 0)",
            uuid(n),
            ms("2026-10-01T00:00:00Z")
        ))
        .await;
    }

    async fn domain(&self, domain: &str, company: u128, version: u64) {
        self.exec(&format!(
            "INSERT INTO {{d}}.company_domains (domain, company_id, company_key, version, is_deleted) \
             VALUES ('{domain}', '{}', 'C-{company}', {version}, 0)",
            uuid(company)
        ))
        .await;
    }

    async fn reload(&self) {
        for dict in [
            "{a}.person_overrides_dict",
            "{a}.person_domain_dict",
            "{a}.person_account_dict",
            "{d}.account_company_dict",
            "{d}.company_domains_dict",
            "{d}.company_redirects_dict",
        ] {
            self.exec(&format!("SYSTEM RELOAD DICTIONARY {dict}")).await;
        }
    }

    async fn events(&self) {
        let mut rows = Vec::new();
        for (n, person) in [
            (1, PERSON_IDENTIFIED),
            (2, PERSON_ANONYMOUS),
            (3, PERSON_NEWCO),
        ] {
            let mut e = base_event(n, self.property, person, "2026-10-26T10:00:00Z", 1);
            e.timestamp = ms("2026-10-26T10:00:00Z");
            e.session_id = format!("s-{n}");
            rows.push(e);
        }
        self.w.ch_events(&rows).await;
    }

    /// `anonymous_id-less` view of the sessions: `person|company|source`, ordered by person.
    async fn sessions(&self) -> Vec<String> {
        self.strings(
            "SELECT concat(toString(person_id), '|', ifNull(toString(company_id), 'NULL'), '|', company_source)
               FROM {a}.sessions FINAL WHERE is_deleted = 0 ORDER BY person_id",
        )
        .await
    }

    fn row(person: u128, company: Option<u128>, source: &str) -> String {
        format!(
            "{}|{}|{source}",
            uuid(person),
            company.map_or_else(|| "NULL".to_owned(), |c| uuid(c).to_string())
        )
    }
}

#[tokio::test]
async fn sessions_carry_the_company_of_an_identified_person() {
    let Some(fx) = Fx::new("dt5c_sessions_company").await else {
        return;
    };
    fx.person(PERSON_IDENTIFIED, "kestrel-robotics.example")
        .await;
    fx.domain("kestrel-robotics.example", KESTREL, 1).await;
    fx.reload().await;
    fx.events().await;
    let deps = fx.w.deps_with(fx.w.handle.clone());
    run_sessions(&deps, &fx.cx).await.unwrap();
    let sessions = fx.sessions().await;
    assert!(sessions.contains(&Fx::row(PERSON_IDENTIFIED, Some(KESTREL), "identified")));
    // An anonymous session (no persons row) has none.
    assert!(sessions.contains(&Fx::row(PERSON_ANONYMOUS, None, "")));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_nightly_rebuild_after_a_crm_domain_is_added_fills_the_company() {
    let Some(fx) = Fx::new("dt5c_sessions_nightly").await else {
        return;
    };
    fx.person(PERSON_NEWCO, "newco.example").await;
    fx.reload().await;
    fx.events().await;
    let deps = fx.w.deps_with(fx.w.handle.clone());
    run_sessions(&deps, &fx.cx).await.unwrap();
    // Unknown to the CRM: identified, no company.
    assert!(
        fx.sessions()
            .await
            .contains(&Fx::row(PERSON_NEWCO, None, "identified"))
    );

    // The CRM now holds the domain (its sync pushed it); the dictionary reloads.
    fx.domain("newco.example", KESTREL, 2).await;
    fx.reload().await;
    run_sessions_nightly(&deps, &fx.cx).await.unwrap();
    assert!(
        fx.sessions()
            .await
            .contains(&Fx::row(PERSON_NEWCO, Some(KESTREL), "identified"))
    );
    fx.w.cleanup().await;
}

// -- task 4: form marker, rule 6 and identification records ----------------------------------

const NS: &str = "acme.example";

#[tokio::test]
async fn an_anonymous_form_identify_creates_the_email_person_links_the_visitor_and_records_it() {
    let Some(fx) = Fx::new("dt5c_form_anonymous").await else {
        return;
    };
    fx.identify(
        11,
        "anon-form",
        "",
        &json!({"email": "Jo@Larkspur-Bank.example", "name": "Jo Vale", "company": "Larkspur Bank",
                "$hx_form": "demo", "$hx_how_heard": "a podcast"}),
    )
    .await;
    fx.identity().await;

    let key = email_user_id("jo@larkspur-bank.example");
    let person = person_id_for_user(NS, &key);
    let row = sqlx::query(
        "SELECT email, name, email_domain, traits FROM analytics.person WHERE person_id = $1",
    )
    .bind(person)
    .fetch_one(fx.w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        row.get::<Option<String>, _>("email").as_deref(),
        Some("jo@larkspur-bank.example")
    );
    assert_eq!(
        row.get::<Option<String>, _>("name").as_deref(),
        Some("Jo Vale")
    );
    // The company trait stays, the marker is never stored; the self-reported answer is kept in
    // Postgres under its reserved key and never reaches ClickHouse.
    assert_eq!(
        row.get::<serde_json::Value, _>("traits"),
        json!({"company": "Larkspur Bank", "$hx_how_heard": "a podcast"})
    );
    let db = &fx.w.db;
    assert_eq!(
        fx.w.ch_u64(&format!(
            "SELECT count() FROM {db}.persons FINAL WHERE person_id = '{person}'"
        ))
        .await,
        1
    );
    assert_eq!(
        fx.w.ch_u64(&format!(
            "SELECT count() FROM {db}.persons FINAL WHERE person_id = '{person}' \
             AND (toString(properties) LIKE '%how_heard%' OR toString(properties) LIKE '%podcast%')"
        ))
        .await,
        0
    );
    let linked: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT person_id FROM analytics.identity_link WHERE namespace = $1 AND anonymous_id = 'anon-form'",
    )
    .bind(NS)
    .fetch_optional(fx.w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(linked, Some(person));
    assert_eq!(
        fx.identifications().await,
        [format!("form|{}|{person}", uuid(11))]
    );
    // Replays change nothing.
    fx.identity().await;
    assert_eq!(fx.identifications().await.len(), 1);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_signed_in_form_identify_records_the_user_and_a_login_records_nothing() {
    let Some(fx) = Fx::new("dt5c_form_signed_in").await else {
        return;
    };
    fx.identify(
        21,
        "anon-1",
        "user-9",
        &json!({"email": "ana@kestrel-robotics.example", "$hx_form": "1"}),
    )
    .await;
    // A login identify of the same user: no marker, so not a hand-off.
    fx.identify(22, "anon-1", "user-9", &json!({"plan": "team"}))
        .await;
    // An identify without a user id and without the marker is dropped, not turned into a person.
    fx.identify(
        23,
        "anon-2",
        "",
        &json!({"email": "bob@kestrel-robotics.example"}),
    )
    .await;
    fx.identity().await;
    assert_eq!(
        fx.identifications().await,
        [format!(
            "form|{}|{}",
            uuid(21),
            person_id_for_user(NS, "user-9")
        )]
    );
    let persons: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics.person")
        .fetch_one(fx.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(persons, 1);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_signup_completed_with_a_user_id_records_once_even_when_replayed() {
    let Some(fx) = Fx::new("dt5c_signup").await else {
        return;
    };
    fx.signup(31, "user-31").await;
    fx.identity().await;
    fx.identity().await;
    assert_eq!(
        fx.identifications().await,
        [format!(
            "signup|{}|{}",
            uuid(31),
            person_id_for_user(NS, "user-31")
        )]
    );
    // The ClickHouse insert time is kept for the hand-off readiness rule.
    let ingested: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM ingested_at) * 1000)::bigint FROM analytics.identification",
    )
    .fetch_one(fx.w.t.test.admin())
    .await
    .unwrap();
    assert!(ingested > 1_700_000_000_000);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn erasure_deletes_the_subjects_hand_off_records_and_the_sweeper_expires_old_ones() {
    let Some(fx) = Fx::new("dt5c_identification_privacy").await else {
        return;
    };
    fx.identify(
        41,
        "anon-41",
        "",
        &json!({"email": "jo@larkspur-bank.example", "$hx_form": "demo"}),
    )
    .await;
    fx.signup(42, "user-42").await;
    fx.identity().await;
    assert_eq!(fx.identifications().await.len(), 2);

    let handler = AnalyticsPrivacy::new(fx.w.deps_with(fx.w.handle.clone()));
    let pcx = PrivacyCtx::system(
        "analytics",
        fx.w.t.clock.clone(),
        LegalHolds::empty(),
        Some(uuid(0x77)),
    );
    // The sweeper: a record older than the cutoff goes, a newer one stays.
    sqlx::query("UPDATE analytics.identification SET created_at = created_at - interval '100 days' WHERE via = 'signup'")
        .execute(fx.w.t.test.admin())
        .await
        .unwrap();
    let now = pcx.ctx.now();
    let cutoff = Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24 * 90))
            .unwrap(),
    );
    let cutoffs = Cutoffs {
        now,
        before: [("analytics.identifications".to_owned(), cutoff)].into(),
        holds: LegalHolds::empty(),
    };
    handler.expire(&pcx, &cutoffs).await.unwrap();
    assert_eq!(
        fx.identifications().await,
        [format!(
            "form|{}|{}",
            uuid(41),
            person_id_for_user(NS, &email_user_id("jo@larkspur-bank.example"))
        )]
    );

    // Erasure by email deletes the rest.
    let mut subject = SubjectIdentifiers::new(SubjectKind::Visitor);
    subject.emails.push("jo@larkspur-bank.example".to_owned());
    handler
        .erase(&pcx, &subject, EraseMode::Delete)
        .await
        .unwrap();
    assert!(fx.identifications().await.is_empty());
    fx.w.cleanup().await;
}

// -- task 5: PersonDirectory ------------------------------------------------------------------

const PEPPER: &[u8] = b"fictional-test-pepper";

impl Fx {
    fn directory(&self) -> std::sync::Arc<dyn PersonDirectory> {
        wrapt_analytics::person_directory(self.w.deps_with(self.w.handle.clone()))
    }

    fn member(&self, pii: bool) -> Ctx {
        let user = wrapt_core::id::UserId::new();
        let classes: DataClassSet = if pii {
            [DataClass::AnalyticsPii].into_iter().collect()
        } else {
            DataClassSet::new()
        };
        Ctx::builder(
            Actor::User { user_id: user },
            Principal::new(user, Role::Member, PrincipalKind::Session).with_data_classes(classes),
            self.w.t.clock.clone(),
        )
        .build()
        .unwrap()
    }

    async fn set_sessions_cursor(&self, at: &str) {
        sqlx::query(
            "INSERT INTO analytics.job_cursor (job, cursor, updated_at)
             VALUES ('analytics.sessions', $1::timestamptz, now())
             ON CONFLICT (job) DO UPDATE SET cursor = EXCLUDED.cursor",
        )
        .bind(at)
        .execute(self.w.t.test.admin())
        .await
        .unwrap();
    }

    async fn set_ingested(&self, event: u128, at: &str) {
        sqlx::query(
            "UPDATE analytics.identification SET ingested_at = $2::timestamptz WHERE event_uuid = $1",
        )
        .bind(uuid(event))
        .bind(at)
        .execute(self.w.t.test.admin())
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn persons_need_the_pii_class_and_carry_email_name_hint_touches_and_the_crm_key() {
    let Some(fx) = Fx::new("dt5c_people").await else {
        return;
    };
    fx.identify(
        51,
        "anon-51",
        "",
        &json!({"email": "Jo@Larkspur-Bank.example", "name": "Jo Vale", "company": "Larkspur Bank",
                "$hx_form": "demo"}),
    )
    .await;
    fx.identity().await;
    // A paid visit of the same browser, then the sessions job (it refreshes the touches).
    let mut e = base_event(52, fx.property, 52, "2026-10-26T09:00:00Z", 1);
    e.anonymous_id = "anon-51".into();
    e.person_id = person_id_for_anonymous(NS, "anon-51");
    e.timestamp = ms("2026-10-26T09:00:00Z");
    e.utm_source = "google".into();
    e.utm_medium = "cpc".into();
    e.utm_campaign = "spring".into();
    e.path = "/pricing".into();
    e.session_id = "s-51".into();
    fx.w.ch_events(&[e]).await;
    run_sessions(&fx.w.deps_with(fx.w.handle.clone()), &fx.cx)
        .await
        .unwrap();
    // The CRM holds a person with this email (dim.person_email, keyed by the HMAC).
    let hmac = email_hmac("jo@larkspur-bank.example", Some(PEPPER)).unwrap();
    fx.exec(&format!(
        "INSERT INTO {{d}}.person_email (email_hmac, person_id, person_key, version, is_deleted) \
         VALUES ('{hmac}', '{}', 'P-7', 1, 0)",
        uuid(0x70)
    ))
    .await;

    let dir = fx.directory();
    let person = person_id_for_user(NS, &email_user_id("jo@larkspur-bank.example"));
    // A member without the class is refused, with it (and the system) reads.
    let err = dir
        .persons(&fx.member(false), NS, &[person])
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::Forbidden);
    let err = dir
        .person_by_email(&fx.member(false), NS, "jo@larkspur-bank.example")
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::Forbidden);
    for cx in [fx.member(true), fx.cx.clone()] {
        let cards = dir.persons(&cx, NS, &[person]).await.unwrap();
        assert_eq!(cards.len(), 1);
        let c = &cards[0];
        assert_eq!(c.person_id, person);
        assert_eq!(c.email.as_deref(), Some("jo@larkspur-bank.example"));
        assert_eq!(c.name.as_deref(), Some("Jo Vale"));
        assert_eq!(c.email_domain.as_deref(), Some("larkspur-bank.example"));
        assert_eq!(c.company_hint.as_deref(), Some("Larkspur Bank"));
        assert_eq!(c.crm_person_key.as_deref(), Some("P-7"));
        let first = c.first_touch.as_ref().expect("first touch");
        assert_eq!(first.channel, "Paid Search");
        assert_eq!(first.source, "google");
        assert_eq!(first.medium, "cpc");
        assert_eq!(first.campaign, "spring");
        assert_eq!(first.landing_path, "/pricing");
        assert_eq!(
            c.last_touch.as_ref().map(|t| t.channel.as_str()),
            Some("Paid Search")
        );
    }
    // By email, in any spelling.
    let by_email = dir
        .person_by_email(&fx.cx, NS, "  JO@larkspur-bank.example ")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_email.person_id, person);
    assert!(
        dir.person_by_email(&fx.cx, NS, "nobody@larkspur-bank.example")
            .await
            .unwrap()
            .is_none()
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn identifications_are_system_only_in_seq_order_and_only_the_contiguous_ready_prefix() {
    let Some(fx) = Fx::new("dt5c_ready_prefix").await else {
        return;
    };
    // The test clock is far in the future of these timestamps' two-hour window unless set: pin
    // the records near "now" so that only the cursor decides.
    let now = fx.cx.now().as_jiff().to_string();
    for (n, user) in [(61_u128, "user-61"), (62, "user-62"), (63, "user-63")] {
        fx.signup(n, user).await;
    }
    fx.identity().await;
    let dir = fx.directory();
    assert_eq!(
        dir.identifications(&fx.member(true), 0, 10)
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    let all = |v: &[wrapt_analytics_api::Identification]| -> Vec<i64> {
        v.iter().map(|i| i.seq).collect()
    };

    // Nothing is ready until the sessions job's cursor passes the records (they are recent).
    for n in [61, 62, 63] {
        fx.set_ingested(n, &now).await;
    }
    fx.set_sessions_cursor("1970-01-01T00:00:00Z").await;
    assert!(dir.identifications(&fx.cx, 0, 10).await.unwrap().is_empty());

    // Record 62 is not ready (ingested after the cursor), 61 and 63 are: only 61 comes back, and
    // 63 does not jump the gap.
    let before = "2026-01-01T00:00:00Z";
    fx.set_ingested(61, before).await;
    fx.set_ingested(63, before).await;
    fx.set_sessions_cursor(before).await;
    let page = dir.identifications(&fx.cx, 0, 10).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].event_uuid, uuid(61));
    assert_eq!(page[0].via, IdentifiedVia::Signup);
    assert_eq!(page[0].namespace, NS);
    assert_eq!(page[0].person_id, person_id_for_user(NS, "user-61"));

    // Once the cursor passes 62, all three come back in seq order; paging resumes after a seq.
    fx.set_ingested(62, before).await;
    let page = dir.identifications(&fx.cx, 0, 10).await.unwrap();
    assert_eq!(
        page.iter().map(|i| i.event_uuid).collect::<Vec<_>>(),
        [uuid(61), uuid(62), uuid(63)]
    );
    let seqs = all(&page);
    assert!(seqs.windows(2).all(|w| w[0] < w[1]));
    let rest = dir.identifications(&fx.cx, seqs[0], 1).await.unwrap();
    assert_eq!(all(&rest), [seqs[1]]);

    // A record older than two hours is ready whatever the cursor says.
    fx.set_sessions_cursor("1969-12-31T00:00:00Z").await;
    fx.set_ingested(61, "2020-01-01T00:00:00Z").await;
    let page = dir.identifications(&fx.cx, 0, 10).await.unwrap();
    assert_eq!(page.len(), 3, "all three are old now");
    fx.w.cleanup().await;
}

// -- the persons a creation source can take (ADR-0126 section 6) ------------------------------

/// Four persons of one site: a visitor who only gave an address, one who used a form while
/// signed in, one who used a form without an account, and one who signed up.
async fn four_arrivals(fx: &Fx) {
    let email = |n: &str| json!({"email": format!("{n}@larkspur-bank.example"), "name": n});
    let form = |n: &str| {
        let mut traits = email(n);
        traits["$hx_form"] = json!("demo");
        traits
    };
    fx.identify(71, "anon-71", "user-71", &email("visitor"))
        .await;
    fx.identify(72, "anon-72", "user-72", &form("reader")).await;
    fx.identify(73, "anon-73", "", &form("lead")).await;
    fx.identify(74, "anon-74", "user-74", &email("customer"))
        .await;
    fx.signup(74, "user-74").await;
    // Without an address there is nobody to create.
    fx.identify(75, "anon-75", "user-75", &json!({"plan": "team"}))
        .await;
    fx.identity().await;
}

fn emails(persons: &[wrapt_analytics_api::ArrivedPerson]) -> Vec<&str> {
    persons
        .iter()
        .filter_map(|p| p.card.email.as_deref())
        .collect()
}

#[tokio::test]
async fn persons_known_by_email_leave_out_forms_signups_and_who_was_known_before() {
    let Some(fx) = Fx::new("dt5c_known_by_email").await else {
        return;
    };
    four_arrivals(&fx).await;
    let dir = fx.directory();
    let long_ago: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    assert_eq!(
        dir.known_by_email(&fx.member(true), long_ago, 0, 10)
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    // Who has just changed waits: a form of the same visit may still be on its way.
    let page = dir.known_by_email(&fx.cx, long_ago, 0, 10).await.unwrap();
    assert_eq!((page.persons.len(), page.through, page.more), (0, 0, false));

    sqlx::query("UPDATE analytics.person SET updated_at = updated_at - interval '11 minutes'")
        .execute(fx.w.t.test.admin())
        .await
        .unwrap();
    let last: i64 = sqlx::query_scalar("SELECT max(seq) FROM analytics.person")
        .fetch_one(fx.w.t.test.admin())
        .await
        .unwrap();
    let page = dir.known_by_email(&fx.cx, long_ago, 0, 10).await.unwrap();
    assert_eq!(emails(&page.persons), ["visitor@larkspur-bank.example"]);
    assert_eq!((page.through, page.more), (last, false));
    // In pages of one, everybody is passed once.
    let (mut through, mut found, mut pages) = (0, Vec::new(), 0);
    loop {
        let page = dir
            .known_by_email(&fx.cx, long_ago, through, 1)
            .await
            .unwrap();
        through = page.through;
        found.extend(emails(&page.persons).into_iter().map(str::to_owned));
        pages += 1;
        if !page.more {
            break;
        }
    }
    assert_eq!(found, ["visitor@larkspur-bank.example"]);
    assert_eq!((through, pages), (last, 6));
    // Known before the switch.
    let page = dir
        .known_by_email(&fx.cx, "2026-10-26T10:00:01Z".parse().unwrap(), 0, 10)
        .await
        .unwrap();
    assert_eq!((page.persons.len(), page.through), (0, last));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn earlier_persons_are_split_by_how_they_came_and_end_with_the_retention() {
    let Some(fx) = Fx::new("dt5c_earlier").await else {
        return;
    };
    four_arrivals(&fx).await;
    // The hand-off records live 90 days; the sign-up's event is kept longer.
    sqlx::query("DELETE FROM analytics.identification WHERE via = 'signup'")
        .execute(fx.w.t.test.admin())
        .await
        .unwrap();
    let dir = fx.directory();
    assert_eq!(
        dir.earlier(&fx.member(true), EarlierPersons::SignedUp, None, 10)
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    let all = async |which| {
        let (mut after, mut found, mut outside) = (None, Vec::new(), 0);
        loop {
            let page = dir.earlier(&fx.cx, which, after, 2).await.unwrap();
            found.extend(page.persons);
            outside += page.outside_retention;
            match page.next {
                Some(next) => after = Some(next),
                None => return (found, outside),
            }
        }
    };
    let (signups, outside) = all(EarlierPersons::SignedUp).await;
    assert_eq!(emails(&signups), ["customer@larkspur-bank.example"]);
    assert_eq!(
        signups[0].arrived,
        "2026-10-26T10:05:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(outside, 0);
    let (visitors, _) = all(EarlierPersons::KnownByEmail).await;
    assert_eq!(emails(&visitors), ["visitor@larkspur-bank.example"]);

    // Past 25 months a person is only counted.
    sqlx::query(
        "UPDATE analytics.person SET first_seen = first_seen - interval '26 months', \
         last_seen_at = last_seen_at - interval '26 months'",
    )
    .execute(fx.w.t.test.admin())
    .await
    .unwrap();
    for which in [EarlierPersons::SignedUp, EarlierPersons::KnownByEmail] {
        let (found, outside) = all(which).await;
        assert_eq!((found.len(), outside), (0, 1), "{which:?}");
    }
    fx.w.cleanup().await;
}

impl Fx {
    /// A server of the same product, in the namespace of the site.
    async fn server(&self) -> u16 {
        let id: i16 = sqlx::query_scalar(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             VALUES ('acme-api', 'Acme API', 'server', 'acme.example', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
        )
        .fetch_one(self.w.t.test.admin())
        .await
        .unwrap();
        u16::try_from(id).unwrap()
    }

    async fn sql(&self, sql: &'static str) {
        sqlx::query(sql)
            .execute(self.w.t.test.admin())
            .await
            .unwrap();
    }

    /// Who is listed as known by email since `since`, as `user of the address, arrival`.
    async fn known(&self, since: &str) -> Vec<(String, String)> {
        self.sql("UPDATE analytics.person SET updated_at = updated_at - interval '1 day'")
            .await;
        let dir = self.directory();
        let page = dir
            .known_by_email(&self.cx, since.parse().unwrap(), 0, 100)
            .await
            .unwrap();
        assert!(!page.more);
        shown(&page.persons)
    }

    /// The same of the earlier ones.
    async fn earlier(&self) -> Vec<(String, String)> {
        let dir = self.directory();
        let page = dir
            .earlier(&self.cx, EarlierPersons::KnownByEmail, None, 100)
            .await
            .unwrap();
        assert_eq!(page.next, None);
        shown(&page.persons)
    }
}

fn shown(persons: &[wrapt_analytics_api::ArrivedPerson]) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = persons
        .iter()
        .map(|p| {
            let email = p.card.email.as_deref().unwrap();
            let (user, _) = email.split_once('@').unwrap();
            (user.to_owned(), p.arrived.to_string())
        })
        .collect();
    all.sort();
    all
}

fn rows(of: &[(&str, &str)]) -> Vec<(String, String)> {
    of.iter()
        .map(|(user, at)| ((*user).to_owned(), (*at).to_owned()))
        .collect()
}

const T9: &str = "2026-10-26T09:00:00Z";
const T10: &str = "2026-10-26T10:00:00Z";
const T11: &str = "2026-10-26T11:00:00Z";
const T12: &str = "2026-10-26T12:00:00Z";

/// A namespace can hold a site and a server: the property of the identification says whether the
/// address came from a website, and the kept events say it for the persons from before that was
/// kept.
#[tokio::test]
async fn an_address_is_a_visitors_only_when_a_website_told_it() {
    let Some(fx) = Fx::new("dt5c_told_by").await else {
        return;
    };
    let (site, server) = (fx.property, fx.server().await);
    let email = |n: &str| json!({"email": format!("{n}@larkspur-bank.example")});
    let plan = json!({"plan": "team"});
    for (n, property, at, user, traits) in [
        (101, site, T10, "web", email("web")),
        (102, server, T10, "api", email("api")),
        // The site knows the person by an id only.
        (103, site, T10, "id", plan.clone()),
        (104, server, T11, "id", email("id")),
        // Both tell it, the server first.
        (105, server, T10, "both", email("both")),
        (106, site, T11, "both", email("both")),
        // The address the site told is replaced by one the server told.
        (107, site, T10, "moved", email("before")),
        (108, server, T11, "moved", email("moved")),
    ] {
        let anon = format!("anon-{n}");
        let user = format!("user-{user}");
        fx.identify_on(property, (at, at), n, &anon, &user, &traits)
            .await;
    }
    fx.identity().await;
    // A second run reads the same events again and changes nothing.
    let seq = "SELECT max(seq) FROM analytics.person";
    let last: i64 = sqlx::query_scalar(seq)
        .fetch_one(fx.w.t.test.admin())
        .await
        .unwrap();
    fx.identity().await;
    let again: i64 = sqlx::query_scalar(seq)
        .fetch_one(fx.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(again, last);
    let visitors = rows(&[("both", T10), ("web", T10)]);
    assert_eq!(fx.known(T10).await, visitors);
    assert_eq!(fx.earlier().await, visitors);

    // From before: nobody is a new arrival, and among the earlier ones is only who identified
    // on websites alone, as far as the kept events tell.
    fx.sql(
        "UPDATE analytics.person SET email_known_at = NULL, email_from_site = NULL, \
         created_at = '2026-10-01T00:00:00Z'",
    )
    .await;
    assert_eq!(fx.known(T9).await, []);
    assert_eq!(fx.earlier().await, rows(&[("web", "2026-10-01T00:00:00Z")]));
    fx.exec("ALTER TABLE {a}.events DELETE WHERE 1 SETTINGS mutations_sync = 2")
        .await;
    assert_eq!(fx.earlier().await, []);
    fx.w.cleanup().await;
}

/// The address arrives when an event first tells it, whatever the order the events are read in;
/// a new address of the same person and a merge do not make somebody new.
#[tokio::test]
async fn an_address_is_known_since_the_event_that_first_told_it() {
    let Some(fx) = Fx::new("dt5c_known_since").await else {
        return;
    };
    let email = |n: &str| json!({"email": format!("{n}@larkspur-bank.example")});
    let site = fx.property;
    let plan = json!({"plan": "team"});
    for (n, (happened, received), user, traits) in [
        // Known by an id for long; the address comes later.
        (111, (T9, T9), "late", plan),
        (112, (T11, T11), "late", email("late")),
        // The address was told before, and read only now.
        (113, (T9, T9), "old", email("old")),
        // The browser was offline: the earlier event is received after the later one.
        (114, (T11, T11), "offline", email("offline")),
        (115, (T9, T12), "offline", email("offline")),
        // Another address of somebody known.
        (116, (T9, T9), "moved", email("before")),
        (117, (T11, T11), "moved", email("moved")),
        (118, (T11, T11), "merged", email("merged")),
    ] {
        let anon = format!("anon-{n}");
        let user = format!("user-{user}");
        fx.identify_on(site, (happened, received), n, &anon, &user, &traits)
            .await;
    }
    fx.identity().await;
    assert_eq!(fx.known(T10).await, rows(&[("late", T11), ("merged", T11)]));
    assert_eq!(
        fx.earlier().await,
        rows(&[
            ("late", T11),
            ("merged", T11),
            ("moved", T9),
            ("offline", T9),
            ("old", T9)
        ])
    );

    // Somebody known since before is found to be the same person.
    fx.sql(
        "UPDATE analytics.person SET merged_into = \
           (SELECT person_id FROM analytics.person WHERE user_id = 'user-merged') \
         WHERE user_id = 'user-old'",
    )
    .await;
    assert_eq!(fx.known(T10).await, rows(&[("late", T11)]));
    assert!(fx.earlier().await.contains(&rows(&[("merged", T9)])[0]));
    // Known since before that was kept: earlier than any arrival.
    fx.sql(
        "UPDATE analytics.person SET email_known_at = NULL, email_from_site = NULL \
         WHERE user_id = 'user-old'",
    )
    .await;
    assert_eq!(
        fx.known(T9).await,
        rows(&[("late", T11), ("moved", T9), ("offline", T9)])
    );
    fx.w.cleanup().await;
}

/// The addresses Analytics still has, of any person, merged ones too, and also while it is off.
#[tokio::test]
async fn kept_addresses_are_those_a_person_still_has() {
    let Some(fx) = Fx::new("dt5c_kept").await else {
        return;
    };
    four_arrivals(&fx).await;
    let dir = fx.directory();
    let asked = [
        "visitor@larkspur-bank.example".to_owned(),
        " Lead@Larkspur-Bank.example".to_owned(),
        "nobody@larkspur-bank.example".to_owned(),
    ];
    assert_eq!(
        dir.kept_addresses(&fx.member(true), &asked)
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    fx.sql("UPDATE analytics.person SET merged_into = person_id WHERE user_id = 'user-71'")
        .await;
    let kept = dir.kept_addresses(&fx.cx, &asked).await.unwrap();
    let found: Vec<(&str, uuid::Uuid)> = kept
        .iter()
        .map(|k| (k.email.as_str(), k.person_id))
        .collect();
    let lead = email_user_id("lead@larkspur-bank.example");
    assert_eq!(
        found,
        [
            (asked[0].as_str(), person_id_for_user(NS, "user-71")),
            (asked[1].as_str(), person_id_for_user(NS, &lead)),
        ]
    );
    fx.w.cleanup().await;
}
