//! Creation under today's rules whatever the CRM's state (DR5b design D6, ADR-0126 section 5):
//! a Web form, a Campaigns partner and a meeting guest at a known organization create their
//! person through the Directory while the CRM is off (an unadopted record: legacy origin
//! `directory`, invisible to the CRM) and the CRM adopts it when it is back; a sign-up that is not
//! qualified creates nothing, with the CRM on and with it off (held); with the CRM on each caller
//! keeps calling the CRM and asserts its own source on the person. Needs
//! `WRAPT_TEST_DATABASE_URL`. Fictional data only.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_app::modules::directory::seam::{ParticipantInput, ReadPath, meetings_match};
use wrapt_core::Ctx;
use wrapt_crm_api::{
    EraseMode, IntakeVia, MatchFlags, Participant, SetMatchOverride, SubjectIdentifiers,
    VisitorIdentified,
};
use wrapt_jobs::JobError;
use wrapt_plugins_api::PluginState;

use crate::support::integrations::Api;
use crate::support::{MAYA, TOM, TestApp};

struct W {
    api: Api,
    cx: Ctx,
}

async fn world() -> W {
    let api = Api::new_relaxed(&[]).await;
    let cx = Ctx::system("creation.tests", api.t.app.platform.clock.clone());
    // The sessions hold `crm.pii`, as the people of a workspace that uses the CRM do: a person
    // with an address is created and shown with it.
    for user in [MAYA, TOM] {
        use wrapt_core::principal::{DataClass, Role};
        use wrapt_identity::GrantTarget;
        let admin = crate::support::session_cx(&api.t, MAYA, Role::Admin, 0);
        api.t
            .app
            .platform
            .identity
            .grant_data_class(
                &admin,
                GrantTarget::User(user),
                DataClass::CrmPii,
                "test grant",
                None,
            )
            .await
            .unwrap();
    }
    // The Directory serves once the back-fill is complete and a full drift run found nothing.
    let p = &api.t.app.platform;
    let job = wrapt_app::modules::crm::directory_backfill(p);
    assert!(job.run(&cx, 7, || false).await.unwrap().done);
    let drift = wrapt_app::modules::directory::drift_checker(p);
    assert_eq!(
        drift
            .check(&cx, wrapt_directory::DriftMode::Full)
            .await
            .unwrap()
            .drift,
        0
    );
    assert!(wrapt_app::modules::directory::gate(p).serves(&cx).await);
    W { api, cx }
}

async fn force_state(t: &TestApp, id: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

fn visitor(n: u128, email: &str, name: &str, via: IntakeVia) -> VisitorIdentified {
    VisitorIdentified {
        event_id: Uuid::from_u128(n),
        namespace: "acme".to_owned(),
        email: email.to_owned(),
        name: Some(name.to_owned()),
        via,
        company_hint: None,
        first_touch: None,
        last_touch: None,
        self_reported: None,
    }
}

impl W {
    async fn rest(&self, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
        let (status, _, body) = self
            .api
            .call(Some(&self.api.maya), verb, uri, body.as_ref())
            .await;
        assert_eq!(status, want, "{verb} {uri}: {body}");
        body
    }

    async fn rest_tom(&self, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
        let (status, _, body) = self
            .api
            .call(Some(&self.api.tom), verb, uri, body.as_ref())
            .await;
        assert_eq!(status, want, "{verb} {uri}: {body}");
        body
    }

    async fn text(&self, uri: &str) -> String {
        self.rest("GET", uri, None, 200).await.to_string()
    }

    async fn company(&self, name: &str, domain: &str, deal: bool) {
        let mut body = json!({"name": name, "domains": [domain]});
        if deal {
            body["deal"] = json!({});
        }
        self.rest("POST", "/api/v1/companies", Some(body), 201)
            .await;
    }

    async fn hand(&self, v: VisitorIdentified) -> Result<(), JobError> {
        let deps = wrapt_app::modules::web::deps(&self.api.t.app.platform);
        wrapt_web::hand_visitor_over(&deps, &self.cx, v, None).await
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.api.t.test.admin())
            .await
            .unwrap()
    }

    /// The Directory person with this address: `(id, key, sources)`.
    async fn person(&self, email: &str) -> Option<(Uuid, String, Vec<String>)> {
        sqlx::query_as::<_, (Uuid, i64, Vec<String>)>(
            "SELECT p.id, p.number, p.sources FROM directory.person p \
             JOIN directory.identifier i ON i.entity_id = p.id \
             WHERE i.kind = 'email' AND i.value_norm = $1 AND i.valid_to IS NULL",
        )
        .bind(email)
        .fetch_optional(self.api.t.test.admin())
        .await
        .unwrap()
        .map(|(id, n, mut sources)| {
            sources.sort();
            (id, format!("P-{n}"), sources)
        })
    }

    async fn origin(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT origin FROM crm.person WHERE id = $1")
            .bind(id)
            .fetch_one(self.api.t.test.admin())
            .await
            .unwrap()
    }

    async fn events(&self, kind: &str) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM events.outbox WHERE type = '{kind}'"
        ))
        .await
    }

    /// Runs the CRM's adoption of what the Directory created, as the held consumer does once the
    /// CRM is enabled again.
    async fn adopt(&self) {
        wrapt_testkit::events::drain(&self.api.t.app.platform.events, self.api.t.test.db())
            .await
            .unwrap();
        wrapt_testkit::jobs::drain_until_idle(
            &self.api.t.app.jobs,
            &self.api.t.app.platform.db,
            wrapt_testkit::jobs::DrainOptions::new(),
        )
        .await
        .unwrap();
        let p = &self.api.t.app.platform;
        wrapt_app::modules::crm::directory_adopt(p)
            .run(&self.cx, 0)
            .await
            .unwrap();
    }
}

