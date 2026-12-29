//! The creation sources of Web Analytics (ADR-0126 section 6): product sign-ups and identified
//! website visitors, from the tracker's events through the identity job and the hand-off to the
//! Directory. Off, everything is as without them; on, each creates exactly what its statement
//! says. Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*`. Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_crm_api::{EraseMode, SubjectIdentifiers};
use wrapt_jobs::JobError;

use crate::support::sources::{
    Admin, after_the_list, counts, crm_creates, held, hold, made, made_of, serve, sources_of, told,
};
use crate::web_identification::{World, form_traits};

const SIGNUPS: &str = "web-analytics.product_signups";
const VISITORS: &str = "web-analytics.identified_visitors";

async fn world(name: &str) -> Option<(World, Admin)> {
    let w = World::new(name).await?;
    serve(&w.t).await;
    let admin = Admin::new(&w.t).await;
    Some((w, admin))
}

impl World {
    /// A signed-in user of the product gives an address, not through a form.
    async fn visits(&self, user: &str, email: &str) {
        let name = user.to_uppercase();
        self.identify(
            &format!("anon-{user}"),
            user,
            &json!({"email": email, "name": name}),
        )
        .await;
    }

    async fn signs_up(&self, user: &str, email: &str) {
        self.visits(user, email).await;
        self.signup(user).await;
    }

    /// The identity job, the hand-off and everything it queues.
    async fn hands_over(&self) {
        self.identity().await;
        self.handoff().await;
        self.settle().await;
    }

    async fn known_visitors(&self) -> usize {
        wrapt_web::run_known_visitors(&self.deps(), self.clock())
            .await
            .unwrap()
    }

    fn wait(&self, minutes: i64) {
        self.t
            .clock
            .advance(jiff::SignedDuration::from_mins(minutes));
        self.now();
    }