/// CRM off: a form creates its person (an unadopted record the CRM does not show); with the CRM
/// back the consumer adopts it with the origin the CRM's own form path gives it.
#[tokio::test]
async fn web_form_lead_with_crm_off_created_then_adopted() {
    let w = world().await;
    let t = &w.api.t;
    w.company("Kestrel Robotics", "kestrel.example", false)
        .await;
    force_state(t, "crm", PluginState::Disabled).await;

    w.hand(visitor(
        1,
        "lena@form-off.example",
        "Lena Off",
        IntakeVia::Form,
    ))
    .await
    .unwrap();
    // A form at a known organization's domain, and the same address twice.
    w.hand(visitor(
        2,
        "finn@kestrel.example",
        "Finn Off",
        IntakeVia::Form,
    ))
    .await
    .unwrap();
    w.hand(visitor(
        3,
        "lena@form-off.example",
        "Lena Off",
        IntakeVia::Form,
    ))
    .await
    .unwrap();
    // A workspace domain and a disposable one are not people.
    w.hand(visitor(
        4,
        "ivo@wrapt.example",
        "Ivo Internal",
        IntakeVia::Form,
    ))
    .await
    .unwrap();
    w.hand(visitor(
        5,
        "dex@mailinator.com",
        "Dex Disposable",
        IntakeVia::Form,
    ))
    .await
    .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM directory.person").await,
        2,
        "two people, none for the workspace or the disposable domain"
    );

    let (lena, lena_key, sources) = w.person("lena@form-off.example").await.unwrap();
    assert_eq!(sources, ["web-analytics"]);
    assert_eq!(w.origin(lena).await, "directory");
    let name: String = sqlx::query_scalar("SELECT full_name FROM crm.person WHERE id = $1")
        .bind(lena)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(name, "Lena Off");
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM directory.person WHERE id = '{lena}' AND version > 1"
        ))
        .await,
        0,
        "the repeat changed nothing"
    );
    let (finn, _, _) = w.person("finn@kestrel.example").await.unwrap();
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.affiliation WHERE person_id = '{finn}'"
        ))
        .await,
        1,
        "linked to the organization of its domain"
    );

    // The CRM is back but has not run: its lists and search do not show the record.
    force_state(t, "crm", PluginState::Enabled).await;
    assert!(!w.text("/api/v1/people").await.contains(&lena_key));
    // It adopts on its own schedule; then it is an ordinary CRM person.
    w.adopt().await;
    assert_eq!(w.origin(lena).await, "web_form");
    assert_eq!(w.origin(finn).await, "web_form");
    let (_, _, sources) = w.person("lena@form-off.example").await.unwrap();
    assert_eq!(sources, ["crm", "web-analytics"]);
    assert!(w.text("/api/v1/people").await.contains(&lena_key));
    w.rest("GET", &format!("/api/v1/people/{lena_key}"), None, 200)
        .await;
    assert!(
        w.text("/api/v1/search?q=Lena").await.contains(&lena_key),
        "search finds the adopted person"
    );
}

/// With the CRM on the CRM decides and creates as today; Web then asserts its own source on the
/// person, once (a repeat writes no event).
#[tokio::test]
async fn web_intake_asserts_web_source() {
    let w = world().await;
    w.company("Kestrel Robotics", "kestrel.example", true).await;
    w.hand(visitor(
        1,
        "lena@form-on.example",
        "Lena On",
        IntakeVia::Form,
    ))
    .await
    .unwrap();
    let (lena, _, sources) = w.person("lena@form-on.example").await.unwrap();
    assert_eq!(sources, ["crm", "web-analytics"]);
    assert_ne!(w.origin(lena).await, "directory");
    // A sign-up that matches a person the CRM already has asserts the source on it too.
    w.hand(visitor(
        2,
        "lena@form-on.example",
        "Lena On",
        IntakeVia::Signup,
    ))
    .await
    .unwrap();
    let asserted = w.events("directory.identifier.asserted").await;
    w.hand(visitor(
        3,
        "lena@form-on.example",
        "Lena On",
        IntakeVia::Form,
    ))
    .await
    .unwrap();
    assert_eq!(
        w.events("directory.identifier.asserted").await,
        asserted,
        "an assertion that changes nothing is no event"
    );
    // The CRM's own person (created by a CRM user) gets the source from a later form.
    w.rest(
        "POST",
        "/api/v1/people",
        Some(json!({"full_name": "Own Person", "emails": [{"email": "own@form-on.example"}]})),
        201,
    )
    .await;
    w.hand(visitor(4, "own@form-on.example", "Own", IntakeVia::Form))
        .await
        .unwrap();
    let (_, _, sources) = w.person("own@form-on.example").await.unwrap();
    assert_eq!(sources, ["crm", "web-analytics"]);
}

/// A sign-up is eligible only for a known organization with an open deal or a paying status:
/// with the CRM on an unqualified one creates no person, and with the CRM off it is held (the
/// eligibility is a CRM fact) and creates none either; a qualified one with the CRM on creates as
/// today.
#[tokio::test]
async fn unqualified_signup_creates_no_person() {
    let w = world().await;
    let t = &w.api.t;
    w.company("Kestrel Robotics", "kestrel.example", true).await;
    w.company("Northwind Logistics", "northwind.example", false)
        .await;
    let people = || w.count("SELECT count(*) FROM directory.person");
    let before = people().await;

    // CRM on: no deal, and an unknown company.
    w.hand(visitor(
        1,
        "nia@northwind.example",
        "Nia",
        IntakeVia::Signup,
    ))
    .await
    .unwrap();
    w.hand(visitor(2, "ula@unknown.example", "Ula", IntakeVia::Signup))
        .await
        .unwrap();
    assert_eq!(people().await, before);

    // CRM off: held, whatever the company; nothing is created.
    force_state(t, "crm", PluginState::Disabled).await;
    for (n, email) in [
        (3, "sven@kestrel.example"),
        (4, "nia@northwind.example"),
        (5, "ula@unknown.example"),
    ] {
        let held = w.hand(visitor(n, email, "Held", IntakeVia::Signup)).await;
        assert!(
            matches!(held, Err(JobError::Snooze(_))),
            "{email}: {held:?}"
        );
    }
    assert_eq!(people().await, before);
    force_state(t, "crm", PluginState::Enabled).await;

    // CRM on, qualified: the CRM creates the person as today.
    w.hand(visitor(
        6,
        "sven@kestrel.example",
        "Sven",
        IntakeVia::Signup,
    ))
    .await
    .unwrap();
    assert_eq!(people().await, before + 1);
    let (sven, _, sources) = w.person("sven@kestrel.example").await.unwrap();
    assert_eq!(sources, ["crm", "web-analytics"]);
    assert_ne!(w.origin(sven).await, "directory");
}