    /// The daily retention job of Web.
    async fn retention(&self) {
        let p = &self.t.app.platform;
        p.plugin_gate.refresh(&p.plugins).await.unwrap();
        let cx = Ctx::system("sources.tests", self.clock());
        let mut tx = wrapt_db::Tx::begin(self.t.test.db(), wrapt_web::SCHEMA, &cx)
            .await
            .unwrap();
        let jobs = p.late_jobs.get().unwrap();
        let draft = wrapt_jobs::JobDraft::new(wrapt_web::retention_logs::KIND, &json!({}));
        jobs.enqueue(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
        self.settle().await;
    }

    async fn erase(&self, email: &str) {
        let cx = Ctx::system("sources.tests", self.clock());
        wrapt_app::modules::crm::privacy(&self.t.app.platform)
            .erase(
                &cx,
                &SubjectIdentifiers {
                    emails: vec![email.to_owned()],
                    person_refs: Vec::new(),
                },
                EraseMode::Delete,
            )
            .await
            .unwrap();
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn product_signups_become_people_only_while_their_source_is_on() {
    let Some((w, admin)) = world("web_sources_signups").await else {
        return;
    };
    w.now();
    w.signs_up("pia", "pia@northwind-logistics.example").await;
    let before = held(&w.t).await;
    w.hands_over().await;
    assert_eq!(held(&w.t).await, before, "off: a sign-up creates nobody");

    w.wait(1);
    admin.switch(SIGNUPS, true).await;
    w.settle().await;
    assert_eq!(
        held(&w.t).await,
        before,
        "on: only what arrives from now on"
    );
    w.wait(1);
    // Nobody the rules know, a known company without a deal, and free mail.
    w.signs_up("mia", "mia@unknown.example").await;
    w.signs_up("ned", "ned@northwind-logistics.example").await;
    w.signs_up("fay", "fay@gmail.com").await;
    // A company with a deal: the CRM's own rule, as before.
    w.signs_up("tom", "tom@kestrel-robotics.example").await;
    // Never: a disposable address and one of the workspace.
    w.signs_up("dex", "dex@mailinator.com").await;
    w.signs_up("oli", "oli@wrapt.example").await;
    // Not a sign-up: somebody who only gave an address, and a form.
    w.visits("vic", "vic@visitor.example").await;
    w.identify("anon-lea", "", &form_traits("lea@reader.example"))
        .await;
    w.hands_over().await;

    let people = made(&w.t).await;
    let shown: Vec<(&str, &str)> = people
        .iter()
        .map(|m| (m.value.as_str(), m.name.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("fay@gmail.com", "FAY"),
            ("mia@unknown.example", "MIA"),
            ("ned@northwind-logistics.example", "NED"),
        ]
    );
    for person in &people {
        assert_eq!(person.creation_source, SIGNUPS);
        assert_eq!(person.data_class.as_deref(), Some("analytics.pii"));
        assert!(person.sources.contains(&"web-analytics".to_owned()));
        assert!(!person.sources.contains(&"crm".to_owned()));
        let kept: Vec<&String> = person.evidence.as_object().unwrap().keys().collect();
        assert_eq!(
            kept,
            ["creation_source", "product", "signed_up_at"],
            "{}",
            person.evidence
        );
        assert_eq!(person.evidence["product"], "acme");
    }
    // Only the organization that was known is linked, and none is created.
    assert_eq!(
        w.count(
            "SELECT count(*) FROM directory.relation r JOIN directory.person p ON p.id = r.from_id \
             WHERE p.creation_source IS NOT NULL AND r.valid_to IS NULL"
        )
        .await,
        1
    );
    assert_eq!(held(&w.t).await.1, before.1);
    // The CRM made Tom and Lea by its own rules and shows neither of the others.
    let (status, crm) = admin.call("GET", "/api/v1/people", None, None).await;
    assert_eq!(status, 200);
    let crm = crm.to_string();
    for name in ["\"MIA\"", "\"NED\"", "\"FAY\""] {
        assert!(!crm.contains(name), "{name} in {crm}");
    }
    assert!(crm.contains("\"TOM\""), "{crm}");

    // Off again: nobody new, and nobody goes.
    admin.switch(SIGNUPS, false).await;
    let there = held(&w.t).await;
    w.wait(1);
    w.signs_up("sol", "sol@later.example").await;
    w.hands_over().await;
    assert_eq!(held(&w.t).await, there);
    assert_eq!(made(&w.t).await, people);
}

/// While the CRM is off a sign-up waits for it as before; with the source on the person is there
/// at once, and the CRM still decides about the sign-up when it is back.
#[tokio::test]
async fn a_signup_becomes_a_person_while_the_crm_is_off_and_still_waits_for_it() {
    let Some((w, admin)) = world("web_sources_crm_off").await else {
        return;
    };
    let crm = async |on: bool| {
        let state = if on { "enabled" } else { "disabled" };
        sqlx::query("UPDATE plugins.plugin SET state = $1 WHERE id = 'crm'")
            .bind(state)
            .execute(w.t.test.admin())
            .await
            .unwrap();
        let p = &w.t.app.platform;
        p.plugin_gate.refresh(&p.plugins).await.unwrap();
    };
    let cx = Ctx::system("sources.tests", w.clock());
    let signup = |n: u128, email: &str| wrapt_crm_api::VisitorIdentified {
        event_id: uuid::Uuid::from_u128(n),
        namespace: "acme".to_owned(),
        email: email.to_owned(),
        name: Some("Tia Example".to_owned()),
        via: wrapt_crm_api::IntakeVia::Signup,
        company_hint: None,
        first_touch: None,
        last_touch: None,
        self_reported: None,
    };
    let now = || Some(w.t.clock.now());
    crm(false).await;
    let deps = w.deps();
    let kestrel = "tia@kestrel-robotics.example";
    let held_job = wrapt_web::hand_visitor_over(&deps, &cx, signup(1, kestrel), now()).await;
    assert!(matches!(held_job, Err(JobError::Snooze(_))));
    assert!(made(&w.t).await.is_empty());

    admin.switch(SIGNUPS, true).await;
    w.wait(1);
    // The one that waits is older than the switch.
    let old = Some("2026-10-26T10:00:00Z".parse().unwrap());
    let held_job = wrapt_web::hand_visitor_over(&deps, &cx, signup(1, kestrel), old).await;
    assert!(matches!(held_job, Err(JobError::Snooze(_))));
    assert!(made(&w.t).await.is_empty());
    for _ in 0..2 {
        let held_job = wrapt_web::hand_visitor_over(&deps, &cx, signup(2, kestrel), now()).await;
        assert!(matches!(held_job, Err(JobError::Snooze(_))));
        assert_eq!(made_of(&w.t).await, [kestrel]);
    }

    // The CRM is back: its rule creates a person at a company with a deal, and it is this one.
    crm(true).await;
    let people = held(&w.t).await.0;
    wrapt_web::hand_visitor_over(&deps, &cx, signup(2, kestrel), now())
        .await
        .unwrap();
    assert_eq!(held(&w.t).await.0, people);
    assert!(made(&w.t).await.is_empty(), "the CRM took the person over");
    let (_, shown) = admin.call("GET", "/api/v1/people", None, None).await;
    assert!(shown.to_string().contains("Tia Example"), "{shown}");
}

#[tokio::test]
async fn identified_visitors_become_people_only_while_their_source_is_on() {
    let Some((w, admin)) = world("web_sources_visitors").await else {
        return;
    };
    w.now();
    w.visits("ada", "ada@early.example").await;
    let before = held(&w.t).await;
    w.hands_over().await;
    w.wait(20);
    assert_eq!(w.known_visitors().await, 0);
    assert_eq!(held(&w.t).await, before, "off: nobody");
    assert_eq!(
        w.count("SELECT count(*) FROM web.handoff_cursor WHERE name = 'known_by_email'")
            .await,
        0,
        "off: nobody is read"
    );

    admin.switch(VISITORS, true).await;
    w.wait(1);
    w.visits("vic", "vic@visitor.example").await;
    w.visits("dex", "dex@mailinator.com").await;
    w.visits("oli", "oli@wrapt.example").await;
    // A form and a sign-up have their own rules.
    w.identify("anon-lea", "", &form_traits("lea@reader.example"))
        .await;
    w.identify("anon-kim", "kim", &form_traits("kim@reader.example"))
        .await;
    w.signs_up("mia", "mia@unknown.example").await;
    w.hands_over().await;
    assert_eq!(w.known_visitors().await, 0, "a form may still follow");
    w.wait(11);
    w.known_visitors().await;
    let people = made(&w.t).await;
    assert_eq!(people.len(), 1, "{people:?}");
    let vic = &people[0];
    assert_eq!(
        (vic.value.as_str(), vic.name.as_str()),
        ("vic@visitor.example", "VIC")
    );
    assert_eq!(vic.creation_source, VISITORS);
    assert_eq!(vic.data_class.as_deref(), Some("analytics.pii"));
    let kept: Vec<&String> = vic.evidence.as_object().unwrap().keys().collect();
    assert_eq!(
        kept,
        ["creation_source", "first_visit", "last_visit", "site"]
    );
    assert_eq!(vic.evidence["site"], "acme");
    assert_eq!(w.known_visitors().await, 0, "handed over once");
    assert_eq!(made(&w.t).await, people);

    admin.switch(VISITORS, false).await;
    w.wait(1);
    w.visits("sol", "sol@later.example").await;
    w.hands_over().await;
    w.wait(11);
    assert_eq!(w.known_visitors().await, 0);
    assert_eq!(made(&w.t).await, people);
}

/// Web Analytics is switched off while its job is at work: from then on it creates nobody, though
/// its source stays switched on.
#[tokio::test]
async fn a_plugin_that_was_switched_off_creates_nobody() {
    let Some((w, admin)) = world("web_sources_plugin_off").await else {
        return;
    };
    admin.switch(VISITORS, true).await;
    w.wait(1);
    w.visits("vic", "vic@visitor.example").await;
    w.hands_over().await;
    w.wait(11);
    sqlx::query("UPDATE plugins.plugin SET state = 'disabled' WHERE id = 'web-analytics'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(w.known_visitors().await, 1, "the job had the visitor");
    assert!(made(&w.t).await.is_empty());
}

/// The product of a sign-up can be a server: it has no site, so somebody known only there is no
/// website visitor.
#[tokio::test]
async fn somebody_known_only_to_a_server_is_no_website_visitor() {
    let Some((w, admin)) = world("web_sources_server").await else {
        return;
    };
    sqlx::query("UPDATE analytics.property SET kind = 'server'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    admin.switch(VISITORS, true).await;
    w.wait(1);
    w.visits("vic", "vic@visitor.example").await;
    w.hands_over().await;
    w.wait(11);
    w.known_visitors().await;
    assert!(made(&w.t).await.is_empty());
    assert_eq!(counts(&admin.preview(VISITORS).await), [0, 0, 0, 0, 0]);
}

/// A site and a server can share a namespace. Only who gave the address on the site is a website
/// visitor, now and among the earlier ones.
#[tokio::test]
async fn an_address_only_a_server_told_makes_no_website_visitor() {
    let Some((w, admin)) = world("web_sources_shared").await else {
        return;
    };
    let server = w.server().await;
    w.now();
    w.visits("ada", "ada@visitor.example").await;
    let site = w.through(server);
    w.visits("api", "api@visitor.example").await;
    w.hands_over().await;
    w.wait(1);
    admin.switch(VISITORS, true).await;
    w.wait(1);
    w.visits("bot", "bot@visitor.example").await;
    // The server says the address of somebody the site knows by an id only.
    w.through(site);
    w.identify("anon-cy", "cy", &json!({"plan": "team"})).await;
    w.through(server);
    w.visits("cy", "cy@visitor.example").await;
    // Both say it, the server first.
    w.visits("ned", "ned@visitor.example").await;
    w.through(site);
    w.visits("ned", "ned@visitor.example").await;
    w.visits("vic", "vic@visitor.example").await;
    w.hands_over().await;
    w.wait(11);
    w.known_visitors().await;
    assert_eq!(
        made_of(&w.t).await,
        ["ned@visitor.example", "vic@visitor.example"]
    );
    let preview = admin.preview(VISITORS).await;
    assert_eq!(counts(&preview), [1, 0, 2, 0, 0], "{preview}");
    admin.start(VISITORS, &preview).await;
    w.settle().await;
    assert_eq!(
        made_of(&w.t).await,
        [
            "ada@visitor.example",
            "ned@visitor.example",
            "vic@visitor.example"
        ]
    );
}

/// What arrives is the address: somebody the site knew by an id before the switch and who gives
/// the address after it is new, and an address from before the switch is not, however late the
/// job that reads it runs.
#[tokio::test]
async fn a_visitor_arrives_when_the_address_becomes_known() {
    let Some((w, admin)) = world("web_sources_arrival").await else {
        return;
    };
    w.now();
    w.identify("anon-eli", "eli", &json!({"plan": "team"}))
        .await;
    w.identity().await;
    w.wait(1);
    w.visits("ada", "ada@visitor.example").await;
    w.wait(1);
    admin.switch(VISITORS, true).await;
    w.wait(1);
    w.visits("eli", "eli@visitor.example").await;
    w.hands_over().await;
    w.wait(11);
    w.known_visitors().await;
    assert_eq!(made_of(&w.t).await, ["eli@visitor.example"]);
    let preview = admin.preview(VISITORS).await;
    assert_eq!(counts(&preview), [1, 0, 1, 0, 0], "{preview}");
}

/// Earlier sign-ups and visitors come only with a back-fill, each with its own source; an erased
/// person and one past the retention do not.
#[tokio::test]
async fn earlier_signups_and_visitors_are_added_by_a_back_fill() {
    let Some((w, admin)) = world("web_sources_backfill").await else {
        return;
    };
    w.now();
    w.signs_up("mia", "mia@unknown.example").await;
    w.signs_up("gus", "gus@gone.example").await;
    w.signs_up("old", "old@ancient.example").await;
    w.signs_up("tom", "tom@kestrel-robotics.example").await;
    w.signs_up("dex", "dex@mailinator.com").await;
    w.visits("vic", "vic@visitor.example").await;
    w.identify("anon-kim", "kim", &form_traits("kim@reader.example"))
        .await;
    w.hands_over().await;
    // Erased after the CRM's people were made; Analytics still has the visit.
    w.erase("gus@gone.example").await;
    sqlx::query(
        "UPDATE analytics.person SET first_seen = first_seen - interval '26 months', \
           last_seen_at = last_seen_at - interval '26 months' WHERE user_id = 'old'",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let before = held(&w.t).await;

    w.wait(1);
    admin.switch(SIGNUPS, true).await;
    admin.switch(VISITORS, true).await;
    w.wait(11);
    assert_eq!(w.known_visitors().await, 0, "they were there before");
    // New, erased, known (Tom), kept out (a disposable address), past the retention.
    let preview = admin.preview(SIGNUPS).await;
    assert_eq!(counts(&preview), [1, 1, 1, 1, 1], "{preview}");
    assert_eq!(held(&w.t).await, before, "a preview creates nobody");
    let run = admin.start(SIGNUPS, &preview).await;
    w.settle().await;
    let run = admin.run(&run).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(counts(&run), [1, 1, 1, 1]);
    assert_eq!(made_of(&w.t).await, ["mia@unknown.example"]);

    let preview = admin.preview(VISITORS).await;
    assert_eq!(counts(&preview), [1, 0, 0, 0, 0], "{preview}");
    let run = admin.start(VISITORS, &preview).await;
    w.settle().await;
    assert_eq!(admin.run(&run).await["state"], "finished");
    let people: Vec<(String, String)> = made(&w.t)
        .await
        .into_iter()
        .map(|m| (m.value, m.creation_source))
        .collect();
    assert_eq!(
        people,
        [
            ("mia@unknown.example".to_owned(), SIGNUPS.to_owned()),
            ("vic@visitor.example".to_owned(), VISITORS.to_owned()),
        ]
    );
    let audit: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action LIKE 'directory.backfill.%'",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(audit.len(), 4);
    assert!(audit.iter().all(|d| !d.to_string().contains('@')));
}

/// A visitor whose identity is gone from Analytics after the back-fill read its list is not added.
#[tokio::test]
async fn a_visitor_whose_identity_is_gone_is_not_added_by_a_back_fill() {
    let Some((w, admin)) = world("web_sources_gone").await else {
        return;
    };
    w.now();
    w.visits("vic", "vic@visitor.example").await;
    w.visits("gus", "gus@visitor.example").await;
    w.visits("ned", "ned@visitor.example").await;
    w.hands_over().await;
    w.wait(11);
    admin.switch(VISITORS, true).await;
    let preview = admin.preview(VISITORS).await;
    assert_eq!(counts(&preview), [3, 0, 0, 0, 0], "{preview}");
    let run = admin.start(VISITORS, &preview).await;
    after_the_list(&w.t, w.settle(), async {
        for sql in [
            "DELETE FROM analytics.person WHERE user_id = 'gus'",
            "UPDATE analytics.person SET email = 'other@visitor.example' WHERE user_id = 'ned'",
        ] {
            sqlx::query(sql).execute(w.t.test.admin()).await.unwrap();
        }
    })
    .await;
    let run = admin.run(&run).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(counts(&run), [1, 0, 0, 2]);
    assert_eq!(made_of(&w.t).await, ["vic@visitor.example"]);
}

/// What the sources wrote about a visitor ends when Analytics keeps no identity with the address
/// any more, also while Web Analytics is off. Another identity or a legal hold keeps it, and so
/// does what another plugin says. The record stays.
#[tokio::test]
async fn what_a_visit_told_ends_when_no_identity_keeps_the_address() {
    let Some((w, admin)) = world("web_sources_expiry").await else {
        return;
    };
    admin.switch(SIGNUPS, true).await;
    admin.switch(VISITORS, true).await;
    w.wait(1);
    w.visits("ada", "ada@visitor.example").await;
    w.visits("kim", "kim@kestrel-robotics.example").await;
    w.visits("eli", "eli@visitor.example").await;
    w.visits("eli2", "eli@visitor.example").await;
    w.visits("hal", "hal@visitor.example").await;
    w.visits("tia", "tia@visitor.example").await;
    w.visits("vic", "vic@visitor.example").await;
    w.signs_up("mia", "mia@unknown.example").await;
    w.hands_over().await;
    w.wait(11);
    w.known_visitors().await;
    w.settle().await;
    assert_eq!(made_of(&w.t).await.len(), 7);
    let works_at = "SELECT count(*) FROM directory.relation r JOIN directory.person p \
                      ON p.id = r.from_id WHERE p.display_name = 'KIM'";
    let affiliated = "SELECT count(*) FROM crm.affiliation a JOIN crm.person p \
                        ON p.id = a.person_id WHERE p.full_name = 'KIM'";
    assert_eq!((w.count(works_at).await, w.count(affiliated).await), (1, 1));
    crm_creates(&w.t, "Tia Example", "tia@visitor.example").await;
    let hal = w
        .count("SELECT number FROM directory.person WHERE display_name = 'HAL'")
        .await;
    hold(&admin, &format!("P-{hal}")).await;

    for sql in [
        "UPDATE analytics.person SET first_seen = first_seen - interval '26 months', \
           last_seen_at = last_seen_at - interval '26 months' \
         WHERE user_id IN ('ada', 'kim', 'eli', 'hal', 'tia', 'mia')",
        "UPDATE plugins.plugin SET state = 'disabled' WHERE id = 'web-analytics'",
    ] {
        sqlx::query(sql).execute(w.t.test.admin()).await.unwrap();
    }
    w.retention().await;
    assert_eq!(made_of(&w.t).await.len(), 6, "Analytics still has them all");

    let before = held(&w.t).await;
    w.t.app.platform.privacy.plan_sweep().await.unwrap();
    w.settle().await;
    let left = "SELECT count(*) FROM analytics.person WHERE user_id IN ('ada', 'eli', 'hal')";
    assert_eq!(w.count(left).await, 0, "the retention of Analytics");
    for (table, name) in [("person", "away"), ("away", "person")] {
        let sql = format!("ALTER TABLE analytics.{table} RENAME TO {name}");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(w.t.test.admin())
            .await
            .unwrap();
        if name == "away" {
            let cx = Ctx::system("sources.tests", w.clock());
            let failed = w.deps().people.end_unkept_visitors(&cx).await;
            assert!(failed.is_err(), "{failed:?}");
        }
    }
    assert_eq!(made_of(&w.t).await.len(), 6, "what cannot be read stays");
    w.retention().await;
    assert_eq!(
        made_of(&w.t).await,
        [
            "eli@visitor.example",
            "hal@visitor.example",
            "vic@visitor.example"
        ],
        "another identity, a held person, a recent visit"
    );
    for (name, email) in [
        ("ADA", "ada@visitor.example"),
        ("KIM", "kim@kestrel-robotics.example"),
        ("MIA", "mia@unknown.example"),
    ] {
        assert!(told(&w.t, email).await.is_empty(), "{email}");
        assert!(sources_of(&w.t, name).await.is_empty(), "{name}");
    }
    assert_eq!((w.count(works_at).await, w.count(affiliated).await), (0, 0));
    assert_eq!(held(&w.t).await, before, "no record is deleted");
    assert_eq!(
        told(&w.t, "tia@visitor.example").await,
        ["crm", "row of the CRM"]
    );
    assert_eq!(sources_of(&w.t, "Tia Example").await, ["crm"]);
    // The Directory and the CRM still hold the same.
    serve(&w.t).await;
}