/// Campaigns' partner creation without the CRM creates the person as the CRM's `ensure_person`
/// does (same name, address, project; no organization), and the CRM adopts it when it is back; with
/// the CRM on Campaigns asserts its own source on the person the CRM made.
#[tokio::test]
async fn ensure_person_with_crm_off() {
    let w = world().await;
    let t = &w.api.t;
    let mut keys = Vec::new();
    for slug in ["partners-on", "partners-off"] {
        let c = w
            .rest_tom(
                "POST",
                "/api/v1/campaigns",
                Some(
                    json!({"name": format!("Campaign {slug}"), "type": "webinar", "slug": slug,
                    "start": "2026-11-10", "end": "2026-12-10", "channels": ["linkedin"]}),
                ),
                201,
            )
            .await;
        keys.push(c["key"].as_str().unwrap().to_owned());
    }
    // CRM on: the CRM creates; Campaigns asserts its source.
    partner(&w, &keys[0], "Cal Partner", "cal@blog-on.example").await;
    let (cal, _, sources) = w.person("cal@blog-on.example").await.unwrap();
    assert_eq!(sources, ["campaigns", "crm"]);

    // CRM off: the Directory creates the person, unadopted.
    force_state(t, "crm", PluginState::Disabled).await;
    partner(&w, &keys[1], "Pia Partner", "pia@blog-off.example").await;
    let (pia, pia_key, sources) = w.person("pia@blog-off.example").await.unwrap();
    assert_eq!(sources, ["campaigns"]);
    assert_eq!(w.origin(pia).await, "directory");
    // Equal to what the CRM made for the same input: the same columns, one primary address, no
    // organization.
    let shape = |id: Uuid| async move {
        sqlx::query_as::<_, (String, String, String, bool, Uuid, i64)>(
            "SELECT p.status, p.visibility, e.match_key, e.is_primary, p.project_id, \
             (SELECT count(*) FROM crm.affiliation a WHERE a.person_id = p.id) \
             FROM crm.person p JOIN crm.person_email e ON e.person_id = p.id WHERE p.id = $1",
        )
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
    };
    let (on, off) = (shape(cal).await, shape(pia).await);
    assert_eq!(
        (&on.0, &on.1, on.3, on.4, on.5),
        (&off.0, &off.1, off.3, off.4, off.5)
    );
    assert!(off.2.starts_with("pia"), "{off:?}");
    // The same address again finds the person and creates no second one.
    let people = w.count("SELECT count(*) FROM directory.person").await;
    let (campaign_two, _, _) = (&keys[0], 0, 0);
    let again = w
        .rest_tom(
            "POST",
            &format!("/api/v1/campaigns/{campaign_two}/partners"),
            Some(
                json!({"new_person": {"full_name": "Pia Again", "email": "pia@blog-off.example"},
                "outlet": "Blog Two"}),
            ),
            201,
        )
        .await;
    assert_eq!(again["person"]["key"], pia_key, "{again}");
    assert_eq!(
        w.count("SELECT count(*) FROM directory.person").await,
        people
    );

    // CRM on again: the record is adopted and visible.
    force_state(t, "crm", PluginState::Enabled).await;
    assert!(!w.text("/api/v1/people").await.contains(&pia_key));
    w.adopt().await;
    assert_ne!(w.origin(pia).await, "directory");
    w.rest_tom("GET", &format!("/api/v1/people/{pia_key}"), None, 200)
        .await;
    let (_, _, sources) = w.person("pia@blog-off.example").await.unwrap();
    assert_eq!(sources, ["campaigns", "crm"]);
}

async fn partner(w: &W, campaign: &str, name: &str, email: &str) -> Value {
    let uri = format!("/api/v1/campaigns/{campaign}/partners");
    let body = json!({"new_person": {"full_name": name, "email": email}, "outlet": "Blog"});
    w.rest_tom("POST", &uri, Some(body), 201).await
}

fn request(meeting: &str, who: &[&str], private: bool, recruiting: bool) -> ParticipantInput {
    ParticipantInput {
        meeting_ref: meeting.to_owned(),
        owner_id: MAYA,
        participants: who
            .iter()
            .map(|email| Participant {
                email: (*email).to_owned(),
                display_name: Some("Guest Example".to_owned()),
            })
            .collect(),
        flags: MatchFlags {
            private,
            recruiting,
        },
    }
}

/// CRM off: a meeting's guest at a known organization becomes a person (under the CRM's rules:
/// not for private or recruiting meetings, the workspace domain, a disposable address, an erased
/// one or a meeting overridden to nobody), unadopted; the CRM adopts it with origin `meeting`.
#[tokio::test]
async fn meeting_guest_at_known_organization_with_crm_off_created_then_adopted() {
    let w = world().await;
    let t = &w.api.t;
    let p = &t.app.platform;
    w.company("Lumen Works", "lumen.example", false).await;
    w.rest(
        "POST",
        "/api/v1/people",
        Some(json!({"full_name": "Eve Example", "emails": [{"email": "eve@lumen.example"}]})),
        201,
    )
    .await;
    wrapt_app::modules::crm::privacy(p)
        .erase(
            &w.cx,
            &SubjectIdentifiers {
                emails: vec!["eve@lumen.example".to_owned()],
                person_refs: Vec::new(),
            },
            EraseMode::Delete,
        )
        .await
        .unwrap();
    let crm = wrapt_app::modules::crm::service(p);
    let nobody: SetMatchOverride = serde_json::from_value(
        json!({"subject_kind": "meeting", "subject_key": "M-9", "target": null}),
    )
    .unwrap();
    crm.set_override(&w.cx, nobody).await.unwrap();
    force_state(t, "crm", PluginState::Disabled).await;

    let none = w.count("SELECT count(*) FROM directory.person").await;
    for req in [
        request("M-2", &["priv@lumen.example"], true, false),
        request("M-3", &["rec@lumen.example"], false, true),
        request(
            "M-4",
            &["oli@wrapt.example", "dex@mailinator.com"],
            false,
            false,
        ),
        request("M-5", &["eve@lumen.example", "gil@gmail.com"], false, false),
        request("M-9", &["over@lumen.example"], false, false),
        request("M-6", &["unk@stranger.example"], false, false),
    ] {
        meetings_match(p, ReadPath::Directory, &w.cx, &req)
            .await
            .unwrap();
    }
    assert_eq!(
        w.count("SELECT count(*) FROM directory.person").await,
        none,
        "no person for private or recruiting meetings, the workspace or a disposable domain, an \
         erased address, a meeting overridden to nobody, free-mail or an unknown domain"
    );

    let links = meetings_match(
        p,
        ReadPath::Directory,
        &w.cx,
        &request("M-1", &["newcomer@lumen.example"], false, false),
    )
    .await
    .unwrap();
    assert_eq!(links.companies, ["C-1"]);
    let (newcomer, key, sources) = w.person("newcomer@lumen.example").await.unwrap();
    assert_eq!(links.addresses[0].person.as_deref(), Some(key.as_str()));
    assert_eq!(sources, ["meetings"]);
    assert_eq!(w.origin(newcomer).await, "directory");
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.affiliation WHERE person_id = '{newcomer}'"
        ))
        .await,
        1
    );
    // Asked again, the same person: no second record.
    meetings_match(
        p,
        ReadPath::Directory,
        &w.cx,
        &request("M-1", &["newcomer@lumen.example"], false, false),
    )
    .await
    .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM directory.person").await,
        none + 1
    );

    force_state(t, "crm", PluginState::Enabled).await;
    assert!(!w.text("/api/v1/people").await.contains(&key));
    w.adopt().await;
    assert_eq!(w.origin(newcomer).await, "meeting");
    w.rest("GET", &format!("/api/v1/people/{key}"), None, 200)
        .await;
}

// -- The erasure guard and a held address -------------------------------------

/// What creating a person would add: the Directory's people, its graph entities and the CRM's
/// legacy people.
async fn rows(w: &W) -> (i64, i64, i64) {
    (
        w.count("SELECT count(*) FROM directory.person").await,
        w.count("SELECT count(*) FROM graph.entity").await,
        w.count("SELECT count(*) FROM crm.person").await,
    )
}

/// `ensure_person` of the Web plugin with `policy`.
async fn ensure(
    w: &W,
    email: &str,
    policy: wrapt_directory_api::CreationPolicy,
) -> Result<wrapt_directory_api::Ensured, wrapt_directory_api::DirectoryError> {
    use wrapt_directory_api::{AssertionMethod, EnsurePerson, OrganizationLink};
    let p = &w.api.t.app.platform;
    let writer = wrapt_app::modules::directory::writer_for(p, "web-analytics");
    let mut tx = wrapt_db::Tx::begin(
        w.api.t.test.db(),
        wrapt_db::Schema::parse("web").unwrap(),
        &w.cx,
    )
    .await
    .unwrap();
    let out = writer
        .ensure_person(
            &mut tx,
            &EnsurePerson {
                project: wrapt_projects_api::DEFAULT_PROJECT_ID,
                email: email.to_owned(),
                display_name: None,
                policy,
                method: AssertionMethod::Form,
                organization: OrganizationLink::None,
            },
        )
        .await;
    if out.is_ok() {
        tx.commit().await.unwrap();
    } else {
        let _ = tx.rollback().await;
    }
    out
}

/// With the CRM off, an address `erased` in one ledger only creates nothing through a Web form or
/// `ensure_person`, while another address still creates.
async fn creation_refused_for(erased: &str, other: &str, tombstone: impl AsyncFnOnce(&W)) {
    use wrapt_directory_api::{CreationPolicy, ResolveRule};
    let w = world().await;
    force_state(&w.api.t, "crm", PluginState::Disabled).await;
    tombstone(&w).await;
    let before = rows(&w).await;

    w.hand(visitor(1, erased, "Erased Form", IntakeVia::Form))
        .await
        .unwrap();
    assert_eq!(rows(&w).await, before, "a form creates nothing");
    let out = ensure(&w, erased, CreationPolicy::Always).await.unwrap();
    assert!(out.person.is_none(), "{out:?}");
    assert_eq!(out.rule, ResolveRule::Erased);
    assert_eq!(rows(&w).await, before, "ensure_person creates nothing");
    assert!(w.person(erased).await.is_none());

    // A different address still creates.
    w.hand(visitor(2, other, "Other Form", IntakeVia::Form))
        .await
        .unwrap();
    assert!(w.person(other).await.is_some());
    assert_eq!(rows(&w).await.0, before.0 + 1);
}

#[tokio::test]
async fn creation_refused_for_an_address_in_the_crm_ledger() {
    creation_refused_for(
        "gone@erased-crm.example",
        "kept@erased-crm.example",
        async |w| {
            // The migration seeds the CRM's erasure key.
            let key: Vec<u8> = sqlx::query_scalar("SELECT key FROM crm.erasure_key WHERE id = 1")
                .fetch_one(w.api.t.test.admin())
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO crm.erased_identifier (key_hash, erased_at) VALUES ($1, now())",
            )
            .bind(wrapt_crm::matching::erased::key_hash(
                &key,
                "gone@erased-crm.example",
            ))
            .execute(w.api.t.test.admin())
            .await
            .unwrap();
        },
    )
    .await;
}

#[tokio::test]
async fn creation_refused_for_an_address_tombstoned_in_privacy() {
    creation_refused_for(
        "gone@erased-privacy.example",
        "kept@erased-privacy.example",
        async |w| {
            use wrapt_privacy_api::IdentifierKind;
            let hash = wrapt_privacy::tombstone::hash(
                wrapt_privacy::config::DEV_PEPPER,
                IdentifierKind::Email,
                "gone@erased-privacy.example",
            );
            sqlx::query(
                "INSERT INTO privacy.tombstone (id_hash, kind, erased_at) VALUES ($1, $2, now())",
            )
            .bind(hash.to_vec())
            .bind(IdentifierKind::Email.as_str())
            .execute(w.api.t.test.admin())
            .await
            .unwrap();
        },
    )
    .await;
}

#[tokio::test]
async fn creation_refused_for_an_address_in_the_analytics_tombstones() {
    creation_refused_for(
        "gone@erased-analytics.example",
        "kept@erased-analytics.example",
        async |w| {
            use wrapt_analytics::{TombstoneKind, id_hash};
            sqlx::query(
                "INSERT INTO analytics.erasure_tombstone (kind, namespace, id_hash, erased_at) \
                 VALUES ('email', '', $1, now())",
            )
            .bind(id_hash(TombstoneKind::Email, "gone@erased-analytics.example").to_vec())
            .execute(w.api.t.test.admin())
            .await
            .unwrap();
        },
    )
    .await;
}

/// An address a trashed person still holds creates no second person, however often it is
/// submitted, and no person is left without its address.
#[tokio::test]
async fn creation_does_not_duplicate_a_trashed_persons_address() {
    use wrapt_directory_api::CreationPolicy;
    let w = world().await;
    let email = "held@trashed.example";
    let made = w
        .rest(
            "POST",
            "/api/v1/people",
            Some(json!({"full_name": "Held Person", "emails": [{"email": email}]})),
            201,
        )
        .await;
    let key = made["key"].as_str().unwrap().to_owned();
    wrapt_app::modules::crm::delete_created_person(&w.api.t.app.platform, &w.cx, &key)
        .await
        .unwrap();
    force_state(&w.api.t, "crm", PluginState::Disabled).await;
    let before = rows(&w).await;
    let people_before = w
        .count("SELECT count(*) FROM directory.identifier WHERE kind = 'email'")
        .await;

    for n in 1..=2 {
        w.hand(visitor(n, email, "Held Again", IntakeVia::Form))
            .await
            .unwrap();
        assert_eq!(rows(&w).await, before, "form {n} creates nothing");
    }
    for _ in 0..2 {
        let out = ensure(&w, email, CreationPolicy::Always).await;
        if let Ok(out) = &out {
            assert!(out.person.is_none_or(|p| !p.created), "{out:?}");
        }
        assert_eq!(rows(&w).await, before, "ensure_person creates nothing");
    }
    assert_eq!(
        w.count(
            "SELECT count(*) FROM directory.person p WHERE NOT EXISTS \
             (SELECT 1 FROM directory.identifier i WHERE i.entity_id = p.id AND i.kind = 'email')"
        )
        .await,
        0,
        "no person without an address"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM directory.identifier WHERE kind = 'email'")
            .await,
        people_before
    );
}

// -- A forced deadlock is rerun (DR5c part 1, task 1) -----------------------------------------

/// A deadlock in the Directory write (forced once, `40P01`) aborts the creation's transaction;
/// `Creator::ensure` runs it again, so the Web form, the Meetings guest and the Campaigns partner
/// are each created on their first call, once, with the plugin as the source.
#[tokio::test]
async fn a_forced_deadlock_in_creation_is_rerun_for_web_meetings_and_campaigns() {
    let w = world().await;
    let t = &w.api.t;
    let p = &t.app.platform;
    w.company("Lumen Works", "lumen.example", false).await;
    let campaign = w
        .rest_tom(
            "POST",
            "/api/v1/campaigns",
            Some(
                json!({"name": "Campaign forced", "type": "webinar", "slug": "forced",
                "start": "2026-11-10", "end": "2026-12-10", "channels": ["linkedin"]}),
            ),
            201,
        )
        .await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    force_state(t, "crm", PluginState::Disabled).await;
    let fault = async || {
        wrapt_testkit::faults::raise_once(t.test.admin(), "directory.person", "40P01")
            .await
            .unwrap();
    };

    fault().await;
    w.hand(visitor(
        1,
        "lena@forced.example",
        "Lena Forced",
        IntakeVia::Form,
    ))
    .await
    .unwrap();
    let (_, _, sources) = w.person("lena@forced.example").await.unwrap();
    assert_eq!(sources, ["web-analytics"]);

    fault().await;
    let links = meetings_match(
        p,
        ReadPath::Directory,
        &w.cx,
        &request("M-1", &["newcomer@lumen.example"], false, false),
    )
    .await
    .unwrap();
    assert_eq!(links.companies, ["C-1"]);
    let (_, _, sources) = w.person("newcomer@lumen.example").await.unwrap();
    assert_eq!(sources, ["meetings"]);

    fault().await;
    partner(&w, &campaign, "Pia Forced", "pia@forced.example").await;
    let (_, _, sources) = w.person("pia@forced.example").await.unwrap();
    assert_eq!(sources, ["campaigns"]);

    assert_eq!(
        w.count("SELECT count(*) FROM directory.person").await,
        3,
        "each person exists once"
    );
}
